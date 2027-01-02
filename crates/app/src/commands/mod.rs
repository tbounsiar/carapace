//! Saved commands: shell commands kept as text, edited in a dialog and inserted or run from a
//! terminal. What a terminal gets is worked out in `carapace_core::commands`.
//!
//! The text of a command never goes to the log, nor to an error.

mod editor;
mod picker;

pub(crate) use editor::reference;

#[cfg(test)]
mod tests;

use std::rc::Rc;

use carapace_core::commands;
use carapace_core::config::SavedCommand;
use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, Entity, KeyBinding, Keystroke, SharedString, Window, actions};

use crate::backend::BackendExt as _;
use crate::i18n::{t, tf};
use crate::manage::{call, notify_error};
use crate::model::AppModel;
use crate::terminal::{INSERT_COMMAND_SHORTCUT, TerminalView};
use crate::ui::Answers as _;

actions!(
    commands,
    [
        /// Runs the highlighted command of the picker.
        RunCommand,
        /// Saves the command being edited.
        SaveCommand,
        /// Leaves the text of the command for the next field.
        NextField,
        /// Leaves the text of the command for the previous field.
        PreviousField,
    ]
);

const PICKER_CONTEXT: &str = "CommandPicker";
const FORM_CONTEXT: &str = "CommandForm";

const RUN_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(RUN_SHORTCUT, RunCommand, Some(PICKER_CONTEXT)),
        KeyBinding::new(RUN_SHORTCUT, SaveCommand, Some(FORM_CONTEXT)),
        // In a textarea Tab indents, which would trap the keyboard in the form.
        KeyBinding::new("tab", NextField, Some("CommandForm > Input")),
        KeyBinding::new("shift-tab", PreviousField, Some("CommandForm > Input")),
    ]);
}

/// A shortcut as the platform writes it.
fn keys(shortcut: &'static str) -> SharedString {
    match Keystroke::parse(shortcut) {
        Ok(keystroke) => Kbd::format(&keystroke).into(),
        Err(_) => shortcut.to_owned().into(),
    }
}

/// The explanation of a page without commands.
pub fn none_text() -> SharedString {
    tf(
        "commands.noneText",
        "Save the commands you retype on your hosts, then insert them from a terminal with {shortcut}.",
        &[("shortcut", &keys(INSERT_COMMAND_SHORTCUT))],
    )
}

/// Whether the lowercase `query` is in the name, the text or the description.
pub fn matches(command: &SavedCommand, query: &str) -> bool {
    query.is_empty()
        || [
            Some(&command.name),
            Some(&command.text),
            command.description.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|text| text.to_lowercase().contains(query))
}

/// The first line, with how many more there are: "docker compose pull (+2 lines)".
pub fn first_line(text: &str) -> SharedString {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    match lines.count() {
        0 => first.to_owned().into(),
        more => tf(
            "commands.card.lines",
            "{line} (+{count, plural, one {# line} other {# lines}})",
            &[("line", first), ("count", &more.to_string())],
        ),
    }
}

/// Opens the saved commands for `terminal`, the only one that gets what is picked.
pub fn open_picker(terminal: &Entity<TerminalView>, window: &mut Window, cx: &mut App) {
    picker::open(terminal, window, cx);
}

/// Opens the editor on an empty command; `project_id` and `parent_id` `None`: the top level of
/// Home.
pub fn new_command(
    project_id: Option<String>,
    parent_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    editor::open_new(project_id, parent_id, String::new(), window, cx);
}

/// [`new_command`] with its text, at the top level of the scope.
pub fn new_command_with(
    project_id: Option<String>,
    text: String,
    window: &mut Window,
    cx: &mut App,
) {
    editor::open_new(project_id, None, text, window, cx);
}

pub fn edit_command(command_id: String, window: &mut Window, cx: &mut App) {
    if let Some(command) = find(&command_id, cx) {
        editor::open_edit(command, window, cx);
    }
}

fn find(command_id: &str, cx: &App) -> Option<SavedCommand> {
    AppModel::global(cx)
        .read(cx)
        .config
        .as_ref()?
        .command(command_id)
        .cloned()
}

/// Saves a copy next to the command under the first free "{name} copy" name, then opens it.
fn duplicate_command(command_id: String, window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let model = AppModel::global(cx).read(cx);
    let Some(name) = model.config.as_ref().and_then(|config| {
        commands::free_name(
            config,
            &command_id,
            |name| tf("commands.duplicate.name", "{name} copy", &[("name", name)]).to_string(),
            |name, n| {
                tf(
                    "commands.duplicate.nameN",
                    "{name} copy {n}",
                    &[("name", name), ("n", &n.to_string())],
                )
                .to_string()
            },
        )
    }) else {
        return;
    };
    let store = cx.backend().store.clone();
    call(
        async move { commands::duplicate(&store, &command_id, &name) },
        move |result, cx| match result {
            Ok(copy) => {
                let _ = handle.update(cx, |_, window, cx| {
                    editor::open_edit(copy, window, cx);
                });
            }
            Err(e) => notify_error(
                t("commands.duplicate.failed", "Command not duplicated"),
                &e,
                cx,
            ),
        },
        cx,
    );
}

fn delete_command(command_id: String, window: &mut Window, cx: &mut App) {
    let Some(name) = find(&command_id, cx).map(|c| c.name) else {
        return;
    };
    let body = tf(
        "commands.delete.body",
        "“{name}” will be deleted. This cannot be undone.",
        &[("name", &name)],
    );
    let id = Rc::new(command_id);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let id = id.clone();
        alert
            .title(t("commands.delete.title", "Delete command?"))
            .description(body.clone())
            .answers(
                t("common.cancel", "Cancel"),
                t("common.delete", "Delete"),
                ButtonVariant::Danger,
                move |_, cx| {
                    let (store, id) = (cx.backend().store.clone(), id.to_string());
                    crate::manage::apply(
                        t("commands.delete.failed", "Command not deleted"),
                        async move { commands::delete(&store, &id) },
                        cx,
                    );
                    true
                },
            )
    });
}

/// The actions of a command's row, before "Move to…". The name is in the editor: no Rename.
pub fn row_items(menu: PopupMenu, command_id: &str) -> PopupMenu {
    let (edited, copied) = (command_id.to_owned(), command_id.to_owned());
    menu.item(
        PopupMenuItem::new(t("commands.menu.edit", "Edit"))
            .icon(IconName::Pencil)
            .on_click(move |_, window, cx| edit_command(edited.clone(), window, cx)),
    )
    .item(
        PopupMenuItem::new(t("commands.menu.duplicate", "Duplicate"))
            .icon(IconName::CopyPlus)
            .on_click(move |_, window, cx| duplicate_command(copied.clone(), window, cx)),
    )
}

pub fn delete_item(command_id: String) -> PopupMenuItem {
    PopupMenuItem::new(t("commands.menu.delete", "Delete"))
        .icon(IconName::Trash)
        .on_click(move |_, window, cx| delete_command(command_id.clone(), window, cx))
}

/// The "New command" item of a scope menu, "New command here" in a collection's.
pub fn new_command_item(project_id: Option<String>, parent_id: Option<String>) -> PopupMenuItem {
    let label = if parent_id.is_some() {
        t("commands.newHere", "New command here")
    } else {
        t("commands.new", "New command")
    };
    PopupMenuItem::new(label)
        .icon(IconName::SquareChevronRight)
        .on_click(move |_, window, cx| {
            new_command(project_id.clone(), parent_id.clone(), window, cx)
        })
}
