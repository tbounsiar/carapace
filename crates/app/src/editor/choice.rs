//! Three-way questions about an editor buffer or an externally edited file: unsaved changes on
//! close, and a server file that changed (or was deleted, or a link that moved) since it was
//! read. Closing the dialog any other way than a button answers Cancel.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::channel::oneshot;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::{App, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div};

use crate::i18n::{t, tf};
use crate::ui::{DialogButtons, OnEnter as _};

/// The `External*` kinds are a file open in an external editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceKind {
    Unsaved,
    Changed,
    Deleted,
    Retargeted,
    ExternalChanged,
    ExternalDeleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Choice {
    Save,
    Discard,
    Overwrite,
    Reload,
    SaveAnyway,
    UseServer,
    Stop,
    #[default]
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Plain,
    Danger,
    Primary,
}

pub struct ChoiceButton {
    pub choice: Choice,
    pub label: SharedString,
    pub look: Look,
    /// What the choice costs, under the dialog's text.
    pub hint: Option<SharedString>,
}

fn button(choice: Choice, label: SharedString, look: Look) -> ChoiceButton {
    ChoiceButton {
        choice,
        label,
        look,
        hint: None,
    }
}

fn reload() -> ChoiceButton {
    ChoiceButton {
        hint: Some(t("editor.choice.reloadHint", "Discards your changes")),
        ..button(
            Choice::Reload,
            t("editor.choice.reload", "Reload from server"),
            Look::Danger,
        )
    }
}

/// The buttons of `kind`, in order; the last one is the safe default.
pub fn buttons(kind: ChoiceKind) -> Vec<ChoiceButton> {
    let cancel = || button(Choice::Cancel, t("common.cancel", "Cancel"), Look::Primary);
    let keep_mine = || {
        button(
            Choice::Cancel,
            t("editor.choice.keepMine", "Keep my copy"),
            Look::Primary,
        )
    };
    match kind {
        ChoiceKind::Unsaved => vec![
            button(Choice::Cancel, t("common.cancel", "Cancel"), Look::Plain),
            button(
                Choice::Discard,
                t("editor.choice.dontSave", "Don't save"),
                Look::Danger,
            ),
            button(Choice::Save, t("common.save", "Save"), Look::Primary),
        ],
        ChoiceKind::Changed => vec![
            button(
                Choice::Overwrite,
                t("editor.choice.overwrite", "Overwrite"),
                Look::Danger,
            ),
            reload(),
            cancel(),
        ],
        // A save through a link that now points elsewhere is refused, forced or not.
        ChoiceKind::Retargeted => vec![
            reload(),
            button(
                Choice::Cancel,
                t("editor.choice.keepEditing", "Keep editing"),
                Look::Primary,
            ),
        ],
        ChoiceKind::Deleted => vec![
            button(
                Choice::SaveAnyway,
                t("editor.choice.saveAnyway", "Save anyway"),
                Look::Danger,
            ),
            cancel(),
        ],
        ChoiceKind::ExternalChanged => vec![
            ChoiceButton {
                hint: Some(t(
                    "editor.choice.overwriteServerHint",
                    "Replaces the server's version with your copy. The changes made on the server are lost.",
                )),
                ..button(
                    Choice::Overwrite,
                    t("editor.choice.overwriteServer", "Overwrite server"),
                    Look::Danger,
                )
            },
            ChoiceButton {
                hint: Some(t(
                    "editor.choice.useServerHint",
                    "Replaces your local copy. Unsaved edits in your editor may be lost.",
                )),
                ..button(
                    Choice::UseServer,
                    t("editor.choice.useServer", "Use server version"),
                    Look::Danger,
                )
            },
            keep_mine(),
        ],
        ChoiceKind::ExternalDeleted => vec![
            button(
                Choice::Overwrite,
                t("editor.choice.uploadAnyway", "Upload anyway"),
                Look::Danger,
            ),
            button(
                Choice::Stop,
                t("editor.choice.stopEditing", "Stop editing"),
                Look::Danger,
            ),
            keep_mine(),
        ],
    }
}

pub fn title(kind: ChoiceKind, name: &str) -> SharedString {
    match kind {
        ChoiceKind::Unsaved => tf(
            "editor.choice.unsavedTitle",
            "Save changes to {name}?",
            &[("name", name)],
        ),
        ChoiceKind::Retargeted => t(
            "editor.choice.retargetedTitle",
            "Link changed on the server",
        ),
        _ => t("editor.choice.changedTitle", "File changed on the server"),
    }
}

/// The dialog's text; the second part is a detail line.
pub fn text(kind: ChoiceKind, name: &str, host: &str) -> (SharedString, Option<SharedString>) {
    let args = [("name", name), ("host", host)];
    match kind {
        ChoiceKind::Unsaved => (
            t(
                "editor.choice.unsaved",
                "Your changes are lost if you don’t save them.",
            ),
            None,
        ),
        ChoiceKind::Changed => (
            tf(
                "editor.choice.changed",
                "{name} was modified on {host} after you opened it.",
                &args,
            ),
            None,
        ),
        ChoiceKind::Retargeted => (
            tf(
                "editor.choice.retargeted",
                "{name} now points to another file on {host}. Reload it to see what a save would change.",
                &args,
            ),
            None,
        ),
        ChoiceKind::ExternalChanged => (
            tf(
                "editor.choice.externalChanged",
                "{name} was modified on {host} after your last upload.",
                &args,
            ),
            Some(t(
                "editor.choice.externalChangedDetail",
                "Your local copy has changes that are not on the server.",
            )),
        ),
        ChoiceKind::Deleted | ChoiceKind::ExternalDeleted => (
            tf(
                "editor.choice.deleted",
                "{name} no longer exists on {host}.",
                &args,
            ),
            None,
        ),
    }
}

type Answer = Rc<RefCell<Option<oneshot::Sender<Choice>>>>;

fn settle(answer: &Answer, choice: Choice) {
    if let Some(tx) = answer.borrow_mut().take() {
        let _ = tx.send(choice);
    }
}

/// Asks the question of `kind`; the answer is `Cancel` when the dialog closes otherwise.
pub fn ask(
    kind: ChoiceKind,
    name: &str,
    host: &str,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<Choice> {
    let (tx, rx) = oneshot::channel();
    let answer: Answer = Rc::new(RefCell::new(Some(tx)));
    let title = title(kind, name);
    let (text, detail) = text(kind, name, host);
    // Cancel has the focus first: Enter and Space typed too early lose nothing.
    let cancel = cx.focus_handle();
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            cancel.focus(window, cx);
        }
        let buttons = buttons(kind);
        // A hint names its button: it sits above all of them.
        let hints: Vec<(SharedString, SharedString)> = buttons
            .iter()
            .filter_map(|b| Some((b.label.clone(), b.hint.clone()?)))
            .collect();
        let body = if kind == ChoiceKind::Unsaved {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text.clone())
                .into_any_element()
        } else {
            let mut alert = Alert::warning("editor-choice-text", text.clone());
            if let Some(detail) = &detail {
                alert = Alert::warning("editor-choice-text", detail.clone()).title(text.clone());
            }
            alert.into_any_element()
        };
        let footer =
            buttons
                .into_iter()
                .enumerate()
                .fold(DialogButtons::new(), |footer, (i, b)| {
                    let answer = answer.clone();
                    let mut button = Button::new(("editor-choice", i)).label(b.label);
                    button = match b.look {
                        Look::Plain => button,
                        Look::Danger => button.danger(),
                        Look::Primary => button.primary(),
                    };
                    let choice = b.choice;
                    if choice == Choice::Cancel {
                        button = button.track_focus(&cancel);
                    }
                    footer.child(button.on_click(move |_, window, cx| {
                        settle(&answer, choice);
                        window.close_dialog(cx);
                    }))
                });
        let closed = answer.clone();
        let cancelled = answer.clone();
        dialog
            .title(title.clone())
            .on_enter(|_, _| true)
            .w(gpui_kit::px(if kind == ChoiceKind::Unsaved {
                420.
            } else {
                520.
            }))
            .child(
                v_flex()
                    .gap_2()
                    .child(body)
                    .children(hints.into_iter().map(|(label, hint)| {
                        div().text_sm().child(tf(
                            "editor.choice.hintLine",
                            "{button}: {hint}",
                            &[("button", &label), ("hint", &hint)],
                        ))
                    })),
            )
            .footer(footer)
            .on_cancel(move |_, _, _| {
                settle(&cancelled, Choice::Cancel);
                true
            })
            .on_close(move |_, _, _| settle(&closed, Choice::Cancel))
    });
    rx
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt as _;

    use super::*;
    use crate::ui::dialog_buttons::testing::*;

    fn asked(
        kind: ChoiceKind,
        cx: &mut TestAppContext,
    ) -> (gpui_kit::AnyWindowHandle, oneshot::Receiver<Choice>) {
        let window = window(cx);
        let answer = act(window, cx, |w, cx| ask(kind, "a.txt", "web", w, cx));
        (window, answer)
    }

    #[gpui_kit::test]
    fn a_key_typed_as_the_question_opens_loses_nothing(cx: &mut TestAppContext) {
        for kind in [
            ChoiceKind::Unsaved,
            ChoiceKind::Changed,
            ChoiceKind::Deleted,
            ChoiceKind::Retargeted,
            ChoiceKind::ExternalChanged,
            ChoiceKind::ExternalDeleted,
        ] {
            for key in ["enter", "space"] {
                let (window, mut answer) = asked(kind, cx);
                act(window, cx, |w, cx| w.press(key, cx));
                assert_eq!(
                    answer.try_recv().unwrap(),
                    Some(Choice::Cancel),
                    "{kind:?} {key}"
                );
            }
        }
    }

    #[gpui_kit::test]
    fn enter_presses_the_focused_button(cx: &mut TestAppContext) {
        let (window, mut answer) = asked(ChoiceKind::Unsaved, cx);
        act(window, cx, |w, cx| {
            w.press("tab", cx);
            w.press("tab", cx);
        });
        assert!(focused(("editor-choice", 2usize), window, cx));
        act(window, cx, |w, cx| w.press("enter", cx));
        assert_eq!(answer.try_recv().unwrap(), Some(Choice::Save));
    }

    #[test]
    fn the_safe_answer_comes_last() {
        for kind in [
            ChoiceKind::Unsaved,
            ChoiceKind::Changed,
            ChoiceKind::Deleted,
            ChoiceKind::Retargeted,
            ChoiceKind::ExternalChanged,
            ChoiceKind::ExternalDeleted,
        ] {
            let last = buttons(kind).pop().unwrap();
            assert_eq!(last.look, Look::Primary, "{kind:?}");
            if kind != ChoiceKind::Unsaved {
                assert_eq!(last.choice, Choice::Cancel, "{kind:?}");
            }
        }
        let retargeted: Vec<Choice> = buttons(ChoiceKind::Retargeted)
            .into_iter()
            .map(|b| b.choice)
            .collect();
        assert!(!retargeted.contains(&Choice::Overwrite));
    }
}
