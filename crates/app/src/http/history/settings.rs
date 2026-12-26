//! The "HTTP requests" group of the Settings page: what the history keeps, how much it holds,
//! and the button that empties it.

use carapace_core::config::{HistoryMode, SettingsPatch};
use carapace_core::http::history::{HistoryError, MAX_PER_REQUEST, MAX_STORED_BODY, Usage};
use gpui_kit::component::button::Button;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex,
};
use gpui_kit::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Task, Window, div,
};

use super::super::format;
use super::{Emptied, confirm, mode, problem};
use crate::backend::BackendExt as _;
use crate::i18n::{t, tf};

const MODES: [(HistoryMode, &str); 3] = [
    (HistoryMode::Off, "off"),
    (HistoryMode::WithoutBodies, "without-bodies"),
    (HistoryMode::WithBodies, "with-bodies"),
];

fn mode_label(mode: HistoryMode) -> SharedString {
    match mode {
        HistoryMode::Off => t("settings.history.off", "Off"),
        HistoryMode::WithoutBodies => t("settings.history.noBodies", "Without response bodies"),
        HistoryMode::WithBodies => t("settings.history.bodies", "With response bodies"),
    }
}

pub fn settings_group(cx: &App) -> SettingGroup {
    let choice = SettingItem::new(
        t("settings.history.title", "Request history"),
        SettingField::dropdown(
            MODES
                .iter()
                .map(|(m, name)| (SharedString::from(*name), mode_label(*m)))
                .collect(),
            |cx| {
                let now = mode(cx);
                MODES
                    .iter()
                    .find(|(m, _)| *m == now)
                    .map_or_else(SharedString::default, |(_, name)| (*name).into())
            },
            |value, cx| {
                if let Some((mode, _)) = MODES.iter().find(|(_, name)| *name == value.as_ref()) {
                    crate::settings::update(
                        SettingsPatch {
                            request_history: Some(*mode),
                            ..Default::default()
                        },
                        cx,
                    );
                }
            },
        ),
    )
    .id("history-mode")
    .description(tf(
        "settings.history.note",
        "Kept on this computer, encrypted with a key in the system keychain. Up to {max} entries per request. Changing this does not remove what is already stored.",
        &[("max", &MAX_PER_REQUEST.to_string())],
    ));
    let mut items = vec![choice];
    if mode(cx) == HistoryMode::WithBodies {
        items.push(
            SettingItem::render(|_, _, cx| {
                div().text_sm().text_color(crate::theme::status_text(cx.theme().warning, cx)).child(tf(
                    "settings.history.bodiesNote",
                    "Response bodies can hold tokens or personal data that Carapace cannot recognise. The first {size} of each text body is stored.",
                    &[("size", &format::size(MAX_STORED_BODY as u64))],
                ))
            })
            .id("history-bodies-note"),
        );
    }
    items.push(
        SettingItem::render(|_, window, cx| {
            window.use_keyed_state("history-usage", cx, |_, cx| UsageLine::new(cx))
        })
        .id("history-usage"),
    );
    SettingGroup::new()
        .title(t("settings.history.group", "HTTP requests"))
        .items(items)
}

/// How much the history holds, read when the page shows.
pub(super) struct UsageLine {
    pub(super) usage: Option<Result<Usage, HistoryError>>,
    work: Task<()>,
    _emptied: Subscription,
}

impl UsageLine {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            usage: None,
            work: Task::ready(()),
            _emptied: cx.observe_global::<Emptied>(Self::read),
        };
        this.read(cx);
        this
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let history = cx.backend().history.clone();
        let reading = cx.backend().blocking(move || history.usage());
        self.work = cx.spawn(async move |this, cx| {
            let usage = reading.await;
            let _ = this.update(cx, |this, cx| {
                this.usage = usage;
                cx.notify();
            });
        });
    }

    fn ask_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(usage)) = self.usage else { return };
        confirm(
            t(
                "history.clearAllConfirm.title",
                "Clear all request history?",
            ),
            tf(
                "history.clearAllConfirm.text",
                "{count, plural, one {# entry} other {# entries}} of all requests will be deleted. The requests are kept. This cannot be undone.",
                &[("count", &usage.entries.to_string())],
            ),
            t("history.clearConfirm.yes", "Clear"),
            clear_all,
            window,
            cx,
        );
    }

    pub(super) fn text(&self) -> SharedString {
        match &self.usage {
            None => SharedString::default(),
            Some(Ok(Usage { entries: 0, .. })) => t("settings.history.usageNone", "No entries"),
            Some(Ok(usage)) => tf(
                "settings.history.usage",
                "{count, plural, one {# entry} other {# entries}}, {size}",
                &[
                    ("count", &usage.entries.to_string()),
                    ("size", &format::size(usage.bytes)),
                ],
            ),
            Some(Err(e)) => problem(*e).0,
        }
    }
}

/// Apart from the usage line: the page drops it when it scrolls out or closes.
pub(super) fn clear_all(window: &mut Window, cx: &mut App) {
    let history = cx.backend().history.clone();
    let clearing = cx.backend().blocking(move || history.clear_all());
    window
        .spawn(cx, async move |cx| {
            let result = clearing.await.unwrap_or(Err(HistoryError::Disk));
            let _ = cx.update(|window, cx| match result {
                Ok(()) => cx.set_global(Emptied),
                Err(e) => window.push_notification(
                    Notification::error(problem(e).1)
                        .title(t("history.clearFailed", "History not cleared")),
                    cx,
                ),
            });
        })
        .detach();
}

impl Render for UsageLine {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = !matches!(&self.usage, Some(Ok(usage)) if usage.entries > 0);
        h_flex()
            .id("history-usage-line")
            .w_full()
            .gap_3()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.text()),
            )
            .child(
                Button::new("history-clear-all")
                    .small()
                    .label(t("settings.history.clearAll", "Clear all history…"))
                    .disabled(empty)
                    .on_click(cx.listener(|this, _, window, cx| this.ask_clear(window, cx))),
            )
    }
}
