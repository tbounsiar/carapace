//! The Settings page: appearance, language, keys and terminal preferences, built from GPUI
//! Kit's setting components.

use carapace_core::config::app_settings::parse_patch;
use carapace_core::config::{
    DEFAULT_FONT_SIZE, EditorMode, FONT_SIZE_MAX, FONT_SIZE_MIN, KeyType, Language, Palette,
    SettingsPatch, ThemeMode,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::GroupBoxVariant;
use gpui_kit::component::setting::{
    NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage, Settings,
};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, Display, IntoElement, ParentElement as _, SharedString, StyleRefinement, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::backend::BackendExt;
use crate::i18n::{self, error_text, t, tf};
use crate::theme::{self, palette};

/// The widest the settings column gets: on a wide window, labels and their controls stay
/// close enough to read as pairs.
const MAX_WIDTH: f32 = 760.;

/// The language names, each written in its own language.
const LANGUAGES: [(Language, &str, &str); 6] = [
    (Language::En, "en", "English"),
    (Language::Fr, "fr", "Français"),
    (Language::De, "de", "Deutsch"),
    (Language::Es, "es", "Español"),
    (Language::PtBr, "pt-BR", "Português (Brasil)"),
    (Language::ZhCn, "zh-CN", "简体中文"),
];

pub fn page(_: &mut Window, cx: &mut App) -> impl IntoElement {
    // One page with every group: Kit's settings sidebar has nothing to list, so it gets no room.
    let no_sidebar = StyleRefinement {
        display: Some(Display::None),
        ..Default::default()
    };
    let settings = Settings::new("settings")
        .searchable(false)
        // Each group in its own box under its title, so the sections read apart.
        .with_group_variant(GroupBoxVariant::Outline)
        .sidebar_width(px(0.))
        .sidebar_size_range(px(0.)..px(0.))
        .sidebar_style(&no_sidebar)
        .page(
            SettingPage::new(t("settings.title", "Settings"))
                .description(t(
                    "settings.subtitle",
                    "Preferences of this app on this computer. Changes apply right away.",
                ))
                .default_open(true)
                .resettable(false)
                .groups([
                    general(),
                    colors(cx),
                    keys(),
                    terminal(),
                    crate::http::history::settings_group(cx),
                    crate::analytics::settings_group(),
                    data(),
                    crate::updates::settings_group(),
                    external_editor(cx),
                ]),
        );
    // The close button sits where the OS puts window controls: left on macOS, right elsewhere.
    let close = Button::new("close-settings")
        .outline()
        .small()
        .icon(IconName::X)
        .label(t("common.close", "Close"))
        .tooltip(t("settings.closeHint", "Close (Esc)"))
        .on_click(|_, _, cx| {
            crate::shell::workspace::Workspace::global(cx).update(cx, |w, cx| w.close_settings(cx))
        });
    let bar = h_flex()
        .w_full()
        .px_6()
        .pt_3()
        .when(cfg!(target_os = "macos"), |this| this.justify_start())
        .when(!cfg!(target_os = "macos"), |this| this.justify_end())
        .child(close);
    v_flex().size_full().child(bar).child(
        h_flex().flex_1().min_h_0().px_6().justify_center().child(
            // Kit draws its sidebar's resize hairline even at zero width, and offers no way
            // to turn it off: the page starts 1px early so the clip hides that line.
            div()
                .h_full()
                .w_full()
                .max_w(px(MAX_WIDTH))
                .overflow_hidden()
                .child(div().size_full().ml(px(-1.)).child(settings)),
        ),
    )
}

fn theme_item() -> SettingItem {
    SettingItem::new(
        t("settings.theme.title", "Theme"),
        SettingField::dropdown(
            vec![
                ("system".into(), t("settings.theme.system", "System")),
                ("light".into(), t("settings.theme.light", "Light")),
                ("dark".into(), t("settings.theme.dark", "Dark")),
            ],
            |cx| theme_name(theme::choice(cx)).into(),
            |value, cx| {
                if let Some(choice) = theme_from(&value) {
                    theme::set(choice, None, cx);
                }
            },
        ),
    )
    .id("theme")
    .description(t(
        "settings.theme.note",
        "System follows the light or dark setting of the operating system.",
    ))
}

fn general() -> SettingGroup {
    SettingGroup::new()
        .title(t("settings.general.title", "General"))
        .item(
            SettingItem::new(
                t("settings.language.title", "Language"),
                SettingField::dropdown(
                    language_options(),
                    |cx| {
                        let saved = super::get(cx).language.unwrap_or_default();
                        language_code(saved).into()
                    },
                    |value, cx| {
                        let language = language_from(&value);
                        i18n::set_language(language);
                        super::update(
                            SettingsPatch {
                                language: Some(language),
                                ..Default::default()
                            },
                            cx,
                        );
                        cx.refresh_windows();
                    },
                ),
            )
            .id("language")
            .description(t(
                "settings.language.note",
                "System follows the language of the operating system.",
            )),
        )
}

fn keys() -> SettingGroup {
    SettingGroup::new()
        .title(t("shell.pages.sshKeys", "SSH keys"))
        .item(
            SettingItem::new(
                t("settings.keyType.title", "Default key type"),
                SettingField::dropdown(
                    vec![
                        ("ed25519".into(), "Ed25519".into()),
                        ("rsa4096".into(), "RSA 4096".into()),
                    ],
                    |cx| match super::get(cx).default_key_type.unwrap_or_default() {
                        KeyType::Ed25519 => "ed25519".into(),
                        KeyType::Rsa4096 => "rsa4096".into(),
                    },
                    |value, cx| {
                        let key_type = if value == "rsa4096" {
                            KeyType::Rsa4096
                        } else {
                            KeyType::Ed25519
                        };
                        super::update(
                            SettingsPatch {
                                default_key_type: Some(key_type),
                                ..Default::default()
                            },
                            cx,
                        );
                    },
                ),
            )
            .id("key-type")
            .description(t(
                "settings.keyType.note",
                "Preselected when you generate a key. Ed25519 is recommended.",
            )),
        )
}

fn terminal() -> SettingGroup {
    let min = FONT_SIZE_MIN.to_string();
    let max = FONT_SIZE_MAX.to_string();
    SettingGroup::new()
        .title(t("settings.terminal.title", "Terminal"))
        .item(
            SettingItem::new(
                t("settings.fontSize.title", "Terminal font size"),
                SettingField::number_input(
                    NumberFieldOptions {
                        min: f64::from(FONT_SIZE_MIN),
                        max: f64::from(FONT_SIZE_MAX),
                        step: 1.0,
                    },
                    |cx| {
                        f64::from(
                            super::get(cx)
                                .terminal_font_size
                                .unwrap_or(DEFAULT_FONT_SIZE),
                        )
                    },
                    |value, cx| {
                        let size = value
                            .round()
                            .clamp(f64::from(FONT_SIZE_MIN), f64::from(FONT_SIZE_MAX))
                            as u8;
                        super::update(
                            SettingsPatch {
                                terminal_font_size: Some(size),
                                ..Default::default()
                            },
                            cx,
                        );
                    },
                ),
            )
            .id("font-size")
            .description(tf(
                "settings.fontSize.note",
                "From {min} to {max} px. Open terminals update immediately.",
                &[("min", &min), ("max", &max)],
            )),
        )
}

fn external_editor(cx: &App) -> SettingGroup {
    let current = crate::external::editor_setting(cx);
    let custom = current.mode == EditorMode::Custom;
    let app = current.app_path.clone();
    let app_field = SettingField::render(move |_, _, cx| {
        let theme = cx.theme();
        h_flex()
            .gap_2()
            .items_center()
            .child(
                div()
                    .max_w(px(360.))
                    .truncate()
                    .text_sm()
                    .when(app.is_none(), |d| d.text_color(theme.muted_foreground))
                    .child(app.clone().map_or_else(
                        || t("settings.externalEditor.placeholder", "No app chosen"),
                        SharedString::from,
                    )),
            )
            .child(
                Button::new("external-editor-browse")
                    .small()
                    .label(t("settings.externalEditor.browse", "Browse…"))
                    .on_click(|_, _, cx| crate::external::pick_app(cx)),
            )
            .when(app.is_some(), |r| {
                r.child(
                    Button::new("external-editor-clear")
                        .small()
                        .ghost()
                        .label(t("settings.externalEditor.clear", "Clear"))
                        .on_click(|_, _, cx| {
                            let s = crate::external::editor_setting(cx);
                            crate::external::change_setting(s.mode, None, s.notice_seen, cx);
                        }),
                )
            })
    });
    let mut items = vec![
        SettingItem::new(
            t("settings.externalEditor.title", "External editor"),
            SettingField::dropdown(
                vec![
                    (
                        "system".into(),
                        t("settings.externalEditor.system", "System default"),
                    ),
                    (
                        "custom".into(),
                        t("settings.externalEditor.custom", "Custom app"),
                    ),
                ],
                |cx| match crate::external::editor_setting(cx).mode {
                    EditorMode::System => "system".into(),
                    EditorMode::Custom => "custom".into(),
                },
                |value, cx| {
                    let s = crate::external::editor_setting(cx);
                    let mode = if value == "custom" {
                        EditorMode::Custom
                    } else {
                        EditorMode::System
                    };
                    crate::external::change_setting(mode, s.app_path, s.notice_seen, cx);
                },
            ),
        )
        .id("external-editor-mode")
        .description(if custom {
            t(
                "settings.externalEditor.customNote",
                "Files open with this app; the file is its only argument.",
            )
        } else {
            t(
                "settings.externalEditor.systemNote",
                "Files open with the app your system uses for their type. Scripts and programs are never run: pick a custom app to edit them.",
            )
        }),
    ];
    if custom {
        let mut item = SettingItem::new(
            t("settings.externalEditor.appLabel", "Editor app"),
            app_field,
        )
        .id("external-editor-app");
        if current.app_path.is_none() {
            item = item.description(t(
                "settings.externalEditor.pickHint",
                "Pick the editor's program file. Until then, files open with the system default app.",
            ));
        }
        items.push(item);
    }
    items.push(
        SettingItem::new(
            t(
                "settings.externalEditor.notice",
                "Show a notice before opening a file outside Carapace",
            ),
            SettingField::switch(
                |cx| !crate::external::editor_setting(cx).notice_seen,
                |show, cx| {
                    let s = crate::external::editor_setting(cx);
                    crate::external::change_setting(s.mode, s.app_path, !show, cx);
                },
            ),
        )
        .id("external-editor-notice")
        .description(t(
            "settings.externalEditor.copyNote",
            "While you edit, a copy of the file is stored on this computer and deleted when you stop editing.",
        )),
    );
    SettingGroup::new()
        .title(t("settings.externalEditor.title", "External editor"))
        .items(items)
}

fn palette_label(p: Palette) -> SharedString {
    match p {
        Palette::Default => t("settings.colors.default", "Default"),
        Palette::HighContrast => t("settings.colors.highContrast", "High contrast"),
        Palette::Pine => t("settings.colors.pine", "Pine"),
        Palette::Plum => t("settings.colors.plum", "Plum"),
    }
}

fn palette_note(p: Palette) -> SharedString {
    match p {
        Palette::Default => t(
            "settings.colors.defaultNote",
            "Standard look with readable text",
        ),
        Palette::HighContrast => t(
            "settings.colors.highContrastNote",
            "Strongest text, borders and focus",
        ),
        Palette::Pine => t(
            "settings.colors.pineNote",
            "Green-gray surfaces, teal accent",
        ),
        Palette::Plum => t(
            "settings.colors.plumNote",
            "Violet-gray surfaces, purple accent",
        ),
    }
}

/// Saves a change given in the settings' interface shape, checked like any other.
fn save_checked(patch: serde_json::Value, cx: &mut App) {
    match parse_patch(&patch, false) {
        Ok(patch) => super::update(patch, cx),
        Err(e) => super::notify_failure(error_text(&e), cx),
    }
}

fn colors(cx: &App) -> SettingGroup {
    let accent_on = super::try_get(cx).is_some_and(|s| s.accent_color.is_some());
    let group = SettingGroup::new()
        .title(t("settings.colors.title", "Colors"))
        .item(theme_item())
        .item(
            SettingItem::new(
                t("settings.colors.title", "Colors"),
                SettingField::dropdown(
                    palette::PALETTES
                        .iter()
                        .map(|p| {
                            (
                                SharedString::from(p.name()),
                                SharedString::from(format!(
                                    "{} — {}",
                                    palette_label(*p),
                                    palette_note(*p)
                                )),
                            )
                        })
                        .collect(),
                    |cx| {
                        super::get(cx)
                            .palette
                            .unwrap_or_default()
                            .name()
                            .into()
                    },
                    |value, cx| save_checked(serde_json::json!({ "palette": value.as_ref() }), cx),
                ),
            )
            .id("palette")
            .description(t(
                "settings.colors.note",
                "Each set has a light and a dark version; Theme picks which one shows. Terminals follow too.",
            )),
        )
        .item(
            SettingItem::new(
                t("settings.accent.title", "Custom accent color"),
                SettingField::switch(
                    |cx| super::get(cx).accent_color.is_some(),
                    |on, cx| {
                        let value = if on {
                            let set = super::get(cx).palette.unwrap_or_default();
                            let dark = cx.theme().is_dark();
                            serde_json::Value::from(palette::hex(palette::set_accent(set, dark)))
                        } else {
                            serde_json::Value::Null
                        };
                        save_checked(serde_json::json!({ "accentColor": value }), cx);
                    },
                ),
            )
            .id("accent")
            .description(t(
                "settings.accent.note",
                "Buttons, links, focus and selection. Status colors do not change.",
            )),
        )
        ;
    if !accent_on {
        return group;
    }
    group
        .item(
            SettingItem::new(
                t("settings.accent.label", "Accent color"),
                SettingField::input(
                    |cx| {
                        super::get(cx)
                            .accent_color
                            .clone()
                            .unwrap_or_default()
                            .into()
                    },
                    |value, cx| {
                        // Partial values while typing are not applied; each complete one is.
                        if palette::parse_hex(value.trim()).is_some() {
                            save_checked(serde_json::json!({ "accentColor": value.trim() }), cx);
                        }
                    },
                ),
            )
            .id("accent-color"),
        )
        .item(SettingItem::render(|_, _, cx| accent_applied(cx)))
}

/// The colors applied in each variant for the custom accent.
fn accent_applied(cx: &mut App) -> gpui_kit::AnyElement {
    let settings = super::get(cx);
    let Some(pick) = settings.accent_color.clone() else {
        return div().into_any_element();
    };
    let set = settings.palette.unwrap_or_default();
    let muted = cx.theme().muted_foreground;
    let derived = palette::parse_hex(&pick).map(|p| {
        (
            palette::derive(p, set, false),
            palette::derive(p, set, true),
        )
    });
    let swatch = |color: u32, label: SharedString| {
        h_flex()
            .gap_1()
            .child(div().size(px(12.)).rounded_full().bg(gpui_kit::rgb(color)))
            .child(label)
            .child(palette::hex(color))
    };
    let mut column = v_flex().gap_2().w_full();
    if let Some((light, dark)) = derived {
        column = column.child(
            h_flex()
                .gap_4()
                .text_sm()
                .child(swatch(
                    light.accent,
                    tf("settings.accent.light", "Light {hex}", &[("hex", "")]),
                ))
                .child(swatch(
                    dark.accent,
                    tf("settings.accent.dark", "Dark {hex}", &[("hex", "")]),
                )),
        );
        let adjusted = match (light.adjusted, dark.adjusted) {
            (true, true) => Some(t(
                "settings.accent.adjustedBoth",
                "Made darker in light mode and lighter in dark mode so text stays readable.",
            )),
            (true, false) => Some(t(
                "settings.accent.adjustedLight",
                "Made darker in light mode so text stays readable.",
            )),
            (false, true) => Some(t(
                "settings.accent.adjustedDark",
                "Made lighter in dark mode so text stays readable.",
            )),
            _ => None,
        };
        if let Some(note) = adjusted {
            column = column.child(div().text_sm().text_color(muted).child(note));
        }
    }
    column.into_any_element()
}

fn data() -> SettingGroup {
    SettingGroup::new()
        .title(t("settings.data.title", "Data"))
        .item(SettingItem::render(|_, _, cx| {
            let model = crate::model::AppModel::global(cx).read(cx);
            let empty = model.config.as_ref().is_some_and(|c| {
                c.variables.is_empty()
                    && c.projects.is_empty()
                    && c.nodes.is_empty()
                    && c.keys.is_empty()
            });
            let muted = cx.theme().muted_foreground;
            v_flex()
                .gap_2()
                .w_full()
                .child(div().text_sm().text_color(muted).child(if empty {
                    t("settings.data.nothing", "Nothing to export yet.")
                } else {
                    t(
                        "settings.data.note",
                        "Export projects, hosts, collections and variables to a file, or import one. Passwords and other secrets are never included. App settings are not included.",
                    )
                }))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("settings-export")
                                .small()
                                .icon(IconName::Download)
                                .label(t("settings.data.export", "Export…"))
                                .disabled(empty)
                                .on_click(|_, window, cx| {
                                    crate::data_transfer::export_data(None, window, cx)
                                }),
                        )
                        .child(
                            Button::new("settings-import")
                                .small()
                                .icon(IconName::Upload)
                                .label(t("settings.data.import", "Import…"))
                                .on_click(|_, _, cx| crate::data_transfer::import_data(cx)),
                        )
                        .child(
                            Button::new("settings-backups")
                                .small()
                                .ghost()
                                .icon(IconName::FolderOpen)
                                .label(t("settings.data.backups", "Open backups folder"))
                                .on_click(|_, _, cx| {
                                    let home = cx.backend().store.dir().to_path_buf();
                                    let backups = home.join("backups");
                                    cx.reveal_path(if backups.is_dir() { &backups } else { &home });
                                }),
                        ),
                )
        }))
        .item(
            SettingItem::new(
                t("settings.keyFolder.title", "Key folder"),
                SettingField::input(
                    |cx| super::get(cx).key_folder.clone().unwrap_or_default().into(),
                    |value, cx| {
                        let value = value.trim();
                        let folder = if value.is_empty() {
                            serde_json::Value::Null
                        } else {
                            serde_json::Value::from(value)
                        };
                        save_checked(serde_json::json!({ "keyFolder": folder }), cx);
                    },
                ),
            )
            .id("key-folder")
            .description(t(
                "settings.keyFolder.note",
                "Where generated keys are saved. Empty uses the keys folder in the Carapace folder.",
            )),
        )
}

fn theme_name(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::System => "system",
        ThemeMode::Light => "light",
        ThemeMode::Dark => "dark",
    }
}

fn theme_from(name: &str) -> Option<ThemeMode> {
    [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark]
        .into_iter()
        .find(|m| theme_name(*m) == name)
}

fn language_options() -> Vec<(SharedString, SharedString)> {
    let system = native_name(Language::System);
    let mut options = vec![(
        SharedString::from("system"),
        tf(
            "settings.language.system",
            "System ({name})",
            &[("name", system)],
        ),
    )];
    options.extend(
        LANGUAGES
            .iter()
            .map(|(_, code, name)| (SharedString::from(*code), SharedString::from(*name))),
    );
    options
}

/// The name of the language `language` resolves to on this computer.
fn native_name(language: Language) -> &'static str {
    let lang = carapace_core::native_text::resolve(language, sys_locale::get_locale().as_deref());
    LANGUAGES
        .iter()
        .find(|(l, _, _)| carapace_core::native_text::resolve(*l, None) == lang)
        .map_or("English", |(_, _, name)| name)
}

fn language_code(language: Language) -> &'static str {
    LANGUAGES
        .iter()
        .find(|(l, _, _)| *l == language)
        .map_or("system", |(_, code, _)| code)
}

fn language_from(code: &str) -> Language {
    LANGUAGES
        .iter()
        .find(|(_, c, _)| *c == code)
        .map_or(Language::System, |(l, _, _)| *l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_codes_round_trip() {
        for (language, code, _) in LANGUAGES {
            assert_eq!(language_from(code), language);
            assert_eq!(language_code(language), code);
        }
        assert_eq!(language_from("system"), Language::System);
        assert_eq!(language_code(Language::System), "system");
    }

    #[test]
    fn theme_names_round_trip() {
        for mode in [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark] {
            assert_eq!(theme_from(theme_name(mode)), Some(mode));
        }
        assert_eq!(theme_from("blue"), None);
    }
}
