use carapace_core::config::HistoryMode;
use carapace_core::config::model::EnvironmentKind;
use carapace_core::error::CommandError;
use carapace_core::http::history::{Detail, HistoryError, Outcome, Row, StoredBody, Summary};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Editor;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, uniform_list,
};

use super::super::format;
use super::super::response;
use super::super::view::{METHODS, ResponseTab};
use super::{CONTEXT, Entry, HistoryView, Listing, Opened, mode, problem, when};
use crate::i18n::{error_text, t, tf};
use crate::shell::workspace::Workspace;
use crate::ui::{EmptyState, MethodBadge};

fn outcome_text(outcome: &Outcome) -> SharedString {
    match outcome {
        Outcome::Response { status, reason } => {
            format!("{status} {reason}").trim().to_owned().into()
        }
        Outcome::Failed(_) => t("history.failed", "Failed"),
        Outcome::Cancelled => t("history.cancelled", "Cancelled"),
    }
}

fn outcome_tag(outcome: &Outcome) -> Tag {
    match outcome {
        Outcome::Response { status, .. } => response::status_tag(*status),
        Outcome::Failed(_) => Tag::danger(),
        Outcome::Cancelled => Tag::secondary(),
    }
    .small()
    .child(outcome_text(outcome))
}

/// The title a failed send shows, and its text.
fn failure_text(outcome: &Outcome) -> Option<(SharedString, SharedString)> {
    let Outcome::Failed(failure) = outcome else {
        return None;
    };
    let e = CommandError::from(failure.error());
    Some((response::failure(&e).0, error_text(&e)))
}

/// "14:02:31 · 124 ms · 3.4 KB": what a row says before the environment.
fn facts(row: &Row, s: &Summary) -> String {
    let mut parts = vec![when(row.at), format::duration(s.duration_ms)];
    parts.extend(s.body_bytes.map(format::size));
    parts.extend(failure_text(&s.outcome).map(|(title, _)| title.to_string()));
    parts.join(" · ")
}

fn is_production(s: &Summary) -> bool {
    s.environment
        .as_ref()
        .is_some_and(|e| e.kind == EnvironmentKind::Production)
}

/// "via web-1" and the environment, as two texts.
fn place(s: &Summary) -> (Option<SharedString>, Option<SharedString>) {
    let via = s.via.as_ref().map(|via| {
        tf(
            "requests.response.via",
            "via {host}",
            &[("host", &via.name)],
        )
    });
    let environment = s.environment.as_ref().map(|e| match via {
        Some(_) => e.name.clone().into(),
        None => tf("history.in", "in {env}", &[("env", &e.name)]),
    });
    (via, environment)
}

/// What a screen reader says for a row.
pub(super) fn spoken(row: &Row) -> String {
    let Some(s) = &row.summary else {
        return format!(
            "{}, {}",
            t("history.unreadable", "Unreadable entry"),
            when(row.at)
        );
    };
    let (via, environment) = place(s);
    let mut parts = vec![
        outcome_text(&s.outcome).to_string(),
        s.method.clone(),
        s.url.clone(),
        facts(row, s).replace(" · ", ", "),
    ];
    parts.extend(via.map(|v| v.to_string()));
    parts.extend(environment.map(|e| e.to_string()));
    if is_production(s) {
        parts.push(t("history.production", "Production").to_lowercase());
    }
    parts.join(", ")
}

/// `lead`, then where the send went, on one line.
fn line(id: impl Into<SharedString>, lead: Option<String>, s: &Summary) -> Div {
    let (via, environment) = place(s);
    let mut text = lead.unwrap_or_default();
    let mut add = |part: &str| {
        if !text.is_empty() {
            text.push_str(" · ");
        }
        text.push_str(part);
    };
    if let Some(via) = &via {
        add(via);
    }
    let production = is_production(s);
    match &environment {
        Some(name) if !production => add(name),
        Some(_) => add(""),
        None => {}
    }
    h_flex()
        .gap_1()
        .min_w_0()
        .child(div().min_w_0().truncate().child(text.trim_end().to_owned()))
        .when(production, |d| {
            d.child(
                div()
                    .id(id.into())
                    .flex_shrink_0()
                    .child(Icon::new(IconName::TriangleAlert).xsmall())
                    .tooltip(|window, cx| {
                        Tooltip::new(t("history.production", "Production")).build(window, cx)
                    }),
            )
            .children(environment.map(|name| div().min_w_0().truncate().child(name)))
        })
}

fn status(id: &'static str, text: SharedString, cx: &App) -> Stateful<Div> {
    response::muted(text.clone(), cx)
        .id(id)
        .role(Role::Status)
        .aria_label(text)
}

fn open_settings_button() -> Button {
    Button::new("history-open-settings")
        .small()
        .label(t("history.openSettings", "Open Settings"))
        .on_click(|_, _, cx| Workspace::global(cx).update(cx, |w, cx| w.open_settings(cx)))
}

impl HistoryView {
    fn trash(&self, id: impl Into<SharedString>, at: i64) -> Button {
        // The tooltip is also the name a screen reader says.
        Button::new(id.into())
            .ghost()
            .xsmall()
            .icon(IconName::Trash)
            .tooltip(format!(
                "{}, {}",
                t("history.delete", "Delete entry"),
                when(at)
            ))
    }

    fn row(&self, ix: usize, row: &Row, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let selected = ix == self.selected;
        let group = SharedString::from(format!("history-row-{ix}"));
        let content: AnyElement = match &row.summary {
            Some(s) => {
                let url = SharedString::from(s.url.clone());
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .children(
                                METHODS
                                    .into_iter()
                                    .find(|m| m.as_str() == s.method)
                                    .map(|m| MethodBadge::new(m).short(true)),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("history-url-{ix}")))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_family(crate::terminal::mono_font(cx))
                                    .child(url.clone())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(url.clone()).build(window, cx)
                                    }),
                            ),
                    )
                    .child(
                        line(format!("history-production-{ix}"), Some(facts(row, s)), s)
                            .text_xs()
                            .text_color(muted),
                    )
                    .into_any_element()
            }
            None => v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .child(t("history.unreadable", "Unreadable entry")),
                )
                .child(div().text_xs().text_color(muted).child(when(row.at)))
                .into_any_element(),
        };
        let trash = self
            .trash(format!("history-delete-{ix}"), row.at)
            .tab_stop(selected)
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.select(ix, cx);
                this.ask_delete(window, cx);
            }));
        h_flex()
            .id(group.clone())
            .group(group.clone())
            .role(Role::ListBoxOption)
            .aria_label(spoken(row))
            .aria_selected(selected)
            .aria_position_in_set(ix + 1)
            .aria_size_of_set(self.rows().len())
            .h_12()
            .w_full()
            .px_2()
            .gap_3()
            .items_center()
            .border_1()
            .rounded(theme.radius)
            .map(|d| {
                if selected {
                    d.bg(theme.list_active)
                        .border_color(theme.list_active_border)
                } else {
                    d.border_color(gpui_kit::transparent_black())
                        .hover(|s| s.bg(theme.list_hover))
                }
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open_entry(ix, window, cx)))
            .child(
                h_flex()
                    .w_24()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .children(row.summary.as_ref().map(|s| outcome_tag(&s.outcome))),
            )
            .child(content)
            .child(
                div()
                    .flex_shrink_0()
                    .when(!selected, |d| {
                        d.invisible().group_hover(group, |s| s.visible())
                    })
                    .child(trash),
            )
            .into_any_element()
    }

    fn list_header(&self, cx: &Context<Self>) -> Div {
        let count = self.rows().len();
        h_flex()
            .gap_3()
            .items_center()
            .flex_wrap()
            .child(
                Button::new("history-back")
                    .small()
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .label(t("history.backToResponse", "Response"))
                    .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
            )
            .child(div().text_sm().child(if count == 0 {
                t("history.button", "History")
            } else {
                tf(
                    "history.title",
                    "History · {count, plural, one {# entry} other {# entries}}",
                    &[("count", &count.to_string())],
                )
            }))
            .child(div().flex_1())
            .when(count > 0, |d| {
                d.child(
                    Button::new("history-clear")
                        .small()
                        .ghost()
                        .label(t("history.clear", "Clear…"))
                        .on_click(cx.listener(|this, _, window, cx| this.ask_clear(window, cx))),
                )
            })
    }

    fn retry_button(&self, cx: &Context<Self>) -> Button {
        Button::new("history-retry")
            .small()
            .icon(IconName::RefreshCw)
            .label(t("common.retry", "Retry"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus.focus(window, cx);
                match this.entry.as_ref().map(|e| e.row.clone()) {
                    Some(row) => this.load_entry(row, window, cx),
                    None => this.retry(cx),
                }
            }))
    }

    fn failed(&self, e: HistoryError, cx: &Context<Self>) -> AnyElement {
        let (title, text) = problem(e);
        let retry = !matches!(e, HistoryError::NoKey | HistoryError::Newer);
        let start_new = matches!(e, HistoryError::NoKey | HistoryError::Damaged);
        div()
            .id("history-error")
            .size_full()
            .child(
                EmptyState::new(title)
                    .icon(IconName::TriangleAlert)
                    .description(text)
                    .announced()
                    .when(retry, |d| d.child(self.retry_button(cx)))
                    .when(start_new, |d| {
                        d.child(
                            Button::new("history-start-new")
                                .small()
                                .label(t("history.error.startNew", "Start a new history…"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.ask_start_new(window, cx)
                                })),
                        )
                    })
                    .size_full(),
            )
            .into_any_element()
    }

    fn list(&self, cx: &mut Context<Self>) -> AnyElement {
        let off = mode(cx) == HistoryMode::Off;
        let content: AnyElement = match &self.list {
            Listing::Loading { slow: false } => div().into_any_element(),
            Listing::Loading { slow: true } => loading(),
            Listing::Failed(e) => self.failed(*e, cx),
            Listing::Ready(rows) if rows.is_empty() => {
                let state = if off {
                    EmptyState::new(t("history.off.title", "History is off"))
                        .description(t("history.off.text", "Sends are not recorded."))
                        .child(open_settings_button())
                } else {
                    EmptyState::new(t("history.empty.title", "No history yet")).description(t(
                        "history.empty.text",
                        "Each send of this request is listed here.",
                    ))
                };
                div()
                    .id("history-empty")
                    .size_full()
                    .child(state.announced().size_full())
                    .into_any_element()
            }
            Listing::Ready(rows) => div()
                .id("history-list")
                .role(Role::ListBox)
                .aria_label(t("history.button", "History"))
                .size_full()
                .child(
                    uniform_list(
                        "history-rows",
                        rows.len(),
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .filter_map(|ix| Some(this.row(ix, this.rows().get(ix)?, cx)))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .into_any_element(),
        };
        let note = (off && !self.rows().is_empty()).then(|| {
            status(
                "history-off-note",
                t(
                    "history.off.note",
                    "History is off. New sends are not recorded.",
                ),
                cx,
            )
        });
        v_flex()
            .size_full()
            .gap_2()
            .child(self.list_header(cx))
            .children(note)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn entry_header(&self, entry: &Entry, s: &Summary, cx: &Context<Self>) -> Div {
        let time = when(entry.row.at);
        let sent_at = match &s.environment {
            Some(e) => tf(
                "history.sentAtIn",
                "Sent {time} in {env}",
                &[("time", &time), ("env", &e.name)],
            ),
            None => tf("history.sentAt", "Sent {time}", &[("time", &time)]),
        };
        let definition = match &entry.detail {
            Opened::Ready(detail) => Some(&detail.definition),
            _ => None,
        };
        let same = definition.is_some_and(|d| {
            self.request
                .upgrade()
                .is_some_and(|r| r.read(cx).draft(cx) == *d)
        });
        h_flex()
            .gap_3()
            .items_center()
            .child(
                Button::new("history-back")
                    .small()
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .label(t("history.backToList", "History"))
                    .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
            )
            .child(div().flex_1().min_w_0().text_sm().truncate().child(sent_at))
            .child(
                Button::new("history-restore")
                    .small()
                    .icon(IconName::RotateCcw)
                    .label(t("history.restore", "Restore request"))
                    .disabled(same || definition.is_none())
                    .when(same, |b| {
                        b.tooltip(t(
                            "history.restoreSame",
                            "The editor already has this request",
                        ))
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx))),
            )
            .child(
                self.trash("history-delete", entry.row.at)
                    .on_click(cx.listener(|this, _, window, cx| this.ask_delete(window, cx))),
            )
    }

    fn entry(&self, entry: &Entry, s: &Summary, cx: &mut Context<Self>) -> AnyElement {
        let header = self.entry_header(entry, s, cx);
        let content = match &entry.detail {
            Opened::Loading { slow: false } => div().into_any_element(),
            Opened::Loading { slow: true } => loading(),
            Opened::Failed(HistoryError::Unreadable) => {
                EmptyState::new(t("history.unreadable", "Unreadable entry"))
                    .announced()
                    .size_full()
                    .into_any_element()
            }
            Opened::Failed(e) => self.failed(*e, cx),
            Opened::Ready(detail) => self.detail(entry, s, detail, cx),
        };
        v_flex()
            .id("history-entry")
            .size_full()
            .gap_2()
            .child(header)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn detail(
        &self,
        entry: &Entry,
        s: &Summary,
        detail: &Detail,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let stored = detail.response.as_ref();
        let is_text = matches!(stored.map(|r| &r.body), Some(StoredBody::Text { .. }));
        let facts = h_flex()
            .gap_3()
            .items_center()
            .flex_wrap()
            .child(outcome_tag(&s.outcome))
            .child(div().text_sm().child(format::duration(s.duration_ms)))
            .children(
                s.body_bytes
                    .map(|bytes| div().text_sm().child(format::size(bytes))),
            )
            .children(
                stored
                    .and_then(|r| r.redirect_held.as_deref())
                    .map(|host| response::redirect_held(host, cx)),
            )
            .child(
                line("history-production", None, s)
                    .text_sm()
                    .text_color(theme.muted_foreground),
            )
            .child(div().flex_1())
            .when(is_text, |d| {
                d.child(
                    Button::new("resp-pretty")
                        .small()
                        .ghost()
                        .label(if self.pretty {
                            t("requests.response.raw", "Raw")
                        } else {
                            t("requests.response.pretty", "Pretty")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pretty = !this.pretty;
                            this.show_body(window, cx);
                        })),
                )
                .child(
                    Button::new("resp-copy")
                        .small()
                        .ghost()
                        .icon(IconName::Copy)
                        .tooltip(t("requests.response.copy", "Copy body"))
                        .on_click(cx.listener(|this, _, window, cx| this.copy_body(window, cx))),
                )
            });
        // A send without a response has the request only.
        let tabs: &[ResponseTab] = match stored {
            Some(_) => &[
                ResponseTab::Body,
                ResponseTab::Headers,
                ResponseTab::Request,
            ],
            None => &[ResponseTab::Request],
        };
        let bar = TabBar::new("resp-tabs")
            .underline()
            .small()
            .children(tabs.iter().map(|tab| {
                Tab::new().label(match tab {
                    ResponseTab::Body => t("requests.response.tabs.body", "Body"),
                    ResponseTab::Headers => format!(
                        "{} {}",
                        t("requests.response.tabs.headers", "Headers"),
                        stored.map_or(0, |r| r.headers.len())
                    )
                    .into(),
                    ResponseTab::Request => t("requests.response.tabs.request", "Request"),
                })
            }))
            .selected_index(tabs.iter().position(|x| *x == entry.tab).unwrap_or(0))
            .on_click({
                let this = cx.entity().downgrade();
                move |ix, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(entry) = &mut this.entry
                            && let Some(tab) = tabs.get(*ix)
                        {
                            entry.tab = *tab;
                            cx.notify();
                        }
                    });
                }
            });
        let content: AnyElement = match (entry.tab, stored) {
            (ResponseTab::Body, Some(r)) => self.body_tab(&r.body, cx),
            (ResponseTab::Headers, Some(r)) => div()
                .id("resp-headers")
                .size_full()
                .overflow_y_scrollbar()
                .child(
                    v_flex()
                        .gap_2()
                        .when(r.headers_masked, |d| {
                            d.child(response::muted(
                                t(
                                    "history.headers.masked",
                                    "Sensitive values, such as cookies, are not stored.",
                                ),
                                cx,
                            ))
                        })
                        .child(response::pairs(
                            r.headers
                                .iter()
                                .map(|(n, v)| (n.as_str(), v.as_str(), false)),
                            cx,
                        )),
                )
                .into_any_element(),
            (_, stored) => div()
                .id("resp-request")
                .size_full()
                .overflow_y_scrollbar()
                .child(response::request_tab(
                    &detail.sent,
                    stored.map_or(&[], |r| &r.redirects),
                    stored.map_or(&[], |r| &r.dropped_auth_hosts),
                    cx,
                ))
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .gap_2()
            .child(facts)
            .children(failure_text(&s.outcome).map(|(title, text)| {
                v_flex()
                    .gap_1()
                    .text_sm()
                    .child(div().text_color(theme.danger).child(title))
                    .child(div().child(text))
            }))
            .children(stored.filter(|r| !r.redacted_names.is_empty()).map(|r| {
                div()
                    .text_xs()
                    .text_color(crate::theme::status_text(theme.warning, cx))
                    .child(tf(
                        "history.body.redacted",
                        "The server sent back the value of {names}. It is stored as ••••••.",
                        &[("names", &r.redacted_names.join(", "))],
                    ))
            }))
            .child(bar)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn body_tab(&self, body: &StoredBody, cx: &Context<Self>) -> AnyElement {
        let missing = |state: EmptyState| {
            div()
                .id("history-body-missing")
                .size_full()
                .child(state.size_full())
                .into_any_element()
        };
        let not_stored =
            || EmptyState::new(t("history.body.off.title", "Response body not stored"));
        match body {
            StoredBody::Off => missing(
                not_stored()
                    .description(t(
                        "history.body.off.text",
                        "Response bodies can hold tokens or personal data. Carapace keeps them only if you turn it on in Settings.",
                    ))
                    .child(open_settings_button()),
            ),
            StoredBody::Empty => missing(EmptyState::new(t(
                "requests.response.noBody",
                "No body.",
            ))),
            StoredBody::Binary {
                content_type,
                total_bytes,
            } => missing(not_stored().description(tf(
                "history.body.binary",
                "This response was not text ({type}, {size}). Only text is stored.",
                &[
                    (
                        "type",
                        &content_type.clone().unwrap_or_else(|| {
                            t("requests.response.unknownType", "Unknown type").to_string()
                        }),
                    ),
                    ("size", &format::size(*total_bytes)),
                ],
            ))),
            StoredBody::Text {
                stored_bytes,
                total_bytes,
                cut,
                ..
            } => v_flex()
                .size_full()
                .gap_1()
                .when(*cut, |d| {
                    d.child(div().text_xs().text_color(crate::theme::status_text(cx.theme().warning, cx)).child(tf(
                        "history.body.cut",
                        "Only the first {shown} of {total} was stored.",
                        &[
                            ("shown", &format::size(*stored_bytes)),
                            ("total", &format::size(*total_bytes)),
                        ],
                    )))
                })
                .child(
                    div().flex_1().min_h_0().child(
                        Editor::new(&self.body)
                            .readonly(true)
                            .h_full()
                            .aria_label(t("requests.response.body", "Response body")),
                    ),
                )
                .into_any_element(),
        }
    }
}

fn loading() -> AnyElement {
    let text = t("history.loading", "Loading history…");
    h_flex()
        .id("history-loading")
        .role(Role::Status)
        .aria_label(text.clone())
        .size_full()
        .justify_center()
        .gap_2()
        .text_sm()
        .child(Spinner::new().small())
        .child(text)
        .into_any_element()
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self
            .entry
            .as_ref()
            .and_then(|e| Some((e, e.row.summary.as_ref()?)))
        {
            Some((entry, summary)) => self.entry(entry, summary, cx),
            None => self.list(cx),
        };
        div()
            .id("history")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::on_previous))
            .on_action(cx.listener(Self::on_next))
            .on_action(cx.listener(Self::on_first))
            .on_action(cx.listener(Self::on_last))
            .on_action(cx.listener(Self::on_open))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_back))
            .size_full()
            .child(content)
    }
}
