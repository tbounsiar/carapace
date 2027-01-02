//! The prompts of a connect: unknown host key, changed host key, password or passphrase, and
//! the questions of the server (keyboard-interactive).
//! Each opens a modal dialog and answers once through a channel. Closing a dialog any other
//! way than its explicit action (Escape, the close button, the backdrop, the window going away)
//! is the safe answer: reject, keep the stored key, no secret. So is Enter, unless the focus is
//! on the button of that action.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use carapace_core::ssh::{Credential, InteractiveAnswers, InteractivePrompt, InteractiveReason};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::future::{FutureExt as _, Shared};
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::description_list::DescriptionList;
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, AsyncApp, ClickEvent, Div, Entity,
    Focusable as _, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window, div,
};
use secrecy::SecretString;

use super::prompts::{HopContext, SecretKind, SecretPrompt, interactive_refusal};
use super::questions::prompt_shown;
use crate::i18n::{t, tf};
use crate::ui::{DialogButtons, OnEnter as _, choice};

/// An open prompt: the answer once given. Its dialog closes when `close` is dropped.
pub struct Pending<T> {
    pub close: CloseOnDrop,
    pub answer: oneshot::Receiver<T>,
}

/// Closes a dialog when dropped, so a connect nobody awaits any more leaves no prompt behind.
pub struct CloseOnDrop {
    dialog: DialogId,
    window: AnyWindowHandle,
    cx: AsyncApp,
}

impl CloseOnDrop {
    fn new(dialog: DialogId, window: &Window, cx: &App) -> Self {
        Self {
            dialog,
            window: window.window_handle(),
            cx: cx.to_async(),
        }
    }
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        // The drop may run inside an update of the window: the close waits for the next turn.
        // Closing a dialog that is already closed does nothing.
        let (window, dialog) = (self.window, self.dialog);
        self.cx
            .spawn(async move |cx| {
                let _ = cx.update_window(window, |_, window, cx| {
                    window.close_dialog_by_id(dialog, cx)
                });
            })
            .detach();
    }
}

type Answer<T> = Rc<RefCell<Option<oneshot::Sender<T>>>>;

fn answer_channel<T>() -> (Answer<T>, oneshot::Receiver<T>) {
    let (tx, rx) = oneshot::channel();
    (Rc::new(RefCell::new(Some(tx))), rx)
}

/// Only the first answer counts.
fn settle<T>(answer: &Answer<T>, value: T) {
    if let Some(tx) = answer.borrow_mut().take() {
        let _ = tx.send(value);
    }
}

/// A button that closes the dialog with the safe answer.
fn dismiss<T: Default + 'static>(
    id: &'static str,
    label: SharedString,
    answer: &Answer<T>,
    settling: &Settling,
) -> Button {
    let (answer, settling) = (answer.clone(), settling.clone());
    Button::new(id)
        .label(label)
        .on_click(move |event, window, cx| {
            if settling.ignores_click(event, cx) {
                return;
            }
            settle(&answer, T::default());
            window.close_dialog(cx);
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyQuestion {
    pub hostname: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedKey {
    pub hostname: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    pub known: Vec<String>,
}

fn mono(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .font_family(cx.theme().mono_font_family.clone())
        .child(text.into())
        .into_any_element()
}

/// A fingerprint on one unbroken line with a button that copies it. The small text fits a whole
/// SHA-256 fingerprint in the dialog; anything longer scrolls sideways.
fn fingerprint(id: &'static str, value: &str, cx: &App) -> AnyElement {
    let value = SharedString::from(value.to_owned());
    let label = t("hostKeyDialog.copyFingerprint", "Copy fingerprint");
    h_flex()
        .w_full()
        .gap_1()
        .child(
            div().id(id).flex_1().min_w_0().overflow_x_scroll().child(
                div()
                    .whitespace_nowrap()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(value.clone()),
            ),
        )
        .child(
            Clipboard::new(SharedString::from(format!("{id}-copy")))
                .value(value)
                .tooltip(label.clone())
                .accessibility_label(label),
        )
        .into_any_element()
}

/// The hop a prompt is for, above the rest of the dialog.
fn hop_line(id: &'static str, hop: &HopContext, cx: &App) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::Label)
        .aria_value(hop.line())
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(hop.line())
}

fn saved_host(list: DescriptionList, hop: Option<&HopContext>) -> DescriptionList {
    match hop {
        Some(hop) => list.item(
            t("jumpHost.savedHost", "Saved host"),
            SharedString::from(hop.place.name.clone()).into_any_element(),
            1,
        ),
        None => list,
    }
}

/// Kit's warning alert draws its text in the warning colour, which is too light to read on
/// the light theme: the text takes the foreground colour and the icon keeps the warning one.
fn warning(id: &'static str, message: SharedString, cx: &App) -> Alert {
    Alert::warning(id, message)
        .text_color(cx.theme().foreground)
        .icon(Icon::new(IconName::TriangleAlert).text_color(cx.theme().warning))
}

/// Unknown host key: `true` only when the user picks "Accept and connect". `unexpected`, here and
/// for the other prompts: the user may be about to type somewhere else, see [`Settling`].
pub fn ask_host_key(
    question: HostKeyQuestion,
    hop: Option<&HopContext>,
    unexpected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let accept = t("hostKeyDialog.unknown.acceptConnect", "Accept and connect");
    ask_host_key_to(question, hop, accept, unexpected, window, cx)
}

/// [`ask_host_key`] for a connection test: "Accept and test".
pub fn ask_test_host_key(
    question: HostKeyQuestion,
    hop: Option<&HopContext>,
    unexpected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let accept = t("hostKeyDialog.unknown.acceptTest", "Accept and test");
    ask_host_key_to(question, hop, accept, unexpected, window, cx)
}

fn ask_host_key_to(
    question: HostKeyQuestion,
    hop: Option<&HopContext>,
    accept_label: SharedString,
    unexpected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let (answer, rx) = answer_channel();
    let hop = hop.cloned();
    let reject = cx.focus_handle();
    let settling = Settling::new(unexpected, cx);
    let mark = prompt_shown(cx);
    let first = Cell::new(true);
    let dialog = window.open_dialog(cx, move |dialog, window, cx| {
        let _ = &mark;
        // Reject takes the focus, ahead of the copy button above it.
        if first.replace(false) {
            reject.focus(window, cx);
        }
        let (enter, escape) = (settling.clone(), settling.clone());
        let host = format!("{}:{}", question.hostname, question.port);
        let (accept, early) = (answer.clone(), settling.clone());
        let ok = answer.clone();
        let cancel = answer.clone();
        let closed = answer.clone();
        dialog
            .title(t("hostKeyDialog.unknown.title", "Unknown host key"))
            .child(
                v_flex()
                    .gap_3()
                    .children(hop.as_ref().map(|h| hop_line("host-key-hop", h, cx)))
                    .child(warning(
                        "host-key-warning",
                        tf(
                            "hostKeyDialog.unknown.warning",
                            "The authenticity of {host} cannot be established. Compare the fingerprint with one obtained from the server administrator before connecting.",
                            &[("host", &host)],
                        ),
                        cx,
                    ))
                    .child(
                        saved_host(DescriptionList::vertical().columns(1), hop.as_ref())
                            .item(t("hostKeyDialog.host", "Host"), mono(host.clone(), cx), 1)
                            .item(
                                t("hostKeyDialog.algorithm", "Algorithm"),
                                mono(question.algorithm.clone(), cx),
                                1,
                            )
                            .item(
                                t("hostKeyDialog.fingerprint", "Fingerprint"),
                                fingerprint("host-key-fingerprint", &question.fingerprint, cx),
                                1,
                            ),
                    ),
            )
            .footer(
                DialogButtons::new()
                    .child(
                        dismiss(
                            "host-key-reject",
                            t("hostKeyDialog.unknown.reject", "Reject"),
                            &answer,
                            &settling,
                        )
                        .track_focus(&reject),
                    )
                    .child(
                        Button::new("host-key-accept")
                            .primary()
                            .label(accept_label.clone())
                            .on_click(move |event, window, cx| {
                                if early.ignores_click(event, cx) {
                                    return;
                                }
                                settle(&accept, true);
                                window.close_dialog(cx);
                            }),
                    ),
            )
            // The default action is the safe one.
            .on_enter(move |_, cx| {
                if enter.ignores_key(cx) {
                    return false;
                }
                settle(&ok, false);
                true
            })
            .on_cancel(move |_, _, cx| {
                if escape.ignores_key(cx) {
                    return false;
                }
                settle(&cancel, false);
                true
            })
            .on_close(move |_, _, _| settle(&closed, false))
    });
    Pending {
        close: CloseOnDrop::new(dialog, window, cx),
        answer: rx,
    }
}

/// Changed host key: `true` only when the user picks "Replace stored key".
pub fn confirm_replace(
    changed: ChangedKey,
    hop: Option<&HopContext>,
    unexpected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let (answer, rx) = answer_channel();
    let hop = hop.cloned();
    let close = cx.focus_handle();
    let settling = Settling::new(unexpected, cx);
    let first = Cell::new(true);
    let mark = prompt_shown(cx);
    let dialog = window.open_dialog(cx, move |dialog, window, cx| {
        let _ = &mark;
        // Close takes the focus, ahead of the copy button above it.
        if first.replace(false) {
            close.focus(window, cx);
        }
        let (enter, escape) = (settling.clone(), settling.clone());
        let host = format!("{}:{}", changed.hostname, changed.port);
        let (replace, early) = (answer.clone(), settling.clone());
        let ok = answer.clone();
        let cancel = answer.clone();
        let closed = answer.clone();
        let known = v_flex()
            .id("host-key-known")
            .w_full()
            .overflow_x_scroll()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            .whitespace_nowrap()
            .children(changed.known.iter().map(|f| SharedString::from(f.clone())))
            .into_any_element();
        dialog
            .title(t("hostKeyDialog.changed.title", "Host key has changed"))
            .child(
                v_flex()
                    .gap_3()
                    .children(hop.as_ref().map(|h| hop_line("host-key-hop", h, cx)))
                    .child(Alert::error(
                        "host-key-changed-warning",
                        tf(
                            "hostKeyDialog.changed.warning",
                            "The key presented by {host} does not match the stored one. Someone may be intercepting the connection (man-in-the-middle), or the server was reinstalled. The connection was not made.",
                            &[("host", &host)],
                        ),
                    ))
                    .child(
                        saved_host(DescriptionList::vertical().columns(1), hop.as_ref())
                            .item(t("hostKeyDialog.host", "Host"), mono(host.clone(), cx), 1)
                            .item(
                                t("hostKeyDialog.algorithm", "Algorithm"),
                                mono(changed.algorithm.clone(), cx),
                                1,
                            )
                            .item(t("hostKeyDialog.changed.known", "Known"), known, 1)
                            .item(
                                t("hostKeyDialog.changed.presented", "Presented"),
                                fingerprint("host-key-presented", &changed.fingerprint, cx),
                                1,
                            ),
                    ),
            )
            .footer(
                DialogButtons::new()
                    .child(
                        dismiss("host-key-close", t("common.close", "Close"), &answer, &settling)
                            .track_focus(&close),
                    )
                    .child(
                        Button::new("host-key-replace")
                            .danger()
                            .label(t("hostKeyDialog.changed.replace", "Replace stored key"))
                            .on_click(move |event, window, cx| {
                                if early.ignores_click(event, cx) {
                                    return;
                                }
                                settle(&replace, true);
                                window.close_dialog(cx);
                            }),
                    ),
            )
            .on_enter(move |_, cx| {
                if enter.ignores_key(cx) {
                    return false;
                }
                settle(&ok, false);
                true
            })
            .on_cancel(move |_, _, cx| {
                if escape.ignores_key(cx) {
                    return false;
                }
                settle(&cancel, false);
                true
            })
            .on_close(move |_, _, _| settle(&closed, false))
    });
    Pending {
        close: CloseOnDrop::new(dialog, window, cx),
        answer: rx,
    }
}

/// Disconnecting a jump host other hosts are connected through: `true` only when the user picks
/// "Disconnect all".
pub fn confirm_disconnect(
    jump: String,
    behind: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let (answer, rx) = answer_channel();
    let keep = cx.focus_handle();
    let first = Cell::new(true);
    let count = behind.len().to_string();
    let names = super::name_list(&behind);
    let dialog = window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            keep.focus(window, cx);
        }
        let confirm = answer.clone();
        let ok = answer.clone();
        let cancel = answer.clone();
        let closed = answer.clone();
        dialog
            .title(tf(
                "jumpHost.disconnect.title",
                "Disconnect {jump}?",
                &[("jump", &jump)],
            ))
            .child(div().child(tf(
                "jumpHost.disconnect.content",
                "{count, plural, one {# host is connected through it and will be disconnected: {names}.} other {# hosts are connected through it and will be disconnected: {names}.}}",
                &[("count", &count), ("names", &names)],
            )))
            .footer(
                DialogButtons::new()
                    .child(
                        dismiss(
                            "jump-disconnect-cancel",
                            t("common.cancel", "Cancel"),
                            &answer,
                            &Settling::done(),
                        )
                        .track_focus(&keep),
                    )
                    .child(
                        Button::new("jump-disconnect-confirm")
                            .danger()
                            .label(t("jumpHost.disconnect.yes", "Disconnect all"))
                            .on_click(move |_, window, cx| {
                                settle(&confirm, true);
                                window.close_dialog(cx);
                            }),
                    ),
            )
            // The default action is the safe answer.
            .on_enter(move |_, _| {
                settle(&ok, false);
                true
            })
            .on_cancel(move |_, _, _| {
                settle(&cancel, false);
                true
            })
            .on_close(move |_, _, _| settle(&closed, false))
    });
    Pending {
        close: CloseOnDrop::new(dialog, window, cx),
        answer: rx,
    }
}

/// Password or passphrase for `subject` (`user@host:port` or a key path), during a connect.
/// The dialog stays open after a submit, showing it is busy, until the connect settles: see
/// [`SecretAsk`]. The typed value leaves the field when submitted.
pub fn ask_secret(
    prompt: SecretPrompt,
    subject: String,
    hop: Option<&HopContext>,
    unexpected: bool,
    window: &mut Window,
    cx: &mut App,
) -> SecretAsk {
    let (tx, answers) = mpsc::unbounded();
    let tx = RefCell::new(Some(tx));
    let (give_up, given_up) = answer_channel();
    let sink: Sink = Rc::new(move |value: Option<Credential>| {
        let mut tx = tx.borrow_mut();
        match value {
            Some(credential) => {
                if let Some(tx) = tx.as_ref() {
                    let _ = tx.unbounded_send(Some(credential));
                }
            }
            None => {
                settle(&give_up, ());
                if let Some(tx) = tx.take() {
                    let _ = tx.unbounded_send(None);
                }
            }
        }
    });
    let state = Rc::new(SecretState::new(
        prompt.refused,
        Settling::new(unexpected, cx),
    ));
    let input = cx.new(|cx| InputState::new(window, cx).masked(true));
    let dialog = secret_dialog(
        prompt,
        (subject, hop.cloned()),
        false,
        sink,
        (state.clone(), input.clone()),
        window,
        cx,
    );
    SecretAsk {
        dialog: CloseOnDrop::new(dialog, window, cx),
        kind: prompt.kind,
        answers,
        state,
        input,
        given_up: given_up.shared(),
    }
}

/// Password or passphrase for a connection test: the dialog closes on submit, and the value
/// is used once and never remembered. `None` when the dialog is closed without submitting.
pub fn ask_test_secret(
    prompt: SecretPrompt,
    subject: String,
    hop: Option<&HopContext>,
    unexpected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Pending<Option<Credential>> {
    let (answer, rx) = answer_channel();
    let sink: Sink = Rc::new(move |value| settle(&answer, value));
    let state = Rc::new(SecretState::new(
        prompt.refused,
        Settling::new(unexpected, cx),
    ));
    let input = cx.new(|cx| InputState::new(window, cx).masked(true));
    let dialog = secret_dialog(
        prompt,
        (subject, hop.cloned()),
        true,
        sink,
        (state, input),
        window,
        cx,
    );
    Pending {
        close: CloseOnDrop::new(dialog, window, cx),
        answer: rx,
    }
}

/// One round of questions of a server. `subject` is the host asked for (`user@host:port`); the
/// name, the instructions and the prompts are the server's own text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveQuestion {
    pub subject: String,
    pub reason: Option<InteractiveReason>,
    /// What the server said before, without a question.
    pub said: Vec<String>,
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<InteractivePrompt>,
}

/// The questions of the server, in a connect or a test: one answer per prompt, or `None` when
/// the dialog is closed. An answer can be empty, the server decides. The dialog closes on
/// submit; what comes next, such as a refusal, opens another one.
pub fn ask_interactive(
    question: InteractiveQuestion,
    hop: Option<&HopContext>,
    unexpected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Pending<InteractiveAnswers> {
    let (answer, rx) = answer_channel();
    let hop = hop.cloned();
    let inputs: Rc<Vec<Entity<InputState>>> = Rc::new(
        question
            .prompts
            .iter()
            .map(|p| cx.new(|cx| InputState::new(window, cx).masked(!p.echo)))
            .collect(),
    );
    let submit = {
        let (inputs, answer) = (inputs.clone(), answer.clone());
        Rc::new(move |window: &mut Window, cx: &mut App| {
            let answers = inputs
                .iter()
                .map(|input| {
                    let answer = SecretString::from(input.read(cx).value().to_string());
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    answer
                })
                .collect();
            settle(&answer, Some(answers));
        })
    };
    let first = Cell::new(true);
    let mark = prompt_shown(cx);
    let settling = Settling::new(unexpected, cx);
    let early: Vec<Subscription> = inputs
        .iter()
        .map(|input| settling.keeps_empty(input, window, cx))
        .collect();
    let dialog = window.open_dialog(cx, move |dialog, window, cx| {
        let _ = (&mark, &early);
        if first.replace(false)
            && let Some(input) = inputs.first()
        {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        let click = submit.clone();
        let ok = submit.clone();
        let fields = inputs.clone();
        let cancel = answer.clone();
        let closed = answer.clone();
        let (enter, escape, early) = (settling.clone(), settling.clone(), settling.clone());
        let muted = cx.theme().muted_foreground;
        let more = question.reason == Some(InteractiveReason::MoreNeeded);
        dialog
            .title(t("credentialDialog.interactive.title", "Server questions"))
            .child(
                v_flex()
                    .gap_3()
                    .children(hop.as_ref().map(|h| hop_line("interactive-hop", h, cx)))
                    .child(
                        div()
                            .id("interactive-subject")
                            .aria_label(question.subject.clone())
                            .test_support()
                            .child(mono(question.subject.clone(), cx)),
                    )
                    .children(
                        question
                            .reason
                            .and_then(interactive_refusal)
                            .map(|message| {
                                div()
                                    .id("interactive-refusal")
                                    .test_support()
                                    .child(Alert::error("interactive-refusal-alert", message))
                            }),
                    )
                    .children(question.said.iter().map(|text| server_text(text)))
                    .child(div().text_sm().text_color(muted).child(if more {
                        t(
                            "credentialDialog.interactive.more",
                            "The first step was accepted. The server now asks:",
                        )
                    } else {
                        t("credentialDialog.interactive.asks", "The server asks:")
                    }))
                    .children((!question.name.is_empty()).then(|| {
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(question.name.clone()))
                    }))
                    .children(
                        (!question.instructions.is_empty())
                            .then(|| server_text(&question.instructions)),
                    )
                    .children(question.prompts.iter().zip(inputs.iter()).enumerate().map(
                        |(i, (prompt, input))| {
                            let label = if prompt.text.is_empty() {
                                t("credentialDialog.interactive.answer", "Answer")
                            } else {
                                prompt.text.clone().into()
                            };
                            let field = Input::new(input)
                                .id(SharedString::from(format!("interactive-answer-{i}")))
                                .aria_label(label.clone());
                            v_flex().gap_1().child(div().text_sm().child(label)).child(
                                if prompt.echo {
                                    field
                                } else {
                                    field.mask_toggle()
                                },
                            )
                        },
                    ))
                    .child(div().text_sm().text_color(muted).child(t(
                        "credentialDialog.interactive.note",
                        "Your answers go to this server only. They are not saved.",
                    ))),
            )
            .footer(
                DialogButtons::new()
                    .child(dismiss(
                        "interactive-cancel",
                        t("common.cancel", "Cancel"),
                        &answer,
                        &settling,
                    ))
                    .child(
                        Button::new("interactive-submit")
                            .primary()
                            .label(t("credentialDialog.interactive.continue", "Continue"))
                            .on_click(move |event, window, cx| {
                                if early.ignores_click(event, cx) {
                                    return;
                                }
                                click(window, cx);
                                window.close_dialog(cx);
                            }),
                    ),
            )
            // Enter goes to the next field, and submits from the last one.
            .on_enter(move |window, cx| {
                if enter.ignores_key(cx) {
                    return false;
                }
                let at = fields
                    .iter()
                    .position(|f| f.read(cx).focus_handle(cx).is_focused(window));
                if let Some(next) = at.and_then(|i| fields.get(i + 1)) {
                    next.update(cx, |input, cx| input.focus(window, cx));
                    return false;
                }
                if at.is_none() {
                    return false;
                }
                ok(window, cx);
                true
            })
            .on_cancel(move |_, _, cx| {
                if escape.ignores_key(cx) {
                    return false;
                }
                settle(&cancel, None);
                true
            })
            .on_close(move |_, _, _| settle(&closed, None))
    });
    Pending {
        close: CloseOnDrop::new(dialog, window, cx),
        answer: rx,
    }
}

/// Text of the server, as it came.
fn server_text(text: &str) -> Div {
    div().text_sm().child(SharedString::from(text.to_owned()))
}

/// The first moments of a dialog nobody asked for: keys meant for what had the focus before are
/// ignored, until they pause.
#[derive(Clone)]
struct Settling(Rc<SettlingState>);

#[derive(Default)]
struct SettlingState {
    /// When the last of these keys came.
    last: Cell<Option<Instant>>,
    _keys: Cell<Option<Subscription>>,
}

impl Settling {
    const TIME: Duration = Duration::from_millis(500);

    fn done() -> Self {
        Self(Rc::default())
    }

    /// Clears what gets in `input` meanwhile without a key: a paste, or the text of an IME.
    fn keeps_empty(
        &self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Subscription {
        let settling = self.clone();
        window.subscribe(input, cx, move |input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change)
                && !input.read(cx).value().is_empty()
                && settling.ignores_key(cx)
            {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
        })
    }

    fn new(unexpected: bool, cx: &mut App) -> Self {
        let settling = Self::done();
        if unexpected {
            let now = cx.background_executor().now();
            settling.0.last.set(Some(now));
            // Nothing of the dialog gets them, a Tab would move the focus off the safe button.
            let state = Rc::downgrade(&settling.0);
            let keys = cx.intercept_keystrokes(move |event, _, cx| {
                let early = (state.upgrade()).is_some_and(|state| Self(state).ignores_key(cx));
                if early && !event.keystroke.is_modifier_key() {
                    cx.stop_propagation();
                }
            });
            settling.0._keys.set(Some(keys));
        }
        settling
    }

    /// Whether a key pressed now is still one of them.
    fn ignores_key(&self, cx: &App) -> bool {
        let now = cx.background_executor().now();
        let early = (self.0.last.get()).is_some_and(|last| now.duration_since(last) < Self::TIME);
        self.0.last.set(early.then_some(now));
        early
    }

    /// Whether a button was pressed by one of them, and not with the mouse.
    fn ignores_click(&self, event: &ClickEvent, cx: &App) -> bool {
        event.is_keyboard() && self.ignores_key(cx)
    }
}

/// Says that the server takes its time, with what it said meanwhile. The answer comes only when
/// the user gives up; `mark` lives as long as the dialog.
pub(super) fn show_wait(
    subject: String,
    said: Vec<String>,
    hop: Option<HopContext>,
    mark: Rc<()>,
    window: &mut Window,
    cx: &mut App,
) -> Pending<()> {
    let (answer, rx) = answer_channel();
    let settling = Settling::new(true, cx);
    let dialog = window.open_dialog(cx, move |dialog, _, cx| {
        let _ = &mark;
        let (escape, closed) = (answer.clone(), answer.clone());
        let on_escape = settling.clone();
        dialog
            .title(t(
                "credentialDialog.interactive.waiting",
                "Waiting for the server",
            ))
            .child(
                v_flex()
                    .gap_3()
                    .children(hop.as_ref().map(|h| hop_line("wait-hop", h, cx)))
                    .child(mono(subject.clone(), cx))
                    .children(said.iter().map(|text| server_text(text)))
                    .child(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(Spinner::new())
                            .child(t(
                                "credentialDialog.interactive.waitingNote",
                                "The server has not replied yet. It may be waiting for you, for example to approve the sign-in on your phone.",
                            )),
                    ),
            )
            .footer(
                DialogButtons::new().child(dismiss(
                    "wait-cancel",
                    t("common.cancel", "Cancel"),
                    &answer,
                    &settling,
                )),
            )
            .on_enter(|_, _| false)
            .on_cancel(move |_, _, cx| {
                if on_escape.ignores_key(cx) {
                    return false;
                }
                settle(&escape, ());
                true
            })
            .on_close(move |_, _, _| settle(&closed, ()))
    });
    Pending {
        close: CloseOnDrop::new(dialog, window, cx),
        answer: rx,
    }
}

/// Where a credential dialog sends what the user did: `Some` on submit, `None` when closed.
type Sink = Rc<dyn Fn(Option<Credential>)>;

/// What a credential dialog shows besides the field.
struct SecretState {
    /// The server refused the last secret; cleared once the user edits the field.
    refused: Cell<bool>,
    /// A submitted secret is being tried.
    waiting: Cell<bool>,
    /// The field's validation error.
    error: RefCell<Option<SharedString>>,
    settling: Settling,
}

impl SecretState {
    fn new(refused: bool, settling: Settling) -> Self {
        Self {
            refused: Cell::new(refused),
            waiting: Cell::new(false),
            error: RefCell::default(),
            settling,
        }
    }
}

/// The open credential prompt of a connect. Each submit comes out of [`SecretAsk::next`];
/// the dialog then waits until the connect calls [`SecretAsk::refused`] (the server said no:
/// the dialog shows it and takes the next try) or closes it. Dropped, it closes the dialog,
/// so a connect nobody awaits any more leaves no prompt stuck busy.
pub struct SecretAsk {
    dialog: CloseOnDrop,
    kind: SecretKind,
    answers: mpsc::UnboundedReceiver<Option<Credential>>,
    state: Rc<SecretState>,
    input: Entity<InputState>,
    given_up: Shared<oneshot::Receiver<()>>,
}

impl SecretAsk {
    pub fn kind(&self) -> SecretKind {
        self.kind
    }

    /// The next submitted secret; `None` once the dialog is closed.
    pub async fn next(&mut self) -> Option<Credential> {
        self.answers.next().await.flatten()
    }

    /// Resolves to `Ok` once the user closed the dialog, also while a secret is being tried: the
    /// connect has to stop.
    pub fn given_up(&self) -> Shared<oneshot::Receiver<()>> {
        self.given_up.clone()
    }

    /// The server refused the secret just tried.
    pub fn refused(&self, window: &mut Window, cx: &mut App) {
        self.state.refused.set(true);
        self.state.waiting.set(false);
        self.input.update(cx, |input, cx| input.focus(window, cx));
        window.refresh();
    }

    pub fn close(&self, window: &mut Window, cx: &mut App) {
        window.close_dialog_by_id(self.dialog.dialog, cx);
    }
}

#[cfg(test)]
impl SecretAsk {
    pub fn shows_refusal(&self) -> bool {
        self.state.refused.get()
    }

    pub fn shows_field_error(&self) -> bool {
        self.state.error.borrow().is_some()
    }
}

fn secret_dialog(
    prompt: SecretPrompt,
    (subject, hop): (String, Option<HopContext>),
    close_on_submit: bool,
    sink: Sink,
    (state, input): (Rc<SecretState>, Entity<InputState>),
    window: &mut Window,
    cx: &mut App,
) -> DialogId {
    let for_test = close_on_submit;
    // Editing the field makes the last refusal and validation error stale.
    let edits = {
        let state = state.clone();
        cx.subscribe(&input, move |_, event: &InputEvent, _| {
            if let InputEvent::Change = event {
                state.refused.set(false);
                state.error.borrow_mut().take();
            }
        })
    };
    let early = state.settling.keeps_empty(&input, window, cx);
    let remember = Rc::new(Cell::new(false));
    let first = Cell::new(true);
    let mark = prompt_shown(cx);
    // `true` when the dialog should close.
    let submit = {
        let input = input.clone();
        let remember = remember.clone();
        let state = state.clone();
        let sink = sink.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| -> bool {
            if state.waiting.get() {
                return false;
            }
            let value = input.read(cx).value();
            if let Some(message) = prompt.validate(&value) {
                *state.error.borrow_mut() = Some(message);
                window.refresh();
                return false;
            }
            let secret = SecretString::from(value.to_string());
            drop(value);
            input.update(cx, |input, cx| input.set_value("", window, cx));
            if !close_on_submit {
                state.waiting.set(true);
                window.refresh();
            }
            sink(Some(Credential {
                secret,
                remember: !for_test && remember.get(),
            }));
            close_on_submit
        })
    };
    window.open_dialog(cx, move |dialog, window, cx| {
        let _ = (&edits, &early, &mark);
        if first.replace(false) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        let ok = submit.clone();
        let click = submit.clone();
        let cancel = sink.clone();
        let closed = sink.clone();
        let dismiss = sink.clone();
        let [enter, escape, early_cancel, early_submit] =
            std::array::from_fn(|_| state.settling.clone());
        let toggle = remember.clone();
        let field = prompt.field();
        let shown = SecretPrompt {
            refused: state.refused.get(),
            ..prompt
        };
        dialog
            .title(prompt.title())
            .child(
                v_flex()
                    .gap_3()
                    .children(hop.as_ref().map(|h| hop_line("secret-hop", h, cx)))
                    .child(mono(subject.clone(), cx))
                    .children(shown.note().map(|note| {
                        div()
                            .id("credential-in-doubt")
                            .test_support()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(note)
                    }))
                    .children(
                        (shown.error()).map(|message| Alert::error("credential-error", message)),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_sm().child(field.clone()))
                            .child(
                                Input::new(&input)
                                    .id("credential-secret")
                                    .aria_label(field)
                                    .mask_toggle()
                                    .disabled(state.waiting.get()),
                            )
                            .children(state.error.borrow().clone().map(|message| {
                                div()
                                    .id("credential-field-error")
                                    .text_sm()
                                    .text_color(cx.theme().danger)
                                    .child(message)
                            })),
                    )
                    .child(if for_test {
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t(
                                "credentialDialog.testNote",
                                "Used for this test only. It is not saved.",
                            ))
                            .into_any_element()
                    } else {
                        choice(
                            Checkbox::new("credential-remember")
                                .self_start()
                                .label(t(
                                    "credentialDialog.remember",
                                    "Remember in the system keychain",
                                ))
                                .checked(remember.get())
                                .on_click(move |checked, window, _| {
                                    toggle.set(*checked);
                                    window.refresh();
                                }),
                        )
                        .into_any_element()
                    }),
            )
            .footer(
                DialogButtons::new()
                    .child(
                        Button::new("credential-cancel")
                            .label(t("common.cancel", "Cancel"))
                            .on_click(move |event, window, cx| {
                                if early_cancel.ignores_click(event, cx) {
                                    return;
                                }
                                dismiss(None);
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("credential-submit")
                            .primary()
                            .loading(state.waiting.get())
                            .label(if for_test {
                                t("credentialDialog.test", "Test")
                            } else {
                                t("credentialDialog.connect", "Connect")
                            })
                            .on_click(move |event, window, cx| {
                                if early_submit.ignores_click(event, cx) {
                                    return;
                                }
                                if click(window, cx) {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
            .on_enter(move |window, cx| {
                if enter.ignores_key(cx) {
                    return false;
                }
                ok(window, cx)
            })
            .on_cancel(move |_, _, cx| {
                if escape.ignores_key(cx) {
                    return false;
                }
                cancel(None);
                true
            })
            .on_close(move |_, _, _| closed(None))
    })
}
