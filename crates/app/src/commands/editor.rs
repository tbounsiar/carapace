//! The New / Edit command dialog.

use std::rc::Rc;

use carapace_core::commands::{self, Check};
use carapace_core::config::validate::{MAX_COMMAND_CHARS, MAX_COMMAND_DESCRIPTION_CHARS};
use carapace_core::config::{CommandInput, SavedCommand};
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::form::{field, v_form};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::select::Select;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, div, prelude::FluentBuilder as _, px,
};

use super::{FORM_CONTEXT, NextField, PreviousField, SaveCommand, keys};
use crate::backend::BackendExt as _;
use crate::connect::name_list;
use crate::i18n::{error_text, t, tf};
use crate::manage::form_dialog::{self, Closer, Guard};
use crate::manage::location::{self, Picker};
use crate::manage::{call, name_taken, validate};
use crate::model::AppModel;
use crate::terminal::{INSERT_COMMAND_SHORTCUT, mono_font};
use crate::ui::Answers as _;

/// The fields as typed, compared with the ones the dialog opened with.
#[derive(Clone, PartialEq, Eq)]
struct Draft {
    name: String,
    text: String,
    description: String,
    /// New commands only.
    parent_id: Option<String>,
}

pub(super) struct CommandForm {
    /// `None`: a new command.
    command_id: Option<String>,
    project_id: Option<String>,
    pub(super) name: Entity<InputState>,
    pub(super) text: Entity<TextareaState>,
    pub(super) description: Entity<InputState>,
    location: Option<Picker>,
    opened_with: Draft,
    check: Check,
    name_error: Option<SharedString>,
    text_error: Option<SharedString>,
    description_error: Option<SharedString>,
    error: Option<SharedString>,
    busy: bool,
    closer: Option<Closer>,
}

pub(super) fn open_new(
    project_id: Option<String>,
    parent_id: Option<String>,
    text: String,
    window: &mut Window,
    cx: &mut App,
) -> Entity<CommandForm> {
    let location = location::picker(project_id.as_deref(), parent_id.as_deref(), window, cx);
    let blank = SavedCommand {
        id: String::new(),
        name: String::new(),
        project_id,
        parent_id,
        text,
        description: None,
    };
    open(None, blank, Some(location), window, cx)
}

pub(super) fn open_edit(
    command: SavedCommand,
    window: &mut Window,
    cx: &mut App,
) -> Entity<CommandForm> {
    open(Some(command.id.clone()), command, None, window, cx)
}

fn open(
    command_id: Option<String>,
    command: SavedCommand,
    location: Option<Picker>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<CommandForm> {
    let (title, submit_label) = if command_id.is_some() {
        (
            t("commands.editor.editTitle", "Edit command"),
            t("common.save", "Save"),
        )
    } else {
        (
            t("commands.editor.newTitle", "New command"),
            t("common.create", "Create"),
        )
    };
    let named = !command.name.is_empty();
    let form = cx.new(|cx| CommandForm::new(command_id, command, location, window, cx));
    let focus = form.read_with(cx, |f, cx| {
        if named {
            f.text.focus_handle(cx)
        } else {
            f.name.focus_handle(cx)
        }
    });
    let submit: form_dialog::Submit = {
        let form = form.clone();
        Rc::new(move |_: &Closer, cx: &mut App| form.update(cx, |f, cx| f.save(cx)))
    };
    let guard = Guard {
        width: px(640.),
        busy: {
            let form = form.clone();
            Rc::new(move |cx| form.read(cx).busy)
        },
        may_close: {
            let form = form.clone();
            Rc::new(move |closer, window, cx| {
                let changed = form.read(cx).changed(cx);
                if changed {
                    ask_to_discard(closer.clone(), window, cx);
                }
                !changed
            })
        },
    };
    let closer = form_dialog::open_guarded(
        form_dialog::Spec {
            title,
            submit_label,
            danger: false,
        },
        guard,
        form.clone(),
        focus,
        submit,
        window,
        cx,
    );
    form.update(cx, |f, _| f.closer = Some(closer));
    form
}

fn ask_to_discard(closer: Closer, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let closer = closer.clone();
        alert
            .title(t(
                "commands.editor.discardTitle",
                "Discard unsaved changes?",
            ))
            .description(t(
                "commands.editor.discardText",
                "Your changes to this command are not saved.",
            ))
            .answers(
                t("commands.editor.keep", "Keep editing"),
                t("commands.editor.discard", "Discard"),
                ButtonVariant::Danger,
                move |_, cx| {
                    let closer = closer.clone();
                    // The closer updates the window, which is being updated now.
                    cx.defer(move |cx| closer.close(cx));
                    true
                },
            )
    });
}

fn too_long(text: &str) -> Option<SharedString> {
    (commands::clean(text).chars().count() > MAX_COMMAND_CHARS).then(|| {
        tf(
            "commands.editor.textTooLong",
            "The command is longer than {max} characters",
            &[("max", &MAX_COMMAND_CHARS.to_string())],
        )
    })
}

impl CommandForm {
    fn new(
        command_id: Option<String>,
        command: SavedCommand,
        location: Option<Picker>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let description = command.description.clone().unwrap_or_default();
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("commands.editor.namePlaceholder", "Follow the app log"))
                .default_value(command.name.clone())
        });
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder(t("commands.editor.textPlaceholder", "journalctl -u app -f"))
                .default_value(command.text.clone())
        });
        let description =
            cx.new(|cx| InputState::new(window, cx).default_value(description.clone()));
        cx.subscribe(&name, |f, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                f.name_error = None;
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&text, |f, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                f.text_error = too_long(&f.text.read(cx).value());
                f.recheck(cx);
            }
        })
        .detach();
        cx.subscribe(&description, |f, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                f.description_error = None;
                cx.notify();
            }
        })
        .detach();
        cx.observe(&AppModel::global(cx), |f, _, cx| f.recheck(cx))
            .detach();
        let mut form = Self {
            command_id,
            project_id: command.project_id,
            name,
            text,
            description,
            location,
            opened_with: Draft {
                name: String::new(),
                text: String::new(),
                description: String::new(),
                parent_id: None,
            },
            check: Check::default(),
            name_error: None,
            text_error: None,
            description_error: None,
            error: None,
            busy: false,
            closer: None,
        };
        form.opened_with = form.draft(cx);
        // A selection of the terminal can be longer than a command.
        form.text_error = too_long(&form.opened_with.text);
        form.recheck(cx);
        form
    }

    fn draft(&self, cx: &App) -> Draft {
        Draft {
            name: self.name.read(cx).value().to_string(),
            text: self.text.read(cx).value().to_string(),
            description: self.description.read(cx).value().to_string(),
            parent_id: self.location.as_ref().and_then(|l| location::picked(l, cx)),
        }
    }

    pub(super) fn changed(&self, cx: &App) -> bool {
        self.draft(cx) != self.opened_with
    }

    fn recheck(&mut self, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value();
        self.check = AppModel::global(cx)
            .read(cx)
            .config
            .as_ref()
            .map(|config| commands::check(config, self.project_id.as_deref(), &text))
            .unwrap_or_default();
        self.error = None;
        cx.notify();
    }

    /// What is wrong with the fields, next to each. `true` when nothing is.
    fn validated(&mut self, draft: &Draft) -> bool {
        let label = t("commands.editor.name", "Name");
        self.name_error = validate::name(&label, &draft.name).err();
        self.text_error = if commands::clean(&draft.text).is_empty() {
            Some(t("commands.editor.textRequired", "Enter a command"))
        } else {
            too_long(&draft.text)
        };
        let length = draft.description.trim().chars().count();
        self.description_error = (length > MAX_COMMAND_DESCRIPTION_CHARS).then(|| {
            tf(
                "commands.editor.descriptionTooLong",
                "The description is longer than {max} characters",
                &[("max", &MAX_COMMAND_DESCRIPTION_CHARS.to_string())],
            )
        });
        self.name_error.is_none()
            && self.text_error.is_none()
            && self.description_error.is_none()
            && self.check.secret.is_empty()
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.error = None;
        let draft = self.draft(cx);
        cx.notify();
        if !self.validated(&draft) {
            return;
        }
        self.busy = true;
        let input = CommandInput {
            name: draft.name,
            text: draft.text,
            description: Some(draft.description),
        };
        let store = cx.backend().store.clone();
        let (id, project, parent) = (
            self.command_id.clone(),
            self.project_id.clone(),
            draft.parent_id,
        );
        let this = cx.entity();
        call(
            async move {
                match id {
                    Some(id) => commands::update(&store, &id, &input),
                    None => commands::create(&store, project.as_deref(), parent.as_deref(), &input),
                }
                .map(|_| ())
            },
            move |result, cx| match result {
                Ok(()) => {
                    if let Some(closer) = this.read(cx).closer.clone() {
                        closer.close(cx);
                    }
                }
                Err(e) => this.update(cx, |f, cx| {
                    f.busy = false;
                    match e.code {
                        "conflict" | "already_exists" => {
                            f.name_error = Some(name_taken("command"));
                        }
                        _ => f.error = Some(error_text(&e)),
                    }
                    cx.notify();
                }),
            },
            cx,
        );
    }

    /// Why the text cannot be saved as it is: told while typing, before the save.
    fn secret_error(&self) -> Option<SharedString> {
        let names = &self.check.secret;
        (!names.is_empty()).then(|| {
            tf(
                "commands.editor.secret",
                "{names} {count, plural, one {is a secret variable} other {are secret variables}}. A command shows on screen and stays in the shell history, so secrets are not allowed in it. Let the program ask for the value, or have the command read it from a protected file on the host.",
                &[
                    ("names", &name_list(names)),
                    ("count", &names.len().to_string()),
                ],
            )
        })
    }

    /// What does not prevent the save.
    fn notes(&self) -> Vec<SharedString> {
        let mut notes = Vec::new();
        if let Some(first) = self.check.undefined.first() {
            notes.push(tf(
                "commands.editor.undefined",
                "No value yet: {names}. To keep {example} as plain text, write {escaped}.",
                &[
                    ("names", &name_list(&self.check.undefined)),
                    ("example", &reference(first)),
                    ("escaped", &format!("\\{}", reference(first))),
                ],
            ));
        }
        if let Some(first) = self.check.escaped.first() {
            let example = format!("\\{}", reference(first));
            notes.push(tf(
                "commands.editor.escaped",
                "{example} stays as plain text because of the backslash. To use the variable after a backslash, write {doubled}.",
                &[("doubled", &format!("\\{example}")), ("example", &example)],
            ));
        }
        if let Some(first) = self.check.dollar.first() {
            notes.push(tf(
                "commands.editor.dollar",
                "{shell} is sent to the shell as is. For the Carapace variable, write {example}.",
                &[
                    ("shell", &format!("${{{first}}}")),
                    ("example", &reference(first)),
                ],
            ));
        }
        notes
    }
}

/// `{{name}}`. Given to the messages as a value: braces are syntax in them.
pub(crate) fn reference(name: &str) -> String {
    format!("{{{{{name}}}}}")
}

impl Render for CommandForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let hint = |text: SharedString| div().text_sm().text_color(muted).child(text);
        let notes = self.notes();
        let text_label = t("commands.editor.text", "Command");

        let mut name = field()
            .label(t("commands.editor.name", "Name"))
            .required(true)
            .child(Input::new(&self.name).id("command-name"));
        if let Some(e) = &self.name_error {
            name = name.error(e.clone());
        }
        let mut text = field().label(text_label.clone()).required(true).child(
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    div()
                        .id("command-text")
                        .test_support()
                        .w_full()
                        .font_family(mono_font(cx))
                        .child(Textarea::new(&self.text).aria_label(text_label)),
                )
                .child(hint(tf(
                    "commands.editor.syntax",
                    "Write {example} for a variable. {shell} is left to the shell.",
                    &[("example", &reference("name")), ("shell", "${name}")],
                )))
                .child(
                    v_flex()
                        .id("command-notes")
                        .role(Role::Status)
                        .aria_label(SharedString::from(notes.join(" ")))
                        .gap_1()
                        .children(notes.into_iter().map(hint)),
                ),
        );
        if let Some(e) = self.text_error.clone().or_else(|| self.secret_error()) {
            text = text.error(e);
        }
        let mut description = field()
            .label(t("commands.editor.description", "Description"))
            .child(Input::new(&self.description).id("command-description"));
        if let Some(e) = &self.description_error {
            description = description.error(e.clone());
        }
        v_flex()
            .id("command-form")
            .key_context(FORM_CONTEXT)
            .on_action(cx.listener(|f, _: &SaveCommand, _, cx| f.save(cx)))
            .on_action(|_: &NextField, window, cx| window.focus_next(cx))
            .on_action(|_: &PreviousField, window, cx| window.focus_prev(cx))
            .gap_3()
            .child(
                v_form()
                    .child(name)
                    .child(text)
                    .child(description)
                    .when_some(self.location.as_ref(), |form, location| {
                        form.child(
                            field()
                                .label(t("manage.hostEditor.location", "Location"))
                                .child(Select::new(location)),
                        )
                    }),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(hint(t(
                        "commands.editor.plainText",
                        "Saved as plain text in data.json. Do not put passwords in it.",
                    )))
                    .child(hint(tf(
                        "commands.editor.hint",
                        "In a terminal, press {shortcut} to insert or run it.",
                        &[("shortcut", &keys(INSERT_COMMAND_SHORTCUT))],
                    ))),
            )
            .when_some(self.error.clone(), |d, e| {
                d.child(
                    div()
                        .id("command-error")
                        .role(Role::Alert)
                        .text_sm()
                        .text_color(danger)
                        .child(e),
                )
            })
    }
}

#[cfg(test)]
impl CommandForm {
    pub(super) fn errors_for_tests(&self) -> [Option<String>; 4] {
        [
            self.name_error.as_ref().map(ToString::to_string),
            self.text_error
                .clone()
                .or_else(|| self.secret_error())
                .map(|e| e.to_string()),
            self.description_error.as_ref().map(ToString::to_string),
            self.error.as_ref().map(ToString::to_string),
        ]
    }

    pub(super) fn notes_for_tests(&self) -> Vec<String> {
        self.notes().iter().map(ToString::to_string).collect()
    }
}
