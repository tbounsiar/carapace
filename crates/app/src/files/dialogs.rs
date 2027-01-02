//! The name dialog (new folder, rename) and the delete confirmation.

use std::cell::Cell;
use std::rc::Rc;

use carapace_core::error::CommandError;
use carapace_core::files::{EntryKind, FileEntry};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Task, Window, div, prelude::FluentBuilder as _, px,
};

use super::path::{Side, validate_name};
use super::source::Op;
use crate::i18n::{error_text, t, tf};
use crate::ui::{Answers as _, DialogButtons, OnEnter as _};

type Save = Rc<dyn Fn(String, &mut Window, &mut App) -> Op<()>>;

pub struct NameForm {
    input: Entity<InputState>,
    side: Side,
    initial: String,
    error: Option<SharedString>,
    saving: bool,
    save: Save,
    dialog: Option<DialogId>,
    task: Task<()>,
}

impl NameForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let name = self.input.read(cx).value().to_string();
        if let Err(message) = validate_name(&name, self.side) {
            self.error = Some(message);
            cx.notify();
            return;
        }
        if name == self.initial {
            self.close(window, cx);
            return;
        }
        self.saving = true;
        self.error = None;
        let save = (self.save)(name, window, cx);
        self.task = cx.spawn_in(window, async move |this, cx| {
            let result = save.await;
            let _ = this.update_in(cx, |form, window, cx| {
                form.saving = false;
                match result {
                    Ok(()) => form.close(window, cx),
                    Err(e) => form.error = Some(name_error(&e)),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }
}

fn name_error(e: &CommandError) -> SharedString {
    if e.code == "already_exists" {
        t(
            "files.dialogs.nameConflict",
            "A file or folder with this name already exists",
        )
    } else {
        error_text(e)
    }
}

impl Render for NameForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(Input::new(&self.input).disabled(self.saving))
            .when_some(self.error.clone(), |d, error| {
                d.child(div().text_sm().text_color(danger).child(error))
            })
    }
}

/// Asks for a name; `save` runs with it and the dialog stays open on failure, showing why.
pub fn ask_name(
    title: SharedString,
    side: Side,
    initial: &str,
    ok: SharedString,
    save: impl Fn(String, &mut Window, &mut App) -> Op<()> + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| InputState::new(window, cx).default_value(initial.to_owned()));
    let form = cx.new(|cx| {
        cx.subscribe_in(
            &input,
            window,
            |form: &mut NameForm, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    form.submit(window, cx);
                }
            },
        )
        .detach();
        NameForm {
            input: input.clone(),
            side,
            initial: initial.to_owned(),
            error: None,
            saving: false,
            save: Rc::new(save),
            dialog: None,
            task: Task::ready(()),
        }
    });
    let first = Cell::new(true);
    let dialog_form = form.clone();
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        let saving = dialog_form.read(cx).saving;
        let submit = dialog_form.clone();
        let cancel = dialog_form.clone();
        let confirm = dialog_form.clone();
        dialog
            .title(title.clone())
            .w(px(420.))
            // Enter confirms the dialog too: by default that closes it before the save answers.
            .on_enter(move |window, cx| {
                confirm.update(cx, |f, cx| f.submit(window, cx));
                false
            })
            .child(dialog_form.clone())
            .footer(
                DialogButtons::new()
                    .child(
                        Button::new("name-cancel")
                            .label(t("common.cancel", "Cancel"))
                            .on_click(move |_, window, cx| {
                                cancel.update(cx, |f, cx| f.close(window, cx))
                            }),
                    )
                    .child(
                        Button::new("name-save")
                            .primary()
                            .label(ok.clone())
                            .loading(saving)
                            .on_click(move |_, window, cx| {
                                submit.update(cx, |f, cx| f.submit(window, cx))
                            }),
                    ),
            )
    });
    form.update(cx, |f, _| f.dialog = Some(id));
}

/// "a, b, c" or "a, b, c and 4 more".
pub fn file_names(names: &[&str], max: usize) -> String {
    if names.len() <= max {
        return names.join(", ");
    }
    tf(
        "files.dialogs.andMore",
        "{names} and {count} more",
        &[
            ("names", &names[..max].join(", ")),
            ("count", &(names.len() - max).to_string()),
        ],
    )
    .to_string()
}

/// Asks before deleting `entries`; `confirmed` runs on Delete.
pub fn confirm_delete(
    entries: &[FileEntry],
    confirmed: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, description) = match entries {
        [entry] => {
            let dir = entry.kind == EntryKind::Dir;
            let args = [("name", entry.name.as_str())];
            if dir {
                (
                    tf(
                        "files.dialogs.deleteFolderTitle",
                        "Delete folder \"{name}\"?",
                        &args,
                    ),
                    t(
                        "files.dialogs.deleteFolderContent",
                        "The folder and everything inside it will be deleted. This cannot be undone.",
                    ),
                )
            } else {
                (
                    tf(
                        "files.dialogs.deleteFileTitle",
                        "Delete file \"{name}\"?",
                        &args,
                    ),
                    t(
                        "files.dialogs.deleteFileContent",
                        "The file will be deleted. This cannot be undone.",
                    ),
                )
            }
        }
        _ => {
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            let mut text = tf(
                "files.dialogs.deleteManyNames",
                "{names}.",
                &[("names", &file_names(&names, 5))],
            )
            .to_string();
            if entries.iter().any(|e| e.kind == EntryKind::Dir) {
                text.push(' ');
                text.push_str(&t(
                    "files.dialogs.deleteManyFolders",
                    "Folders are deleted with everything inside.",
                ));
            }
            (
                tf(
                    "files.dialogs.deleteManyTitle",
                    "Delete {count} items?",
                    &[("count", &entries.len().to_string())],
                ),
                text.into(),
            )
        }
    };
    let confirmed = Rc::new(confirmed);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let confirmed = confirmed.clone();
        alert
            .title(title.clone())
            .description(description.clone())
            .answers(
                t("common.cancel", "Cancel"),
                t("common.delete", "Delete"),
                ButtonVariant::Danger,
                move |window, cx| {
                    confirmed(window, cx);
                    true
                },
            )
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext};

    use super::*;
    use crate::ui::dialog_buttons::testing::*;

    fn entry(name: &str) -> FileEntry {
        FileEntry {
            name: name.into(),
            path: format!("/srv/{name}"),
            kind: EntryKind::File,
            size: Some(1),
            modified: None,
            permissions: None,
            hidden: false,
        }
    }

    /// A window with the delete question of a file, and the number of times it was confirmed.
    fn asked(cx: &mut TestAppContext) -> (AnyWindowHandle, Rc<Cell<usize>>) {
        let window = window(cx);
        let deleted = Rc::new(Cell::new(0));
        let count = deleted.clone();
        act(window, cx, |w, cx| {
            confirm_delete(
                &[entry("a.txt")],
                move |_, _| count.set(count.get() + 1),
                w,
                cx,
            )
        });
        (window, deleted)
    }

    #[gpui_kit::test]
    fn enter_on_the_cancel_of_a_delete_question_deletes_nothing(cx: &mut TestAppContext) {
        let (window, deleted) = asked(cx);
        tab_to("cancel", window, cx);
        act(window, cx, |w, cx| w.press("enter", cx));
        assert!(!is_open(window, cx));
        assert_eq!(deleted.get(), 0);
    }

    #[gpui_kit::test]
    fn enter_typed_as_a_delete_question_opens_deletes_nothing(cx: &mut TestAppContext) {
        let (window, deleted) = asked(cx);
        assert!(focused("cancel", window, cx));
        act(window, cx, |w, cx| w.press("enter", cx));
        assert!(!is_open(window, cx));
        assert_eq!(deleted.get(), 0);
    }

    #[gpui_kit::test]
    fn the_delete_button_deletes(cx: &mut TestAppContext) {
        for how in ["enter", "space", "click"] {
            let (window, deleted) = asked(cx);
            if how == "click" {
                act(window, cx, |w, cx| w.click("ok", cx));
            } else {
                tab_to("ok", window, cx);
                act(window, cx, |w, cx| w.press(how, cx));
            }
            assert!(!is_open(window, cx), "{how}");
            assert_eq!(deleted.get(), 1, "{how}");
        }
    }

    #[gpui_kit::test]
    fn enter_on_the_cancel_of_the_name_dialog_saves_nothing(cx: &mut TestAppContext) {
        for (button, expected) in [
            (Some("name-cancel"), 0),
            (Some("close"), 0),
            (None, 1),
            (Some("name-save"), 1),
        ] {
            let window = window(cx);
            let saved = Rc::new(Cell::new(0));
            let count = saved.clone();
            act(window, cx, |w, cx| {
                let save = move |_: String, _: &mut Window, _: &mut App| -> Op<()> {
                    count.set(count.get() + 1);
                    Box::pin(async { Ok(()) })
                };
                ask_name(
                    "New".into(),
                    Side::Remote,
                    "a",
                    "Create".into(),
                    save,
                    w,
                    cx,
                )
            });
            act(window, cx, |w, cx| w.input("b", cx));
            if let Some(button) = button {
                tab_to(button, window, cx);
            }
            act(window, cx, |w, cx| w.press("enter", cx));
            assert!(!is_open(window, cx), "{button:?}");
            assert_eq!(saved.get(), expected, "{button:?}");
        }
    }

    #[test]
    fn long_name_lists_are_cut() {
        assert_eq!(file_names(&["a", "b"], 3), "a, b");
        assert_eq!(file_names(&["a", "b", "c", "d"], 2), "a, b and 2 more");
    }
}
