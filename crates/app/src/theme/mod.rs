//! Light and dark themes: the system appearance by default, or the mode saved in settings.

use carapace_core::config::{SettingsPatch, ThemeMode as Choice};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Global, Window};

use crate::backend::BackendExt;

pub mod palette;

pub use palette::status_text;

/// The user's choice; `System` follows the window appearance.
pub struct ThemeChoice(pub Choice);

impl Global for ThemeChoice {}

pub fn init(cx: &mut App) {
    let saved = cx
        .backend()
        .store
        .settings()
        .ok()
        .and_then(|s| s.theme)
        .unwrap_or_default();
    cx.set_global(ThemeChoice(saved));
    apply(None, cx);
}

pub fn choice(cx: &App) -> Choice {
    cx.try_global::<ThemeChoice>()
        .map_or(Choice::System, |c| c.0)
}

/// Applies the current choice; with `System`, reads the appearance of `window` when given.
pub fn apply(window: Option<&mut Window>, cx: &mut App) {
    match choice(cx) {
        Choice::System => Theme::sync_system_appearance(window, cx),
        Choice::Light => Theme::change(ThemeMode::Light, window, cx),
        Choice::Dark => Theme::change(ThemeMode::Dark, window, cx),
    }
    let (set, accent) = crate::settings::try_get(cx).map_or((Default::default(), None), |s| {
        (s.palette.unwrap_or_default(), s.accent_color.clone())
    });
    palette::apply(set, accent.as_deref(), cx);
}

/// Switches the theme and saves the choice. A failed save keeps the new theme for this run.
pub fn set(choice: Choice, window: Option<&mut Window>, cx: &mut App) {
    cx.set_global(ThemeChoice(choice));
    apply(window, cx);
    let store = cx.backend().store.clone();
    let patch = SettingsPatch {
        theme: Some(choice),
        ..Default::default()
    };
    let save = cx.backend().blocking(move || store.update_settings(&patch));
    cx.spawn(async move |_| {
        if !matches!(save.await, Some(Ok(_))) {
            log::warn!("could not save the theme choice");
        }
    })
    .detach();
}
