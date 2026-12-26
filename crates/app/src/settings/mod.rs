//! App preferences (`settings.toml`): the saved values, and the Settings page that edits them.

mod page;

pub use page::page;

use carapace_core::config::{Settings, SettingsPatch};
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, Global};

use crate::backend::BackendExt;
use crate::i18n::{error_text, t};

/// The last settings read or saved.
struct Saved(Settings);

impl Global for Saved {}

pub fn init(cx: &mut App) {
    let settings = cx.backend().store.settings().unwrap_or_else(|e| {
        log::warn!("settings not read: {e}");
        Settings::default()
    });
    cx.set_global(Saved(settings));
}

/// Reads `settings.toml` again after a change made outside [`update`], and redraws.
pub fn reload(cx: &mut App) {
    if let Ok(settings) = cx.backend().store.settings() {
        cx.set_global(Saved(settings));
    }
    cx.refresh_windows();
}

/// Keeps `settings` as the last saved values, after a save made outside [`update`].
pub fn remember(settings: Settings, cx: &mut App) {
    cx.set_global(Saved(settings));
}

pub fn get(cx: &App) -> &Settings {
    &cx.global::<Saved>().0
}

/// [`get`] for views that also render before the settings are read (tests).
pub fn try_get(cx: &App) -> Option<&Settings> {
    cx.try_global::<Saved>().map(|s| &s.0)
}

/// Saves `patch`; the pages refresh with the stored result. A failure shows a notification
/// and keeps the previous values.
pub fn update(patch: SettingsPatch, cx: &mut App) {
    let store = cx.backend().store.clone();
    let save = cx.backend().blocking(move || store.update_settings(&patch));
    cx.spawn(async move |cx| {
        let result = save.await;
        cx.update(|cx| match result {
            Some(Ok(settings)) => {
                cx.set_global(Saved(settings));
                crate::theme::apply(None, cx);
                cx.refresh_windows();
            }
            Some(Err(e)) => {
                let message = error_text(&e.into());
                notify_failure(message, cx);
            }
            None => notify_failure(t("settings.notSaved", "Setting not saved"), cx),
        })
    })
    .detach();
}

pub(super) fn notify_failure(message: gpui_kit::SharedString, cx: &mut App) {
    let note = Notification::error(message).title(t("settings.notSaved", "Setting not saved"));
    crate::ui::notify(note, cx);
}
