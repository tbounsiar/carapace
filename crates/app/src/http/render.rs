use carapace_core::config::model::ApiKeyPlace;
use carapace_core::error::CommandError;
use carapace_core::http::format::Refusal;
use carapace_core::http::requests::{self, PreviewState, Problem};
use carapace_core::vars::Level;
use gpui_kit::assets::IconName;
use gpui_kit::base::{resizable_panel, v_resizable};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, Input};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::kv::{KvRows, MAX_ROWS};
use super::view::{
    API_KEY_PLACES, AUTH_KINDS, ApiKeyNote, AuthKind, BODY_KINDS, BodyKind, METHODS, RequestView,
    SECTIONS, Section,
};
use super::{CONTEXT, SaveRequest, SendRequest, format, response};
use crate::i18n::{error_text, t, tf};
use crate::manage::validate;
use crate::model::AppModel;
use crate::ui::{KvRow, KvTable, MethodBadge, StatusDot, method_label};

fn section_label(section: Section) -> SharedString {
    match section {
        Section::Params => t("requests.sections.params", "Params"),
        Section::Headers => t("requests.sections.headers", "Headers"),
        Section::Body => t("requests.sections.body", "Body"),
        Section::Auth => t("requests.sections.auth", "Auth"),
        Section::Settings => t("requests.sections.settings", "Settings"),
    }
}

fn body_kind_label(kind: BodyKind) -> SharedString {
    match kind {
        BodyKind::None => t("requests.body.kind.none", "None"),
        BodyKind::Raw => t("requests.body.kind.raw", "Text"),
        BodyKind::Json => t("requests.body.kind.json", "JSON"),
        BodyKind::Form => t("requests.body.kind.form", "Form"),
        BodyKind::Multipart => t("requests.body.kind.multipart", "Multipart"),
    }
}

fn auth_kind_label(kind: AuthKind) -> SharedString {
    match kind {
        AuthKind::None => t("requests.auth.kind.none", "None"),
        AuthKind::Basic => t("requests.auth.kind.basic", "Basic"),
        AuthKind::Bearer => t("requests.auth.kind.bearer", "Bearer"),
        AuthKind::ApiKey => t("requests.auth.kind.apiKey", "API key"),
    }
}

fn note(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

impl RequestView {
    /// "Params 2", "Body JSON", "Auth Bearer": what each section sets, next to its name.
    fn section_tab(&self, section: Section, cx: &App) -> Tab {
        let label = section_label(section);
        let detail = match section {
            Section::Params => Some(self.query.read(cx).enabled_count(cx))
                .filter(|n| *n > 0)
                .map(|n| SharedString::from(n.to_string())),
            Section::Headers => Some(self.headers.read(cx).enabled_count(cx))
                .filter(|n| *n > 0)
                .map(|n| SharedString::from(n.to_string())),
            Section::Body => {
                (self.body_kind != BodyKind::None).then(|| body_kind_label(self.body_kind))
            }
            Section::Auth => {
                (self.auth_kind != AuthKind::None).then(|| auth_kind_label(self.auth_kind))
            }
            Section::Settings => None,
        };
        match detail {
            Some(detail) => Tab::new().label(format!("{label} {detail}")).aria_label(tf(
                "requests.sections.aria",
                "{label}, {detail}",
                &[("label", &label), ("detail", &detail)],
            )),
            None => Tab::new().label(label),
        }
    }

    /// "Send via": direct, or a host of the request's scope with its connection status.
    fn via_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let chosen = self.via(cx);
        let hosts = self.via_hosts(cx);
        let home = self.project_id.is_none();
        let button = Button::new("req-via").outline().small();
        let button = match &chosen {
            None => button
                .icon(IconName::Globe)
                .label(t("requests.via.direct", "Direct"))
                .tooltip(t("requests.via.directHint", "Sent from this computer")),
            Some(Some((id, name))) => button
                .child(StatusDot::new(crate::connect::status(id, cx)))
                .icon(IconName::Server)
                .label(name.clone())
                .tooltip(tf(
                    "requests.via.hostHint",
                    "Sent through {host}",
                    &[("host", name)],
                )),
            Some(None) => button
                .icon(IconName::TriangleAlert)
                .child(
                    div()
                        .text_color(cx.theme().danger)
                        .child(t("requests.via.missing", "Host missing")),
                )
                .tooltip(t(
                    "requests.via.missingHint",
                    "The host this request was sent through is gone",
                )),
        };
        let direct = chosen.is_none();
        let chosen_id = self.via_host_id.clone();
        button
            .dropdown_menu(move |mut menu, _, cx| {
                let set = this.clone();
                menu = menu.item(
                    PopupMenuItem::new(t("requests.via.direct", "Direct"))
                        .icon(IconName::Globe)
                        .checked(direct)
                        .on_click(move |_, _, cx| {
                            let _ = set.update(cx, |v, cx| v.set_via(None, cx));
                        }),
                );
                menu = menu.item(PopupMenuItem::separator());
                if hosts.is_empty() {
                    menu = menu.item(
                        PopupMenuItem::new(if home {
                            t("requests.via.noHostsHome", "No hosts in Home")
                        } else {
                            t("requests.via.noHosts", "No hosts in this project")
                        })
                        .disabled(true),
                    );
                }
                for (id, name) in &hosts {
                    let set = this.clone();
                    let dot = crate::connect::status(id, cx);
                    let label = name.clone();
                    let pick = id.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(StatusDot::new(dot))
                                .child(label.clone())
                        })
                        .accessibility_label(name.clone())
                        .checked(chosen_id.as_deref() == Some(id.as_str()))
                        .on_click(move |_, _, cx| {
                            let pick = pick.clone();
                            let _ = set.update(cx, |v, cx| v.set_via(Some(pick), cx));
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let (send, save) = (this.clone(), this.clone());
        let sending = self.sending();
        let dirty = self.dirty(cx);
        let environment = self.environment(cx);
        let hint = match &environment {
            Some((_, env)) => tf(
                "requests.bar.sendHint",
                "Send in {env} (Ctrl+Enter)",
                &[("env", env)],
            ),
            None => t("requests.bar.sendHintNone", "Send (Ctrl+Enter)"),
        };
        h_flex()
            .gap_2()
            .items_center()
            .child(
                Button::new("req-method")
                    .outline()
                    .small()
                    .child(MethodBadge::new(self.method))
                    .tooltip(tf(
                        "requests.bar.method",
                        "Method: {method}",
                        &[("method", self.method.as_str())],
                    ))
                    .dropdown_menu(move |mut menu, _, _| {
                        for method in METHODS {
                            let this = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(method_label(method, false)).on_click(
                                    move |_, _, cx| {
                                        let _ = this.update(cx, |v, cx| v.set_method(method, cx));
                                    },
                                ),
                            );
                        }
                        menu
                    }),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.url)
                        .small()
                        .aria_label(t("requests.bar.url", "URL")),
                ),
            )
            .child(self.via_button(cx))
            .child(
                Button::new("req-send")
                    .primary()
                    .small()
                    .icon(if sending {
                        IconName::Close
                    } else {
                        IconName::Send
                    })
                    .label(if sending {
                        t("requests.bar.cancel", "Cancel")
                    } else {
                        t("requests.bar.send", "Send")
                    })
                    .when(!sending, |b| b.tooltip(hint))
                    .on_click(move |_, window, cx| {
                        let _ = send.update(cx, |v, cx| v.send_or_cancel(window, cx));
                    }),
            )
            .child(
                Button::new("req-save")
                    .small()
                    .icon(IconName::Save)
                    .label(t("requests.bar.save", "Save"))
                    .tooltip(t("requests.bar.saveHint", "Save (Ctrl+S)"))
                    .disabled(!dirty || self.saving)
                    .loading(self.saving)
                    .on_click(move |_, window, cx| {
                        let _ = save.update(cx, |v, cx| v.save(window, cx));
                    }),
            )
            .into_any_element()
    }

    fn preview_line(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (muted, danger, warning) = (
            theme.muted_foreground,
            theme.danger,
            crate::theme::status_text(theme.warning, cx),
        );
        let preview = self.preview(cx);
        let env = self.environment(cx).map(|(_, name)| name);
        let via = self.via(cx);
        let via_name = via.clone().flatten().map(|(_, name)| name);
        let url = self.url.read(cx).value();
        let url = url.trim();
        let mut lines: Vec<AnyElement> = Vec::new();
        let bad_scheme = !url.is_empty()
            && !["http://", "https://", "${"]
                .iter()
                .any(|p| url.to_ascii_lowercase().starts_with(p));
        if bad_scheme {
            lines.push(
                div()
                    .text_xs()
                    .text_color(danger)
                    .child(t(
                        "requests.bar.urlScheme",
                        "The URL must start with http:// or https:// or a variable.",
                    ))
                    .into_any_element(),
            );
        }
        let mono = crate::terminal::mono_font(cx);
        let line = match &preview.state {
            PreviewState::Empty => None,
            PreviewState::Ok => {
                let has_envs = self
                    .project_id
                    .as_deref()
                    .and_then(|p| AppModel::global(cx).read(cx).project(p))
                    .is_some_and(|p| !p.environments.is_empty());
                let place = match &env {
                    Some(name) => Some(SharedString::from(name.clone())),
                    None if has_envs => Some(t("requests.preview.noEnvironment", "No environment")),
                    None => None,
                };
                Some(
                    h_flex()
                        .gap_1()
                        .text_xs()
                        .text_color(muted)
                        .child(t("requests.preview.resolves", "Resolves to"))
                        .child(
                            div()
                                .font_family(mono)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(preview.url.clone()),
                        )
                        .when_some(place, |d, place| {
                            d.child(t("requests.preview.in", "in")).child(place)
                        })
                        .when_some(via_name.clone(), |d, host| {
                            d.child(tf(
                                "requests.preview.via",
                                "· via {host}",
                                &[("host", &host)],
                            ))
                        })
                        .into_any_element(),
                )
            }
            PreviewState::Missing(names) => {
                let names = names.join(", ");
                Some(
                    div()
                        .text_xs()
                        .text_color(warning)
                        .child(match &env {
                            Some(env) => tf(
                                "requests.preview.missingIn",
                                "Missing in {env}: {names}",
                                &[("env", env), ("names", &names)],
                            ),
                            None => tf(
                                "requests.preview.missing",
                                "Missing: {names}",
                                &[("names", &names)],
                            ),
                        })
                        .into_any_element(),
                )
            }
            PreviewState::Error(problem) => {
                let text = match problem {
                    Problem::SecretInUrl(names) => tf(
                        "requests.preview.secretInUrl",
                        "Secret in the URL: {names}. Use a header or a query parameter.",
                        &[("names", &names.join(", "))],
                    ),
                    Problem::Invalid(text) => {
                        error_text(&CommandError::new("invalid_input", text.clone()))
                    }
                    Problem::InvalidUrl(reason) => tf(
                        "requests.preview.invalidUrl",
                        "Not a valid URL after resolving: {reason}",
                        &[("reason", reason)],
                    ),
                };
                Some(
                    div()
                        .text_xs()
                        .text_color(danger)
                        .child(text)
                        .into_any_element(),
                )
            }
        };
        if !bad_scheme && let Some(line) = line {
            lines.push(line);
        }
        match &via {
            Some(Some((id, host)))
                if crate::connect::status(id, cx) != crate::ui::DotStatus::Connected =>
            {
                lines.push(
                    note(
                        tf(
                            "requests.preview.viaConnects",
                            "Connects to {host} when sent.",
                            &[("host", host)],
                        ),
                        cx,
                    )
                    .into_any_element(),
                );
            }
            Some(None) => lines.push(
                div()
                    .text_xs()
                    .text_color(danger)
                    .child(t(
                        "requests.preview.viaMissing",
                        "The host this request was sent through is gone. Choose another or Direct.",
                    ))
                    .into_any_element(),
            ),
            _ => {}
        }
        if let Some(text) = self.query_note(cx) {
            lines.push(
                note(text.clone(), cx)
                    .id("req-query-note")
                    .role(gpui_kit::Role::Status)
                    .aria_label(text)
                    .into_any_element(),
            );
        }
        if let Some(text) = self.restored_note(cx) {
            lines.push(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        note(text.clone(), cx)
                            .id("req-restored")
                            .role(gpui_kit::Role::Status)
                            .aria_label(text),
                    )
                    .child(
                        Button::new("req-restored-undo")
                            .xsmall()
                            .label(t("common.undo", "Undo"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.undo_restore(window, cx)),
                            ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(host) = &preview.plain_http_host {
            lines.push(
                div()
                    .text_xs()
                    .text_color(warning)
                    .child(tf(
                        "requests.preview.plainHttp",
                        "{names} is sent over unencrypted HTTP to {host}.",
                        &[("names", &preview.secrets.join(", ")), ("host", host)],
                    ))
                    .into_any_element(),
            );
        }
        if let Some(e) = &self.save_error {
            lines.push(
                div()
                    .text_xs()
                    .text_color(danger)
                    .child(e.clone())
                    .into_any_element(),
            );
        } else if self.saved_once && !self.saving && !self.dirty(cx) {
            lines.push(note(t("requests.bar.saved", "Saved"), cx).into_any_element());
        }
        (!lines.is_empty()).then(|| v_flex().gap_1().children(lines).into_any_element())
    }

    /// What each reference of a value resolves to, for the line under the row.
    fn value_note(&self, template: &str, cx: &App) -> Option<SharedString> {
        let model = AppModel::global(cx).read(cx);
        let config = model.config.as_ref()?;
        let env = self.environment(cx);
        let hints = requests::reference_hints(
            config,
            self.project_id.as_deref(),
            env.as_ref().map(|(id, _)| id.as_str()),
            template,
        );
        let parts: Vec<String> = hints
            .iter()
            .map(|h| {
                let layer = match &h.level {
                    Some(Level::Environment(_)) => {
                        env.as_ref().map(|(_, n)| n.clone()).unwrap_or_default()
                    }
                    Some(Level::Project(_)) => {
                        t("requests.table.layerProject", "project").to_string()
                    }
                    Some(Level::Global) | None => {
                        t("requests.table.layerGlobal", "global").to_string()
                    }
                };
                match (&h.level, h.secret, &h.value) {
                    (None, _, _) => match &env {
                        Some((_, env)) => tf(
                            "requests.table.valueHintMissing",
                            "Missing in {env}: {name}",
                            &[("env", env), ("name", &h.name)],
                        ),
                        None => tf(
                            "requests.table.valueHintMissingNone",
                            "Missing: {name}",
                            &[("name", &h.name)],
                        ),
                    },
                    (_, true, _) => tf(
                        "requests.table.valueHintSecret",
                        "{name} → •••••• (secret, {layer})",
                        &[("name", &h.name), ("layer", &layer)],
                    ),
                    (_, false, value) => tf(
                        "requests.table.valueHint",
                        "{name} → {value} ({layer})",
                        &[
                            ("name", &h.name),
                            ("value", value.as_deref().unwrap_or("")),
                            ("layer", &layer),
                        ],
                    ),
                }
                .to_string()
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join("   ").into())
    }

    fn table(
        &self,
        id: &'static str,
        rows: &Entity<KvRows>,
        add_label: SharedString,
        empty: SharedString,
        cx: &App,
    ) -> KvTable {
        let state = rows.read(cx);
        let kv_rows: Vec<KvRow> = state
            .rows
            .iter()
            .map(|r| KvRow {
                key: r.key.clone(),
                value: r.value.clone(),
                enabled: r.enabled,
                note: self.value_note(&r.value.read(cx).value(), cx),
                error: None,
            })
            .collect();
        let full = state.rows.len() >= MAX_ROWS;
        let (toggle, remove, add) = (rows.clone(), rows.clone(), rows.clone());
        KvTable::new(
            id,
            t("requests.table.key", "Key"),
            t("requests.table.value", "Value"),
        )
        .rows(kv_rows)
        .empty(empty)
        .full(full.then(|| t("requests.table.max", "100 rows at most")))
        .on_toggle(move |i, on, _, cx| toggle.update(cx, |r, cx| r.set_enabled(i, on, cx)))
        .on_remove(move |i, _, cx| remove.update(cx, |r, cx| r.remove(i, cx)))
        .on_add(add_label, move |window, cx| {
            add.update(cx, |r, cx| r.add(window, cx))
        })
    }

    fn auto_headers(&self, cx: &App) -> impl IntoElement {
        let preview = self.preview(cx);
        let url = (preview.state == PreviewState::Ok).then_some(preview.url.as_str());
        let key_name = self.resolved_key_name(cx);
        let headers = format::automatic_headers(&self.draft(cx), url, key_name.as_deref());
        let theme = cx.theme();
        let mono = crate::terminal::mono_font(cx);
        v_flex()
            .gap_1()
            .pt_3()
            .child(div().text_sm().font_semibold().child(tf(
                "requests.headers.auto",
                "Automatic headers ({count})",
                &[("count", &headers.len().to_string())],
            )))
            .child(note(
                t(
                    "requests.headers.autoNote",
                    "A header you add with the same name replaces the automatic one.",
                ),
                cx,
            ))
            .children(headers.into_iter().map(|h| {
                let value: SharedString = match (h.value, h.hint) {
                    (Some(v), _) => v.into(),
                    (None, Some(format::AutoHint::Length)) => {
                        t("requests.headers.autoLength", "set when sending")
                    }
                    (None, _) => t("requests.headers.autoHost", "from the URL"),
                };
                h_flex()
                    .gap_3()
                    .text_xs()
                    .font_family(mono.clone())
                    .when(h.overridden, |d| d.line_through())
                    .child(
                        div()
                            .w(px(160.))
                            .text_color(theme.muted_foreground)
                            .child(h.name),
                    )
                    .child(div().flex_1().truncate().child(value))
                    .when(h.overridden, |d| {
                        d.child(note(t("requests.headers.overridden", "Replaced"), cx))
                    })
            }))
    }

    fn body_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let selected = BODY_KINDS
            .iter()
            .position(|k| *k == self.body_kind)
            .unwrap_or(0);
        let kinds = TabBar::new("req-body-kind")
            .segmented()
            .small()
            .children(BODY_KINDS.map(|k| Tab::new().label(body_kind_label(k))))
            .selected_index(selected)
            .on_click(move |ix, _, cx| {
                let _ = this.update(cx, |v, cx| v.set_body_kind(BODY_KINDS[*ix], cx));
            });
        let content: AnyElement = match self.body_kind {
            BodyKind::None => {
                note(t("requests.body.none", "This request has no body."), cx).into_any_element()
            }
            BodyKind::Raw => {
                let text = self.body_text.read(cx).value();
                let format = self.raw_body_format(cx).filter(|f| f.editable());
                let blocked = if text.trim().is_empty() {
                    Some(None)
                } else if text.len() > carapace_core::http::format::PRETTY_CAP {
                    Some(Some(t(
                        "requests.body.formatTooLarge",
                        "Formatting off for bodies over 1 MB",
                    )))
                } else if format.is_none() {
                    Some(Some(t(
                        "requests.body.formatUnsupported",
                        "No formatter for this content type",
                    )))
                } else {
                    None
                };
                let this = cx.entity().downgrade();
                v_flex()
                    .gap_2()
                    .flex_1()
                    .min_h(px(160.))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(note(t("requests.body.contentType", "Content type"), cx))
                            .child(
                                div()
                                    .w(px(240.))
                                    .child(Input::new(&self.content_type).small()),
                            )
                            .child(
                                Button::new("req-body-format")
                                    .small()
                                    .ghost()
                                    .label(t("requests.body.format", "Format"))
                                    .disabled(blocked.is_some())
                                    .when_some(blocked.flatten(), |b, why| b.tooltip(why))
                                    .on_click(move |_, window, cx| {
                                        let _ = this.update(cx, |v, cx| v.format_body(window, cx));
                                    }),
                            ),
                    )
                    .when_some(self.format_failed, |d, (failed, why)| {
                        let message = match why {
                            Refusal::Invalid => tf(
                                "requests.body.formatFailed",
                                "Not valid {format}. Nothing was changed.",
                                &[("format", failed.name())],
                            ),
                            Refusal::Unsafe => tf(
                                "requests.body.formatUnsafe",
                                "This {format} cannot be formatted without changing its content. Nothing was changed.",
                                &[("format", failed.name())],
                            ),
                            Refusal::GaveUp => t(
                                "requests.body.formatGaveUp",
                                "Formatting stopped: too slow, nested too deeply, or other bodies are still formatting. Nothing was changed.",
                            ),
                        };
                        d.child(
                            div()
                                .text_xs()
                                .text_color(crate::theme::status_text(cx.theme().warning, cx))
                                .child(message),
                        )
                    })
                    .child(self.body_editor(cx))
                    .into_any_element()
            }
            BodyKind::Json => {
                let text = self.body_text.read(cx).value();
                let error = format::json_error_line(&text);
                let this = cx.entity().downgrade();
                v_flex()
                    .gap_2()
                    .flex_1()
                    .min_h(px(160.))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("req-body-format")
                                    .small()
                                    .ghost()
                                    .label(t("requests.body.format", "Format"))
                                    .disabled(error.is_some())
                                    .when(error.is_some(), |b| {
                                        b.tooltip(t(
                                            "requests.body.formatBlocked",
                                            "Fix the JSON first",
                                        ))
                                    })
                                    .on_click(move |_, window, cx| {
                                        let _ = this.update(cx, |v, cx| v.format_body(window, cx));
                                    }),
                            )
                            .when_some(error, |d, line| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(crate::theme::status_text(
                                            cx.theme().warning,
                                            cx,
                                        ))
                                        .child(tf(
                                            "requests.body.invalidJson",
                                            "Not valid JSON at line {line}. It is sent as typed.",
                                            &[("line", &line.to_string())],
                                        )),
                                )
                            }),
                    )
                    .child(self.body_editor(cx))
                    .into_any_element()
            }
            BodyKind::Form => self
                .table(
                    "req-form",
                    &self.form,
                    t("requests.table.addField", "Add field"),
                    t("requests.table.emptyFields", "No fields."),
                    cx,
                )
                .into_any_element(),
            BodyKind::Multipart => v_flex()
                .gap_2()
                .child(self.table(
                    "req-parts",
                    &self.parts,
                    t("requests.table.addPart", "Add part"),
                    t("requests.table.emptyParts", "No parts."),
                    cx,
                ))
                .child(note(
                    t(
                        "requests.body.filePartsLater",
                        "File parts are not supported yet.",
                    ),
                    cx,
                ))
                .into_any_element(),
        };
        v_flex()
            .gap_3()
            .size_full()
            .child(kinds)
            .child(content)
            .into_any_element()
    }

    fn body_editor(&self, cx: &App) -> impl IntoElement {
        let too_large = self.body_text.read(cx).value().len() > 1024 * 1024;
        v_flex()
            .flex_1()
            .min_h(px(140.))
            .child(
                Editor::new(&self.body_text)
                    .h_full()
                    .aria_label(t("requests.body.editor", "Request body")),
            )
            .when(too_large, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(t("requests.body.tooLarge", "The body is larger than 1 MB.")),
                )
            })
    }

    fn auth_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let selected = AUTH_KINDS
            .iter()
            .position(|k| *k == self.auth_kind)
            .unwrap_or(0);
        let kinds = TabBar::new("req-auth-kind")
            .segmented()
            .small()
            .children(AUTH_KINDS.map(|k| Tab::new().label(auth_kind_label(k))))
            .selected_index(selected)
            .on_click(move |ix, _, cx| {
                let _ = this.update(cx, |v, cx| v.set_auth_kind(AUTH_KINDS[*ix], cx));
            });
        let danger = cx.theme().danger;
        let secret_field =
            |label: SharedString, input: &Entity<gpui_kit::component::input::InputState>| {
                let value = input.read(cx).value().to_string();
                let error = if value.trim().is_empty() {
                    Some(t("requests.auth.required", "Pick a secret variable."))
                } else {
                    validate::secret_reference(&label, &value).err()
                };
                v_flex()
                    .gap_1()
                    .child(note(label.clone(), cx))
                    .child(Input::new(input).small().aria_label(label))
                    .when_some(error, |d, e| {
                        d.child(div().text_xs().text_color(danger).child(e))
                    })
            };
        let content: AnyElement = match self.auth_kind {
            AuthKind::None => {
                note(t("requests.auth.none", "No authentication is sent."), cx).into_any_element()
            }
            AuthKind::Basic => v_flex()
                .gap_3()
                .max_w(px(480.))
                .child(
                    v_flex()
                        .gap_1()
                        .child(note(t("requests.auth.username", "Username"), cx))
                        .child(Input::new(&self.username).small()),
                )
                .child(secret_field(
                    t("requests.auth.password", "Password"),
                    &self.password,
                ))
                .into_any_element(),
            AuthKind::Bearer => v_flex()
                .gap_3()
                .max_w(px(480.))
                .child(secret_field(t("requests.auth.token", "Token"), &self.token))
                .into_any_element(),
            AuthKind::ApiKey => {
                let value = div().id("req-auth-value").child(secret_field(
                    t("requests.auth.apiKey.value", "Value"),
                    &self.api_key_value,
                ));
                self.api_key_fields(value.into_any_element(), cx)
            }
        };
        v_flex()
            .gap_3()
            .child(kinds)
            .child(content)
            .when(self.auth_kind != AuthKind::None, |d| {
                d.child(note(
                    t(
                        "requests.auth.hint",
                        "Secret variables are defined in the project's or global Variables. Their values stay in the system keychain.",
                    ),
                    cx,
                ))
            })
            .into_any_element()
    }

    fn api_key_fields(&self, value: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let place = self.api_key_place;
        let selected = API_KEY_PLACES.iter().position(|p| *p == place).unwrap_or(0);
        let places = TabBar::new("req-auth-place")
            .segmented()
            .small()
            .children(API_KEY_PLACES.map(|p| {
                Tab::new().label(match p {
                    ApiKeyPlace::Header => t("requests.auth.apiKey.header", "Header"),
                    ApiKeyPlace::Query => t("requests.auth.apiKey.query", "Query parameter"),
                })
            }))
            .selected_index(selected)
            .on_click(move |ix, window, cx| {
                let _ = this.update(cx, |v, cx| {
                    v.set_api_key_place(API_KEY_PLACES[*ix], window, cx)
                });
            });
        let typed = self.api_key_name.read(cx).value();
        let name_error = if typed.trim().is_empty() {
            Some(t("requests.auth.apiKey.nameRequired", "Enter a name."))
        } else {
            self.resolved_key_name(cx)
                .and_then(|name| carapace_core::vars::api_key_name(place, &name).err())
                .map(|text| error_text(&CommandError::new("invalid_input", text)))
        };
        let name_label = t("requests.auth.apiKey.name", "Name");
        let line = self.api_key_note(cx).map(|n| match n {
            ApiKeyNote::SentAs(preview) => tf(
                "requests.auth.apiKey.sentAs",
                "Sent as {preview}",
                &[("preview", &preview)],
            ),
            ApiKeyNote::Replaced(name) => match place {
                ApiKeyPlace::Header => tf(
                    "requests.auth.apiKey.replacedHeader",
                    "Not used: Headers already has {name}.",
                    &[("name", &name)],
                ),
                ApiKeyPlace::Query => tf(
                    "requests.auth.apiKey.replacedParam",
                    "Not used: Params already has {name}.",
                    &[("name", &name)],
                ),
            },
        });
        v_flex()
            .gap_3()
            .max_w(px(480.))
            .child(
                v_flex()
                    .gap_1()
                    .items_start()
                    .child(note(t("requests.auth.apiKey.place", "Send in"), cx))
                    .child(places),
            )
            .child(
                v_flex()
                    .id("req-auth-name")
                    .gap_1()
                    .child(note(name_label.clone(), cx))
                    .child(
                        Input::new(&self.api_key_name)
                            .small()
                            .aria_label(name_label),
                    )
                    .when_some(self.value_note(&typed, cx), |d, hint| {
                        d.child(note(hint, cx))
                    })
                    .when_some(name_error, |d, e| {
                        d.child(div().text_xs().text_color(cx.theme().danger).child(e))
                    }),
            )
            .child(value)
            .when_some(line, |d, line| d.child(note(line, cx).id("req-auth-note")))
            .into_any_element()
    }

    fn settings_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let timeout = self.timeout.read(cx).value();
        let valid = timeout
            .trim()
            .parse::<u32>()
            .is_ok_and(|n| (1..=300).contains(&n));
        v_flex()
            .gap_4()
            .max_w(px(480.))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("req-follow-redirects")
                            .checked(self.follow_redirects)
                            .label(t("requests.settings.redirects", "Follow redirects"))
                            .on_click(move |on, _, cx| {
                                let _ = this.update(cx, |v, cx| v.set_follow_redirects(*on, cx));
                            }),
                    )
                    .child(note(
                        t("requests.settings.redirectsNote", "Up to 10 redirects"),
                        cx,
                    )),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(note(t("requests.settings.timeout", "Timeout"), cx))
                    .child(div().w(px(120.)).child(Input::new(&self.timeout).small()))
                    .child(if valid {
                        note(t("requests.settings.timeoutNote", "Seconds, 1 to 300"), cx)
                    } else {
                        div().text_xs().text_color(cx.theme().danger).child(t(
                            "requests.settings.timeoutRange",
                            "Enter a number of seconds from 1 to 300.",
                        ))
                    }),
            )
            .into_any_element()
    }

    fn sections(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let selected = SECTIONS
            .iter()
            .position(|s| *s == self.section)
            .unwrap_or(0);
        let tabs = TabBar::new("req-sections")
            .underline()
            .small()
            .children(SECTIONS.map(|s| self.section_tab(s, cx)))
            .selected_index(selected)
            .on_click(move |ix, _, cx| {
                let _ = this.update(cx, |v, cx| v.set_section(SECTIONS[*ix], cx));
            });
        let content: AnyElement = match self.section {
            Section::Params => self
                .table(
                    "req-params",
                    &self.query,
                    t("requests.table.addParam", "Add parameter"),
                    t("requests.table.emptyParams", "No query parameters."),
                    cx,
                )
                .into_any_element(),
            Section::Headers => v_flex()
                .child(self.table(
                    "req-headers",
                    &self.headers,
                    t("requests.table.addHeader", "Add header"),
                    t("requests.table.emptyHeaders", "No headers."),
                    cx,
                ))
                .child(self.auto_headers(cx))
                .into_any_element(),
            Section::Body => self.body_section(cx),
            Section::Auth => self.auth_section(cx),
            Section::Settings => self.settings_section(cx),
        };
        let fill = self.section == Section::Body
            && matches!(self.body_kind, BodyKind::Raw | BodyKind::Json);
        v_flex()
            .size_full()
            .child(div().px_4().child(tabs))
            .child(if fill {
                div()
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .py_3()
                    .child(content)
                    .into_any_element()
            } else {
                div()
                    .id("req-section")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(div().px_4().py_3().child(content))
                    .into_any_element()
            })
            .into_any_element()
    }
}

impl Render for RequestView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let place = {
            let model = AppModel::global(cx).read(cx);
            model
                .node(&self.request_id)
                .map(|n| crate::manage::location::path(model, n.project_id(), n.parent_id()))
        };
        let muted = cx.theme().muted_foreground;
        let bar = self.bar(cx);
        let preview = self.preview_line(cx);
        let sections = self.sections(cx);
        let response = response::panel(self, cx);
        v_flex()
            .id("request")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(
                cx.listener(|this, _: &SendRequest, window, cx| this.send_or_cancel(window, cx)),
            )
            .on_action(cx.listener(|this, _: &SaveRequest, window, cx| this.save(window, cx)))
            .size_full()
            .child(
                v_flex()
                    .gap_2()
                    .px_4()
                    .pt_3()
                    .pb_2()
                    .when_some(place, |d, place| {
                        d.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .text_xs()
                                .text_color(muted)
                                .child(Icon::new(IconName::Folder).xsmall())
                                .child(place),
                        )
                    })
                    .child(bar)
                    .when_some(preview, |d, p| d.child(p)),
            )
            .child(
                // The panels keep their heights in pixels: in the flow, they would stretch the
                // window when a line appears above them.
                div().flex_1().min_h_0().relative().child(
                    div().absolute().inset_0().child(
                        v_resizable("request-split")
                            .child(
                                resizable_panel()
                                    .size(px(320.))
                                    .size_range(px(120.)..px(2000.))
                                    .child(sections),
                            )
                            .child(resizable_panel().child(response)),
                    ),
                ),
            )
    }
}
