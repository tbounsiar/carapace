//! The prompts of a connect: unknown host key, changed host key, password or passphrase.
//! Each opens a modal dialog and answers once through a channel. Closing a dialog any other
//! way than its explicit action (Escape, Enter, the close button, the backdrop, the window
//! going away) is the safe answer: reject, keep the stored key, no secret.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use carapace_core::ssh::Credential;
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::description_list::DescriptionList;
use gpui_kit::component::dialog::{DialogFooter, DialogId};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div,
};
use secrecy::SecretString;

use super::prompts::{HopContext, SecretKind, SecretPrompt};
use crate::i18n::{t, tf};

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
) -> Button {
    let answer = answer.clone();
    Button::new(id).label(label).on_click(move |_, window, cx| {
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

/// Unknown host key: `true` only when the user picks "Accept and connect".
pub fn ask_host_key(
    question: HostKeyQuestion,
    hop: Option<&HopContext>,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let accept = t("hostKeyDialog.unknown.acceptConnect", "Accept and connect");
    ask_host_key_to(question, hop, accept, window, cx)
}

/// [`ask_host_key`] for a connection test: "Accept and test".
pub fn ask_test_host_key(
    question: HostKeyQuestion,
    hop: Option<&HopContext>,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let accept = t("hostKeyDialog.unknown.acceptTest", "Accept and test");
    ask_host_key_to(question, hop, accept, window, cx)
}

fn ask_host_key_to(
    question: HostKeyQuestion,
    hop: Option<&HopContext>,
    accept_label: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let (answer, rx) = answer_channel();
    let hop = hop.cloned();
    let reject = cx.focus_handle();
    let first = Cell::new(true);
    let dialog = window.open_dialog(cx, move |dialog, window, cx| {
        // Reject takes the focus, ahead of the copy button above it.
        if first.replace(false) {
            reject.focus(window, cx);
        }
        let host = format!("{}:{}", question.hostname, question.port);
        let accept = answer.clone();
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
                DialogFooter::new()
                    .child(
                        dismiss(
                            "host-key-reject",
                            t("hostKeyDialog.unknown.reject", "Reject"),
                            &answer,
                        )
                        .track_focus(&reject),
                    )
                    .child(
                        Button::new("host-key-accept")
                            .primary()
                            .label(accept_label.clone())
                            .on_click(move |_, window, cx| {
                                settle(&accept, true);
                                window.close_dialog(cx);
                            }),
                    ),
            )
            // Enter confirms the dialog's default action, which here is the safe one.
            .on_ok(move |_, _, _| {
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

/// Changed host key: `true` only when the user picks "Replace stored key".
pub fn confirm_replace(
    changed: ChangedKey,
    hop: Option<&HopContext>,
    window: &mut Window,
    cx: &mut App,
) -> Pending<bool> {
    let (answer, rx) = answer_channel();
    let hop = hop.cloned();
    let close = cx.focus_handle();
    let first = Cell::new(true);
    let dialog = window.open_dialog(cx, move |dialog, window, cx| {
        // Close takes the focus, ahead of the copy button above it.
        if first.replace(false) {
            close.focus(window, cx);
        }
        let host = format!("{}:{}", changed.hostname, changed.port);
        let replace = answer.clone();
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
                DialogFooter::new()
                    .child(
                        dismiss("host-key-close", t("common.close", "Close"), &answer)
                            .track_focus(&close),
                    )
                    .child(
                        Button::new("host-key-replace")
                            .danger()
                            .label(t("hostKeyDialog.changed.replace", "Replace stored key"))
                            .on_click(move |_, window, cx| {
                                settle(&replace, true);
                                window.close_dialog(cx);
                            }),
                    ),
            )
            .on_ok(move |_, _, _| {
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
                DialogFooter::new()
                    .child(
                        dismiss(
                            "jump-disconnect-cancel",
                            t("common.cancel", "Cancel"),
                            &answer,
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
            // Enter is the safe answer.
            .on_ok(move |_, _, _| {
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
    window: &mut Window,
    cx: &mut App,
) -> SecretAsk {
    let (tx, answers) = mpsc::unbounded();
    let tx = RefCell::new(Some(tx));
    let sink: Sink = Rc::new(move |value: Option<Credential>| {
        let mut tx = tx.borrow_mut();
        match value {
            Some(credential) => {
                if let Some(tx) = tx.as_ref() {
                    let _ = tx.unbounded_send(Some(credential));
                }
            }
            None => {
                if let Some(tx) = tx.take() {
                    let _ = tx.unbounded_send(None);
                }
            }
        }
    });
    let state = Rc::new(SecretState::new(prompt.refused));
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
    }
}

/// Password or passphrase for a connection test: the dialog closes on submit, and the value
/// is used once and never remembered. `None` when the dialog is closed without submitting.
pub fn ask_test_secret(
    prompt: SecretPrompt,
    subject: String,
    hop: Option<&HopContext>,
    window: &mut Window,
    cx: &mut App,
) -> Pending<Option<Credential>> {
    let (answer, rx) = answer_channel();
    let sink: Sink = Rc::new(move |value| settle(&answer, value));
    let state = Rc::new(SecretState::new(prompt.refused));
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
}

impl SecretState {
    fn new(refused: bool) -> Self {
        Self {
            refused: Cell::new(refused),
            waiting: Cell::new(false),
            error: RefCell::default(),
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
}

impl SecretAsk {
    pub fn kind(&self) -> SecretKind {
        self.kind
    }

    /// The next submitted secret; `None` once the dialog is closed.
    pub async fn next(&mut self) -> Option<Credential> {
        self.answers.next().await.flatten()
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
    let remember = Rc::new(Cell::new(false));
    let first = Cell::new(true);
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
        let _ = &edits;
        if first.replace(false) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        let ok = submit.clone();
        let click = submit.clone();
        let cancel = sink.clone();
        let closed = sink.clone();
        let dismiss = sink.clone();
        let toggle = remember.clone();
        let busy = state.clone();
        let waiting = state.waiting.get();
        let field = prompt.field();
        let refusal = SecretPrompt {
            refused: state.refused.get(),
            ..prompt
        }
        .error();
        dialog
            .title(prompt.title())
            .child(
                v_flex()
                    .gap_3()
                    .children(hop.as_ref().map(|h| hop_line("secret-hop", h, cx)))
                    .child(mono(subject.clone(), cx))
                    .children(refusal.map(|message| Alert::error("credential-error", message)))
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
                            })
                            .into_any_element()
                    }),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("credential-cancel")
                            .label(t("common.cancel", "Cancel"))
                            .disabled(waiting)
                            .on_click(move |_, window, cx| {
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
                            .on_click(move |_, window, cx| {
                                if click(window, cx) {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
            .on_ok(move |_, window, cx| ok(window, cx))
            // A secret being tried cannot be called back from the server: closing now would
            // let it connect, and store it when asked to, after the user cancelled.
            .close_button(!waiting)
            .on_cancel(move |_, _, _| {
                if busy.waiting.get() {
                    return false;
                }
                cancel(None);
                true
            })
            .on_close(move |_, _, _| closed(None))
    })
}
