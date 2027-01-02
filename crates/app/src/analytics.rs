//! Usage analytics in the interface: the consent dialog asked at launch while a category is
//! undecided, the Privacy group of the Settings page and the recent events dialog.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use carapace_core::analytics::ops as analytics_ops;
use carapace_core::analytics::{AnalyticsChoices, AnalyticsState, Category, Theme};
use carapace_core::config::ThemeMode;
use carapace_core::error::CommandError;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    App, Global, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div, px,
};

use crate::backend::BackendExt;
use crate::i18n::{error_text, t};
use crate::ui::{OnEnter as _, choice, notice, notify};

/// The last state read or returned by a change.
struct Current(Option<AnalyticsState>);

impl Global for Current {}

/// Reports `app_started` and asks for the choices when a category is undecided. Call once the
/// main window is open.
pub fn init(window: &mut Window, cx: &mut App) {
    let theme = match crate::theme::choice(cx) {
        ThemeMode::System => Theme::System,
        ThemeMode::Light => Theme::Light,
        ThemeMode::Dark => Theme::Dark,
    };
    let backend = cx.backend();
    let (analytics, store) = (backend.analytics.clone(), backend.store.clone());
    analytics.app_started(theme, || analytics_ops::counts(&store));
    let state = refresh(cx);
    if state.ask_needed {
        ask(&state, window, cx);
    }
}

/// Reads the state again (the startup read may have failed).
pub fn refresh(cx: &mut App) -> AnalyticsState {
    let backend = cx.backend();
    let state = analytics_ops::state_of(&backend.store, &backend.analytics);
    cx.set_global(Current(Some(state.clone())));
    state
}

fn current(cx: &App) -> Option<&AnalyticsState> {
    cx.try_global::<Current>().and_then(|c| c.0.as_ref())
}

pub const CATEGORIES: [Category; 4] = Category::ALL;

fn title(category: Category) -> SharedString {
    match category {
        Category::Launch => t("analytics.categories.launch.title", "Launch count"),
        Category::Features => t("analytics.categories.features.title", "Feature usage"),
        Category::Connections => t(
            "analytics.categories.connections.title",
            "Connection results",
        ),
        Category::Crashes => t("analytics.categories.crashes.title", "Crash reports"),
    }
}

fn note(category: Category) -> SharedString {
    match category {
        Category::Launch => t(
            "analytics.categories.launch.note",
            "One event when Carapace starts.",
        ),
        Category::Features => t(
            "analytics.categories.features.note",
            "Terminals, files, transfers, keys and variables used; setup sizes as ranges.",
        ),
        Category::Connections => t(
            "analytics.categories.connections.note",
            "Whether connections and tests succeed: auth type, error code, time as a range.",
        ),
        Category::Crashes => t(
            "analytics.categories.crashes.note",
            "If Carapace crashes: crash type, app area and, in its own code, the source line. No messages or paths.",
        ),
    }
}

/// What the dialog starts from: pending categories on, answered ones as stored, except crash
/// reports for someone who refused every usage category.
pub fn initial_choices(state: &AnalyticsState) -> AnalyticsChoices {
    let pending = |c: Category| state.pending.contains(&c);
    let denied = |c: Category| !state.categories.get(c) && !pending(c);
    let refused_all = [Category::Launch, Category::Features, Category::Connections]
        .into_iter()
        .all(denied);
    let mut choices = AnalyticsChoices::default();
    for c in CATEGORIES {
        let on =
            (pending(c) && !(c == Category::Crashes && refused_all)) || state.categories.get(c);
        choices.set(c, on);
    }
    choices
}

/// Asked again after a catalogue change rather than for the first time.
fn re_ask(state: &AnalyticsState) -> bool {
    !state.pending.is_empty() && state.pending.len() < CATEGORIES.len()
}

fn lead_paragraph(lead: SharedString, text: SharedString, cx: &App) -> impl IntoElement {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(format!("{lead} {text}"))
}

fn common_lines(cx: &App) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(lead_paragraph(
            t("analytics.common.lead", "Sent with every event:"),
            t(
                "analytics.common.text",
                "app version, OS and version, language, and a random ID that changes at each launch. Country and region are derived from the connection; the IP is not kept.",
            ),
            cx,
        ))
        .child(lead_paragraph(
            t("analytics.never.lead", "Never sent:"),
            t(
                "analytics.never.text",
                "host names, addresses, usernames, file names, keys, passwords or anything you type.",
            ),
            cx,
        ))
}

pub fn open_privacy_page(cx: &mut App) {
    let open = cx.backend().blocking(analytics_ops::open_privacy_page);
    cx.spawn(async move |cx| {
        if let Some(Err(e)) = open.await {
            cx.update(|cx| {
                notify(
                    notice::error(error_text(&e))
                        .title(t("analytics.linkNotOpened", "Link not opened")),
                    cx,
                )
            });
        }
    })
    .detach();
}

fn privacy_link() -> Button {
    Button::new("analytics-privacy-link")
        .link()
        .small()
        .label(t("analytics.howItWorks", "How analytics work"))
        .on_click(|_, _, cx| open_privacy_page(cx))
}

/// After a save: a refusal that could not be written yet is said once.
fn after_save(result: Option<Result<AnalyticsState, CommandError>>, cx: &mut App) {
    let state = refresh(cx);
    if let Some(Err(e)) = &result
        && state.persisted
    {
        notify(
            notice::error(error_text(e)).title(t("analytics.notSaved", "Setting not saved")),
            cx,
        );
    }
    if !state.persisted {
        notify(
            notice::warning(t(
                "analytics.unsavedDenial",
                "Off for this session. The setting could not be saved; Carapace will try again.",
            ))
            .title(t("analytics.notSaved", "Setting not saved")),
            cx,
        );
    }
    cx.refresh_windows();
}

/// The first-launch dialog. Closing it any other way than Save saves what is shown, as a
/// dismissal did before.
pub fn ask(state: &AnalyticsState, window: &mut Window, cx: &mut App) {
    let choices = Rc::new(RefCell::new(initial_choices(state)));
    let pending = state.pending.clone();
    let re_ask = re_ask(state);
    let saved = Rc::new(Cell::new(false));
    let save = {
        let (choices, saved) = (choices.clone(), saved.clone());
        Rc::new(move |cx: &mut App| {
            if saved.replace(true) {
                return;
            }
            let chosen = *choices.borrow();
            let backend = cx.backend();
            let (store, analytics) = (backend.store.clone(), backend.analytics.clone());
            let run =
                backend.blocking(move || analytics_ops::set_choices(&store, &analytics, chosen));
            cx.spawn(async move |cx| {
                let result = run.await;
                cx.update(|cx| after_save(result, cx));
            })
            .detach();
        })
    };
    window.open_dialog(cx, move |dialog, _, cx| {
        let rows = CATEGORIES.map(|category| {
            let on = choices.borrow().get(category);
            let choices = choices.clone();
            let mut heading = h_flex().gap_2().child(choice(
                Switch::new(SharedString::from(format!("consent-{}", category.name())))
                    .checked(on)
                    .label(title(category))
                    .on_click(move |checked, window, _| {
                        choices.borrow_mut().set(category, *checked);
                        window.refresh();
                    }),
            ));
            if re_ask && pending.contains(&category) {
                heading = heading.child(Tag::info().small().child(t("analytics.consent.new", "New")));
            }
            v_flex().gap_1().child(heading).child(
                div()
                    .pl(px(44.))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note(category)),
            )
        });
        let intro = if re_ask {
            t(
                "analytics.consent.reask",
                "What Carapace can send has changed. Check what is marked New.",
            )
        } else {
            t(
                "analytics.consent.intro",
                "Carapace sends anonymous usage data to help decide what to improve. Nothing is sent before you save. Turn off anything you don't want to share, here or any time in Settings.",
            )
        };
        let on_save = save.clone();
        let on_close = save.clone();
        dialog
            .title(t("analytics.consent.title", "Anonymous usage data"))
            .w(px(560.))
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_3()
                    .child(div().child(intro))
                    .children(rows)
                    .child(common_lines(cx))
                    .child(privacy_link()),
            )
            .footer(
                DialogFooter::new().child(
                    Button::new("consent-save")
                        .primary()
                        .label(t("analytics.consent.save", "Save choices"))
                        .on_click(move |_, window, cx| {
                            on_save(cx);
                            window.close_dialog(cx);
                        }),
                ),
            )
            .on_enter(|_, _| true)
            .on_close(move |_, _, cx| on_close(cx))
    });
}

fn set_category(category: Category, granted: bool, cx: &mut App) {
    let backend = cx.backend();
    let (store, analytics) = (backend.store.clone(), backend.analytics.clone());
    let run = backend
        .blocking(move || analytics_ops::set_category(&store, &analytics, category, granted));
    cx.spawn(async move |cx| {
        let result = run.await;
        cx.update(|cx| after_save(result, cx));
    })
    .detach();
}

/// The Privacy group of the Settings page.
pub fn settings_group() -> SettingGroup {
    let switches = CATEGORIES.map(|category| {
        SettingItem::new(
            title(category),
            SettingField::switch(
                move |cx| {
                    current(cx).is_some_and(|s| !s.do_not_track && s.categories.get(category))
                },
                move |on, cx| set_category(category, on, cx),
            ),
        )
        .id(SharedString::from(format!("analytics-{}", category.name())))
        .description(note(category))
    });
    SettingGroup::new()
        .title(t("settings.privacy.title", "Privacy"))
        .items(switches)
        .item(SettingItem::render(|_, _, cx| {
            let state = current(cx).cloned();
            let mut notes = v_flex().gap_2().w_full();
            match &state {
                Some(s) if s.do_not_track => {
                    notes = notes.child(Alert::info(
                        "analytics-dnt",
                        t(
                            "settings.privacy.doNotTrack",
                            "Off because DO_NOT_TRACK is set on this computer. Nothing is sent.",
                        ),
                    ));
                }
                None => {
                    notes = notes.child(Alert::error(
                        "analytics-read-error",
                        t(
                            "settings.privacy.readError",
                            "Could not read this setting. Restart the app.",
                        ),
                    ));
                }
                _ => {}
            }
            notes = notes.child(common_lines(cx)).child(
                h_flex().gap_3().child(privacy_link()).child(
                    Button::new("analytics-events")
                        .link()
                        .small()
                        .label(t("settings.privacy.events", "View recent events"))
                        .on_click(|_, window, cx| events_dialog(window, cx)),
                ),
            );
            if state.as_ref().is_some_and(|s| !s.available) {
                notes = notes.child(Alert::info(
                    "analytics-unavailable",
                    t(
                        "settings.privacy.unavailable",
                        "This build does not send usage data. Changes are still saved.",
                    ),
                ));
            }
            if state.as_ref().is_some_and(|s| !s.persisted) {
                notes = notes.child(Alert::warning(
                    "analytics-unsaved",
                    t(
                        "analytics.unsavedDenial",
                        "Off for this session. The setting could not be saved; Carapace will try again.",
                    ),
                ));
            }
            notes
        }))
}

/// `key: value` pairs of an event's properties.
fn props_text(props: &serde_json::Value) -> String {
    match props {
        serde_json::Value::Object(map) if !map.is_empty() => map
            .iter()
            .map(|(k, v)| match v {
                serde_json::Value::String(s) => format!("{k}: {s}"),
                other => format!("{k}: {other}"),
            })
            .collect::<Vec<_>>()
            .join(", "),
        _ => t("analytics.events.none", "None").to_string(),
    }
}

pub fn events_dialog(window: &mut Window, cx: &mut App) {
    let state = refresh(cx);
    let recent = cx.backend().analytics.recent();
    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let system = &recent.system;
        let row = |label: SharedString, value: String| {
            h_flex()
                .gap_2()
                .child(div().w(px(140.)).text_color(muted).child(label))
                .child(div().child(value))
        };
        let mut body = v_flex().gap_3();
        if !state.available {
            body = body.child(Alert::info(
                "events-keyless",
                t(
                    "analytics.events.keyless",
                    "This build does not send usage data. These are the events it would send.",
                ),
            ));
        }
        body = body
            .child(
                div()
                    .font_semibold()
                    .child(t("analytics.events.systemTitle", "Sent with every event")),
            )
            .child(
                v_flex()
                    .gap_1()
                    .text_sm()
                    .child(row(
                        t("analytics.events.appVersion", "App version"),
                        system.props.app_version.clone(),
                    ))
                    .child(row(
                        t("analytics.events.os", "OS"),
                        format!("{} {}", system.props.os, system.props.os_version),
                    ))
                    .child(row(
                        t("analytics.events.language", "Language"),
                        system.props.locale.clone(),
                    ))
                    .child(row(
                        t("analytics.events.sdkVersion", "SDK version"),
                        system.sdk_version.to_owned(),
                    ))
                    .child(row(
                        t("analytics.events.sessionId", "Session ID"),
                        system.session_id.clone(),
                    ))
                    .child(div().text_color(muted).child(t(
                        "analytics.events.sessionNote",
                        "Random, new at each launch, not linked to you.",
                    )))
                    .child(div().text_color(muted).child(t(
                        "analytics.events.countryNote",
                        "The country and region are not sent: the analytics service derives them from the connection.",
                    ))),
            )
            .child(div().font_semibold().child(t(
                "analytics.events.sessionTitle",
                "This session (kept in memory, cleared when you quit)",
            )));
        let all_off = !CATEGORIES.iter().any(|c| state.categories.get(*c));
        if recent.events.is_empty() {
            let reason = if state.do_not_track {
                t(
                    "analytics.events.doNotTrack",
                    "DO_NOT_TRACK is set on this computer.",
                )
            } else if all_off {
                t("analytics.events.allOff", "Usage data is off.")
            } else {
                t("analytics.events.empty", "Nothing sent in this session.")
            };
            body = body.child(div().text_sm().text_color(muted).child(reason));
        } else {
            let header = h_flex()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(div().w(px(200.)).child(t("analytics.events.time", "Time")))
                .child(div().w(px(140.)).child(t("analytics.events.event", "Event")))
                .child(div().flex_1().child(t("analytics.events.properties", "Properties")));
            let rows = recent.events.iter().map(|e| {
                let props = serde_json::to_value(&e.props).unwrap_or_default();
                let mut name = e.name.to_owned();
                if e.previous_launch {
                    name = format!(
                        "{name} ({})",
                        t("analytics.events.previousLaunch", "Previous launch")
                    );
                }
                h_flex()
                    .gap_2()
                    .text_sm()
                    .items_start()
                    .child(div().w(px(200.)).child(e.time.clone()))
                    .child(div().w(px(140.)).child(name))
                    .child(div().flex_1().child(props_text(&props)))
            });
            body = body.child(v_flex().gap_1().child(header).children(rows));
            if recent.events.iter().any(|e| e.name == "crash") {
                body = body.child(div().text_sm().text_color(muted).child(t(
                    "analytics.events.crashNote",
                    "Crash reports carry the app version and OS but not the language, and use their own random ID so they cannot be linked to the other events in this list.",
                )));
            }
        }
        dialog
            .title(t("settings.privacy.eventsTitle", "Recent usage events"))
            .w(px(720.))
            .on_enter(|_, _| true)
            .child(body)
            .footer(
                DialogFooter::new().child(
                    Button::new("events-close")
                        .label(t("common.close", "Close"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(granted: [bool; 4], pending: &[Category]) -> AnalyticsState {
        let mut categories = AnalyticsChoices::default();
        for (c, on) in CATEGORIES.into_iter().zip(granted) {
            categories.set(c, on);
        }
        AnalyticsState {
            categories,
            pending: pending.to_vec(),
            do_not_track: false,
            ask_needed: !pending.is_empty(),
            available: false,
            persisted: true,
        }
    }

    #[test]
    fn a_first_launch_starts_with_everything_on() {
        let s = state([false; 4], &CATEGORIES);
        assert_eq!(
            initial_choices(&s),
            AnalyticsChoices {
                launch: true,
                features: true,
                connections: true,
                crashes: true
            }
        );
        assert!(!re_ask(&s));
    }

    #[test]
    fn crash_reports_start_off_for_someone_who_refused_everything() {
        let s = state([false; 4], &[Category::Crashes]);
        assert!(!initial_choices(&s).crashes);
        assert!(re_ask(&s));
        let s = state([true, false, false, false], &[Category::Crashes]);
        let c = initial_choices(&s);
        assert!(c.crashes && c.launch && !c.features);
    }

    #[test]
    fn properties_read_as_pairs() {
        assert_eq!(
            props_text(&serde_json::json!({"auth": "key", "ok": true})),
            "auth: key, ok: true"
        );
    }
}
