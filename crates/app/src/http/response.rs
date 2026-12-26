//! The response half of a request tab: status, time and size, then the body (code view), the
//! headers and what was sent. Everything shown is masked by the core.

use carapace_core::error::CommandError;
use carapace_core::http::{BodyView, HttpResult, Redirect, Sent, Where};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Editor;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};

use super::format;
use super::view::{Phase, RequestView, ResponseTab};
use crate::connect::prompts::sentence;
use crate::i18n::{error_text, t, tf};
use crate::shell::workspace::Workspace;
use crate::ui::EmptyState;

const TABS: [ResponseTab; 3] = [
    ResponseTab::Body,
    ResponseTab::Headers,
    ResponseTab::Request,
];

pub(super) fn status_tag(status: u16) -> Tag {
    match status / 100 {
        2 => Tag::success(),
        4 => Tag::warning(),
        5 => Tag::danger(),
        _ => Tag::info(),
    }
}

fn param(e: &CommandError, name: &str) -> String {
    match e.params.get(name) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// The title of a failed send and the extra advice under its message.
pub(super) fn failure(e: &CommandError) -> (SharedString, Option<SharedString>) {
    match e.code {
        "missing_variables" => match e.params.get("env") {
            Some(_) => (
                tf(
                    "requests.error.missingTitle",
                    "Missing variables in {env}",
                    &[("env", &param(e, "env"))],
                ),
                None,
            ),
            None => (
                t("requests.error.missingTitleNone", "Missing variables"),
                None,
            ),
        },
        "secret_not_set" => (t("requests.error.secretTitle", "Secret not set"), None),
        "invalid_url" => (t("requests.error.invalidUrl", "Invalid URL"), None),
        "network" => (
            tf(
                "requests.error.network",
                "Could not reach {host}",
                &[("host", &param(e, "host"))],
            ),
            None,
        ),
        "via" => (
            tf(
                "requests.error.via",
                "Not sent through {via}",
                &[("via", &param(e, "via"))],
            ),
            None,
        ),
        "not_connected" => (t("requests.error.notConnected", "Not sent"), None),
        "tls" => (
            t("requests.error.tls", "Secure connection failed"),
            Some(t(
                "requests.error.tlsAlways",
                "Carapace always verifies certificates.",
            )),
        ),
        "timeout" => (
            tf(
                "requests.error.timeout",
                "No response within {seconds} s",
                &[("seconds", &param(e, "seconds"))],
            ),
            Some(t(
                "requests.error.timeoutBody",
                "Raise the timeout in Settings, or check the server.",
            )),
        ),
        "too_many_redirects" => (
            t("requests.error.redirects", "Too many redirects"),
            Some(t(
                "requests.error.redirectsBody",
                "Stopped after 10. Turn off Follow redirects to see the first one.",
            )),
        ),
        "protocol" => (t("requests.error.protocol", "Invalid response"), None),
        _ => (t("requests.error.failed", "Request failed"), None),
    }
}

pub(super) fn muted(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub(super) fn pairs<'a>(
    rows: impl Iterator<Item = (&'a str, &'a str, bool)>,
    cx: &App,
) -> AnyElement {
    let mono = crate::terminal::mono_font(cx);
    let name_color = cx.theme().muted_foreground;
    v_flex()
        .gap_1()
        .font_family(mono)
        .text_xs()
        .children(rows.map(move |(name, value, automatic)| {
            h_flex()
                .gap_3()
                .child(
                    div()
                        .w(gpui_kit::px(200.))
                        .flex_shrink_0()
                        .text_color(name_color)
                        .child(name.to_owned())
                        .when(automatic, |d| d.italic()),
                )
                .child(div().flex_1().min_w_0().child(value.to_owned()))
        }))
        .into_any_element()
}

pub(super) fn redirect_held(host: &str, cx: &App) -> gpui_kit::Div {
    div().text_sm().text_color(crate::theme::status_text(cx.theme().warning, cx)).child(tf(
        "requests.response.redirectHeld",
        "Redirect to {host} not followed: a request sent through a host only follows redirects to its own host and port.",
        &[("host", host)],
    ))
}

fn body_tab(view: &RequestView, result: &HttpResult, cx: &mut Context<RequestView>) -> AnyElement {
    let this = cx.entity().downgrade();
    match &result.body {
        BodyView::Empty => muted(t("requests.response.noBody", "No body."), cx).into_any_element(),
        BodyView::Binary {
            content_type,
            total_bytes,
            ..
        } => {
            let save = this.clone();
            EmptyState::new(t("requests.response.binaryTitle", "Binary body"))
                .description(tf(
                    "requests.response.binaryText",
                    "{type}, {size}. Save it to open it in another app.",
                    &[
                        (
                            "type",
                            &content_type.clone().unwrap_or_else(|| {
                                t("requests.response.unknownType", "Unknown type").to_string()
                            }),
                        ),
                        ("size", &format::size(*total_bytes)),
                    ],
                ))
                .child(
                    Button::new("resp-save-binary")
                        .small()
                        .icon(IconName::Download)
                        .label(t("requests.response.save", "Save body…"))
                        .on_click(move |_, window, cx| {
                            let _ = save.update(cx, |v, cx| v.save_body(window, cx));
                        }),
                )
                .size_full()
                .into_any_element()
        }
        BodyView::Text {
            shown_bytes,
            total_bytes,
            truncated,
            stopped_at_cap,
            ..
        } => {
            let theme = cx.theme();
            let warning = crate::theme::status_text(theme.warning, cx);
            v_flex()
                .size_full()
                .gap_1()
                .when(*truncated, |d| {
                    d.child(div().text_xs().text_color(warning).child(tf(
                        "requests.response.truncated",
                        "Showing the first {shown} of {total}. Save the body to get all of it.",
                        &[
                            ("shown", &format::size(*shown_bytes)),
                            ("total", &format::size(*total_bytes)),
                        ],
                    )))
                })
                .when(*stopped_at_cap, |d| {
                    d.child(div().text_xs().text_color(warning).child(tf(
                        "requests.response.stopped",
                        "The download stopped at {cap}.",
                        &[("cap", &format::size(carapace_core::http::KEEP_CAP as u64))],
                    )))
                })
                .when(*total_bytes as usize > format::PRETTY_CAP, |d| {
                    d.child(muted(
                        t(
                            "requests.response.prettyOff",
                            "Formatting off for bodies over 1 MB",
                        ),
                        cx,
                    ))
                })
                .child(
                    div().flex_1().min_h_0().child(
                        Editor::new(&view.response_body)
                            .readonly(true)
                            .h_full()
                            .aria_label(t("requests.response.body", "Response body")),
                    ),
                )
                .into_any_element()
        }
    }
}

pub(super) fn request_tab(
    sent: &Sent,
    redirects: &[Redirect],
    dropped_auth_hosts: &[String],
    cx: &App,
) -> AnyElement {
    let mono = crate::terminal::mono_font(cx);
    let mut lines: Vec<AnyElement> = Vec::new();
    if !redirects.is_empty() {
        let chain = redirects
            .iter()
            .map(|r| format!("{} {}", r.status, r.url))
            .collect::<Vec<_>>()
            .join(" → ");
        lines.push(
            muted(
                tf(
                    "requests.response.sent.redirects",
                    "Redirected {count, plural, one {once} other {# times}}: {chain}.",
                    &[("count", &redirects.len().to_string()), ("chain", &chain)],
                ),
                cx,
            )
            .into_any_element(),
        );
    }
    for host in dropped_auth_hosts {
        lines.push(
            muted(
                tf(
                    "requests.response.sent.droppedAuth",
                    "The credentials were not sent to {host}.",
                    &[("host", host)],
                ),
                cx,
            )
            .into_any_element(),
        );
    }
    if !sent.secrets.is_empty() {
        let list = sent
            .secrets
            .iter()
            .map(|s| {
                let place = match s.place {
                    Where::Query => t("requests.response.sent.where.query", "query"),
                    Where::Header => t("requests.response.sent.where.header", "header"),
                    Where::Body => t("requests.response.sent.where.body", "body"),
                    Where::Auth => t("requests.response.sent.where.auth", "auth"),
                };
                tf(
                    "requests.response.sent.secretAt",
                    "{name} ({where})",
                    &[("name", &s.name), ("where", &place)],
                )
                .to_string()
            })
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(
            muted(
                tf(
                    "requests.response.sent.secrets",
                    "Secrets used: {list}.",
                    &[("list", &list)],
                ),
                cx,
            )
            .into_any_element(),
        );
    }
    v_flex()
        .gap_2()
        .child(
            div()
                .font_family(mono.clone())
                .text_sm()
                .child(format!("{} {}", sent.method, sent.url)),
        )
        .children(lines)
        .child(pairs(
            sent.headers
                .iter()
                .map(|h| (h.name.as_str(), h.value.as_str(), h.automatic)),
            cx,
        ))
        .child(match &sent.body_preview {
            Some(body) => v_flex()
                .gap_1()
                .child(muted(t("requests.response.sentBody", "Sent body"), cx))
                .child(
                    div()
                        .font_family(mono)
                        .text_xs()
                        .whitespace_normal()
                        .child(body.clone()),
                )
                .into_any_element(),
            None => muted(t("requests.response.sent.noBody", "No body was sent."), cx)
                .into_any_element(),
        })
        .into_any_element()
}

fn done(view: &RequestView, result: &HttpResult, cx: &mut Context<RequestView>) -> AnyElement {
    let this = cx.entity().downgrade();
    let theme = cx.theme();
    let muted_color = theme.muted_foreground;
    let selected = TABS
        .iter()
        .position(|x| *x == view.response_tab)
        .unwrap_or(0);
    let tabs_handle = this.clone();
    let tabs = TabBar::new("resp-tabs")
        .underline()
        .small()
        .child(Tab::new().label(t("requests.response.tabs.body", "Body")))
        .child(Tab::new().label(format!(
            "{} {}",
            t("requests.response.tabs.headers", "Headers"),
            result.headers.len()
        )))
        .child(Tab::new().label(t("requests.response.tabs.request", "Request")))
        .selected_index(selected)
        .on_click(move |ix, _, cx| {
            let _ = tabs_handle.update(cx, |v, cx| {
                v.response_tab = TABS[*ix];
                cx.notify();
            });
        });
    let is_text = matches!(result.body, BodyView::Text { .. });
    let (copy, save, pretty) = (this.clone(), this.clone(), this.clone());
    let pretty_on = view.pretty;
    let size_hint = tf(
        "requests.response.sizeHint",
        "Body {body}, headers {headers}",
        &[
            ("body", &format::size(result.sizes.body)),
            ("headers", &format::size(result.sizes.headers)),
        ],
    );
    let time_hint = t(
        "requests.response.timeHint",
        "Total time, including redirects",
    );
    let header = h_flex()
        .gap_3()
        .items_center()
        .flex_wrap()
        .child(
            status_tag(result.status)
                .small()
                .child(format!("{} {}", result.status, result.reason)),
        )
        .child(
            div()
                .id("resp-time")
                .text_sm()
                .child(format::duration(result.duration_ms))
                .tooltip(move |window, cx| Tooltip::new(time_hint.clone()).build(window, cx)),
        )
        .child(
            div()
                .id("resp-size")
                .text_sm()
                .child(format::size(result.sizes.body))
                .tooltip(move |window, cx| Tooltip::new(size_hint.clone()).build(window, cx)),
        )
        .when_some(result.redirect_held.as_deref(), |d, host| {
            d.child(redirect_held(host, cx))
        })
        .map(|d| match (&result.via, &result.environment) {
            (Some(via), env) => {
                let text = match env {
                    Some(env) => tf(
                        "requests.response.viaIn",
                        "via {host} · {env}",
                        &[("host", &via.name), ("env", &env.name)],
                    ),
                    None => tf(
                        "requests.response.via",
                        "via {host}",
                        &[("host", &via.name)],
                    ),
                };
                d.child(div().text_sm().text_color(muted_color).child(text))
            }
            (None, Some(env)) => d.child(div().text_sm().text_color(muted_color).child(format!(
                "{} {}",
                t("requests.response.in", "in"),
                env.name
            ))),
            (None, None) => d,
        })
        .child(div().flex_1())
        .when(is_text, |d| {
            d.child(
                Button::new("resp-pretty")
                    .small()
                    .ghost()
                    .label(if pretty_on {
                        t("requests.response.raw", "Raw")
                    } else {
                        t("requests.response.pretty", "Pretty")
                    })
                    .on_click(move |_, window, cx| {
                        let _ = pretty.update(cx, |v, cx| v.set_pretty(!v.pretty, window, cx));
                    }),
            )
            .child(
                Button::new("resp-copy")
                    .small()
                    .ghost()
                    .icon(IconName::Copy)
                    .tooltip(t("requests.response.copy", "Copy body"))
                    .on_click(move |_, window, cx| {
                        let _ = copy.update(cx, |v, cx| v.copy_body(window, cx));
                    }),
            )
        })
        .when(!matches!(result.body, BodyView::Empty), |d| {
            d.child(
                Button::new("resp-save")
                    .small()
                    .ghost()
                    .icon(IconName::Download)
                    .tooltip(t("requests.response.save", "Save body…"))
                    .on_click(move |_, window, cx| {
                        let _ = save.update(cx, |v, cx| v.save_body(window, cx));
                    }),
            )
        })
        .child(history_button(view, cx));
    let redacted = (!result.redacted_names.is_empty()).then(|| {
        div().text_xs().text_color(crate::theme::status_text(theme.warning, cx)).child(tf(
            "requests.response.redacted",
            "The server sent back the value of {names}. It is shown as ••••••. Saved bodies contain it.",
            &[("names", &result.redacted_names.join(", "))],
        ))
    });
    let content: AnyElement = match view.response_tab {
        ResponseTab::Body => body_tab(view, result, cx),
        ResponseTab::Headers => div()
            .id("resp-headers")
            .size_full()
            .overflow_y_scrollbar()
            .child(pairs(
                result
                    .headers
                    .iter()
                    .map(|(n, v)| (n.as_str(), v.as_str(), false)),
                cx,
            ))
            .into_any_element(),
        ResponseTab::Request => div()
            .id("resp-request")
            .size_full()
            .overflow_y_scrollbar()
            .child(request_tab(
                &result.sent,
                &result.redirects,
                &result.dropped_auth_hosts,
                cx,
            ))
            .into_any_element(),
    };
    v_flex()
        .size_full()
        .gap_2()
        .child(header)
        .children(not_recorded(view, cx))
        .when_some(redacted, |d, r| d.child(r))
        .child(tabs)
        .child(div().flex_1().min_h_0().child(content))
        .into_any_element()
}

fn history_button(view: &RequestView, cx: &Context<RequestView>) -> Button {
    Button::new("resp-history")
        .small()
        .ghost()
        .icon(IconName::RotateCcwClock)
        .label(t("history.button", "History"))
        .track_focus(&view.history_button)
        .on_click(cx.listener(|v, _, window, cx| v.open_history(window, cx)))
}

fn not_recorded(view: &RequestView, cx: &App) -> Option<impl IntoElement + use<>> {
    let text = view.not_recorded.clone()?;
    Some(
        muted(text.clone(), cx)
            .id("history-not-recorded")
            .role(gpui_kit::Role::Status)
            .aria_label(text),
    )
}

/// The response panel of `view`: its history when open, else its current phase.
pub fn panel(view: &RequestView, cx: &mut Context<RequestView>) -> AnyElement {
    if let Some(history) = &view.history {
        return frame(history.clone().into_any_element(), cx);
    }
    let body: AnyElement = match &view.phase {
        Phase::Idle => EmptyState::new(t("requests.response.idleTitle", "No response yet"))
            .description(t(
                "requests.response.idleText",
                "Send the request to see its response here. Ctrl+Enter sends from anywhere in the tab.",
            ))
            .size_full()
            .into_any_element(),
        Phase::Sending { started, .. } => {
            let elapsed = format::duration(started.elapsed().as_millis() as u64);
            EmptyState::new(tf(
                "requests.response.sending",
                "Sending… {elapsed}",
                &[("elapsed", &elapsed)],
            ))
            .size_full()
            .into_any_element()
        }
        Phase::Connecting {
            host,
            host_id,
            environment,
        } => EmptyState::new(
            crate::connect::progress(host_id, environment.as_deref(), cx).unwrap_or_else(|| {
                tf(
                    "requests.response.connecting",
                    "Connecting to {host}…",
                    &[("host", host)],
                )
            }),
        )
        .announced()
        .size_full()
        .into_any_element(),
        Phase::Cancelled { sent } => {
            let mut state =
                EmptyState::new(t("requests.response.cancelled", "Request cancelled."));
            if !sent {
                state =
                    state.description(t("requests.response.nothingSent", "Nothing was sent."));
            }
            state.size_full().into_any_element()
        }
        Phase::Failed(e) => {
            let (title, extra) = failure(e);
            let mut state = EmptyState::new(title)
                .icon(IconName::TriangleAlert)
                .description(match extra {
                    Some(extra) => format!("{} {extra}", sentence(&error_text(e))),
                    None => sentence(&error_text(e)),
                });
            state = state.size_full();
            if let Some((scope, name, label)) = view.variables_to_open(e, cx) {
                state = state.child(
                    Button::new("resp-error-open-variables")
                        .small()
                        .label(label)
                        .on_click(move |_, _, cx| {
                            Workspace::global(cx).update(cx, |w, cx| {
                                w.open_variables(scope.clone(), name.clone(), cx)
                            })
                        }),
                );
            }
            state.into_any_element()
        }
        Phase::Done(result) => return frame(done(view, result, cx), cx),
    };
    let header = h_flex()
        .items_center()
        .child(div().flex_1().children(not_recorded(view, cx)))
        .child(history_button(view, cx));
    let body = v_flex()
        .size_full()
        .child(header)
        .child(div().flex_1().min_h_0().child(body));
    frame(body.into_any_element(), cx)
}

fn frame(body: AnyElement, cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        .px_4()
        .py_2()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(body)
        .into_any_element()
}
