//! The saved commands a terminal can use: search, see the exact text it would get, then insert
//! it at the cursor or run it.
//!
//! What is sent is the text shown. The state of the highlighted command is worked out again
//! when a key is pressed, and nothing is sent when it is not the one on screen any more.
//!
//! A held Enter repeats: only the first press acts.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use carapace_core::commands::{self, MAX_RESOLVED_BYTES, Problem};
use carapace_core::config::{Node, VariableScope};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, IndexPath, Sizable as _, WindowExt as _,
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Font, IndentAdjustment,
    InteractiveElement as _, IntoElement, Keystroke, LineFragment, ParentElement as _, Pixels,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, WeakEntity, Window, div, prelude::FluentBuilder as _, px, rems,
};

use super::{PICKER_CONTEXT, RUN_SHORTCUT, RunCommand, first_line, keys};
use crate::connect::name_list;
use crate::i18n::{t, tf};
use crate::manage::notify_error;
use crate::model::AppModel;
use crate::shell::workspace::Workspace;
use crate::terminal::{Live, TerminalView, mono_font};
use crate::theme::status_text;
use crate::ui::{DialogButtons, EmptyState, OnEnter as _, dialog_buttons, held_enter};

const WIDTH: f32 = 640.;
/// Under this window height the list is shorter, and under this width the buttons show no keys.
const SMALL_WINDOW: f32 = 600.;
/// Under this width the dialog shrinks or the longest translations take a third line of status.
const NARROW_WINDOW: f32 = 760.;
const STATUS_LINE: f32 = 1.25;
/// A longer line is shown whole and confirmed before it runs.
const MAX_LINE_CHARS: usize = 300;
const PREVIEW_LINES: usize = 3;
/// More than the preview can show: the rest of a long text is not laid out.
const PREVIEW_CHARS: usize = 1000;
/// Font size and line height of the preview, in rems.
const PREVIEW_FONT: f32 = 0.75;
const PREVIEW_LINE: f32 = 1.125;
const CONFIRM_ROWS: usize = 12;

/// What the highlighted command can do. `PartialEq` tells whether the screen is up to date.
#[derive(Clone, PartialEq)]
enum State {
    Connecting,
    Ended,
    Problem(Problem),
    Ready {
        session: String,
        bracketed: bool,
        lines: usize,
        uses_variables: bool,
        /// Variables it uses whose value is empty.
        empty: Vec<String>,
        /// A tab reaches the line editor of the shell, which completes instead of writing it.
        tabs: bool,
        /// Running it asks first: what it does is not plain from the preview.
        asks: bool,
    },
}

/// The highlighted command as the footer shows it. No `Debug`: it holds the text.
#[derive(Clone, PartialEq)]
struct Shown {
    command_id: String,
    /// What is sent, or the text as saved when it has no value for a variable.
    text: String,
    state: State,
}

impl Shown {
    fn can_insert(&self) -> bool {
        matches!(
            self.state,
            State::Ready { lines, bracketed, tabs, .. } if bracketed || (lines == 1 && !tabs)
        )
    }

    fn can_run(&self) -> bool {
        matches!(self.state, State::Ready { .. })
    }
}

struct Row {
    id: String,
    name: SharedString,
    /// The collections it is in, empty at the top level.
    place: SharedString,
    line: SharedString,
    keywords: Vec<SharedString>,
}

struct Group {
    label: Option<SharedString>,
    rows: Vec<Row>,
}

pub(super) struct Picker {
    /// Weak: closing the tab closes its shell, even under the picker.
    terminal: WeakEntity<TerminalView>,
    host_id: String,
    list: Entity<CommandState>,
    groups: Vec<Group>,
    /// What the last frame showed.
    shown: Rc<RefCell<Option<Shown>>>,
    preview_width: Rc<Cell<Pixels>>,
    dialog: Option<DialogId>,
    _watch: Vec<Subscription>,
}

pub(super) fn open(terminal: &Entity<TerminalView>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| Picker::new(terminal, window, cx));
    let picker = view.clone();
    let first = Cell::new(true);
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            let list = view.read(cx).list.clone();
            list.update(cx, |list, cx| list.focus(window, cx));
        }
        let (title, empty) = {
            let picker = view.read(cx);
            (picker.title(cx), picker.groups.is_empty())
        };
        let new = view.downgrade();
        dialog
            .title(title)
            .w(px(WIDTH))
            .on_enter(move |window, cx| {
                // Enter without a command: the only thing to do is to write one.
                if empty {
                    let _ = new.update(cx, |p, cx| p.new_command(window, cx));
                }
                false
            })
            .child(view.clone())
    });
    picker.update(cx, |p, _| p.dialog = Some(id));
}

impl Picker {
    fn new(terminal: &Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = AppModel::global(cx);
        let watch = vec![
            cx.observe_in(&model, window, |p: &mut Self, _, window, cx| {
                p.reload(window, cx)
            }),
            cx.observe(terminal, |_, _, cx| cx.notify()),
            cx.observe_release(terminal, |_, _, cx| cx.notify()),
        ];
        let host_id = terminal.read(cx).host_id().to_owned();
        Self {
            groups: groups(model.read(cx), &host_id),
            terminal: terminal.downgrade(),
            host_id,
            list: cx.new(|cx| CommandState::new(window, cx)),
            shown: Rc::default(),
            preview_width: Rc::new(Cell::new(px(WIDTH))),
            dialog: None,
            _watch: watch,
        }
    }

    /// Follows the configuration, and keeps the same command highlighted.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.groups = groups(AppModel::global(cx).read(cx), &self.host_id);
        cx.notify();
        let highlighted = self.shown.borrow().as_ref().map(|s| s.command_id.clone());
        let Some(path) = highlighted.and_then(|id| self.path(&id)) else {
            return;
        };
        let list = self.list.clone();
        // The list knows the new rows once they were drawn.
        window.on_next_frame(move |window, cx| {
            list.update(cx, |list, cx| {
                if list.selected_index().is_some() {
                    list.set_selected_index(Some(path), window, cx);
                }
            });
        });
    }

    fn path(&self, command_id: &str) -> Option<IndexPath> {
        self.groups.iter().enumerate().find_map(|(section, group)| {
            let row = group.rows.iter().position(|r| r.id == command_id)?;
            Some(IndexPath::new(row).section(section))
        })
    }

    fn row(&self, path: IndexPath) -> Option<&Row> {
        self.groups.get(path.section)?.rows.get(path.row)
    }

    fn host_name(&self, cx: &App) -> String {
        AppModel::global(cx)
            .read(cx)
            .host(&self.host_id)
            .map(|h| h.name.clone())
            .unwrap_or_default()
    }

    fn title(&self, cx: &App) -> SharedString {
        tf(
            "commands.picker.title",
            "Commands for {host}",
            &[("host", &self.host_name(cx))],
        )
    }

    fn environment_id(&self, cx: &App) -> Option<String> {
        let terminal = self.terminal.upgrade()?;
        terminal.read(cx).environment().map(str::to_owned)
    }

    fn environment_name(&self, cx: &App) -> Option<String> {
        let id = self.environment_id(cx)?;
        let model = AppModel::global(cx).read(cx);
        let project = model.project(model.host(&self.host_id)?.project_id.as_deref()?)?;
        Some(project.environment(&id)?.name.clone())
    }

    /// Where the values come from: the environment, else the host's project or Home.
    fn place(&self, cx: &App) -> String {
        self.environment_name(cx)
            .or_else(|| {
                let model = AppModel::global(cx).read(cx);
                let project = model.host(&self.host_id)?.project_id.as_deref()?;
                Some(model.project(project)?.name.clone())
            })
            .unwrap_or_else(|| t("common.home", "Home").to_string())
    }

    /// What `command_id` can do now, from the terminal and the configuration as they are.
    fn evaluate(&self, command_id: &str, window: &Window, cx: &App) -> Option<Shown> {
        let config = AppModel::global(cx).read(cx).config.as_ref()?;
        let command = config.command(command_id)?;
        let terminal = self.terminal.upgrade();
        let live = match &terminal {
            Some(terminal) => terminal.read(cx).live(),
            None => Live::Ended,
        };
        let environment = terminal
            .as_ref()
            .and_then(|terminal| terminal.read(cx).environment());
        let resolved = commands::resolve(config, &self.host_id, environment, &command.text);
        let text = match &resolved {
            Ok(resolved) => resolved.text.clone(),
            Err(_) => command.text.clone(),
        };
        let state = match (live, resolved) {
            (Live::Connecting, _) => State::Connecting,
            (Live::Ended, _) => State::Ended,
            (Live::Open { .. }, Err(problem)) => State::Problem(problem),
            (Live::Open { session, bracketed }, Ok(resolved)) => {
                let tabs = !bracketed && text.contains('\t');
                State::Ready {
                    session,
                    bracketed,
                    lines: resolved.lines,
                    uses_variables: resolved.uses_variables,
                    asks: resolved.lines > 1
                        || tabs
                        || !resolved.empty.is_empty()
                        || !self.fits_preview(&text, window, cx),
                    empty: resolved.empty,
                    tabs,
                }
            }
        };
        Some(Shown {
            command_id: command_id.to_owned(),
            text,
            state,
        })
    }

    /// Whether the preview shows all of this line.
    fn fits_preview(&self, line: &str, window: &Window, cx: &App) -> bool {
        if line.chars().count() > MAX_LINE_CHARS {
            return false;
        }
        let font = Font {
            family: mono_font(cx),
            ..window.text_style().font()
        };
        let size = rems(PREVIEW_FONT).to_pixels(window.rem_size());
        let mut wrapper = cx.text_system().line_wrapper(font, size);
        let breaks = wrapper
            .wrap_line(
                &[LineFragment::text(line)],
                self.preview_width.get(),
                IndentAdjustment::NoIndent,
            )
            .count();
        breaks < PREVIEW_LINES
    }

    /// The command to act on, when it is what the screen shows: otherwise the screen is brought
    /// up to date and the user decides again.
    fn current(&self, command_id: &str, window: &Window, cx: &mut Context<Self>) -> Option<Shown> {
        let fresh = self.evaluate(command_id, window, cx);
        if fresh.is_some() && *self.shown.borrow() == fresh {
            return fresh;
        }
        cx.notify();
        None
    }

    fn highlighted(&self, cx: &App) -> Option<String> {
        let path = self.list.read(cx).selected_index()?;
        Some(self.row(path)?.id.clone())
    }

    fn insert(&mut self, command_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if held_enter::repeats(window, cx) {
            return;
        }
        let Some(shown) = self.current(command_id, window, cx) else {
            return;
        };
        if shown.can_insert() {
            self.send(&shown, false, window, cx);
        }
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if held_enter::repeats(window, cx) {
            return;
        }
        let Some(shown) = self
            .highlighted(cx)
            .and_then(|id| self.current(&id, window, cx))
        else {
            return;
        };
        match &shown.state {
            State::Ready { asks: true, .. } => self.confirm_run(shown, window, cx),
            State::Ready { asks: false, .. } => {
                self.send(&shown, true, window, cx);
            }
            _ => {}
        }
    }

    /// Sends what was shown to the shell it was shown for, then goes back to the terminal. The
    /// picker stays open when nothing was sent: that shell is gone, or takes the text in another
    /// way than the one shown, or the write failed.
    fn send(&self, shown: &Shown, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        let State::Ready {
            session, bracketed, ..
        } = &shown.state
        else {
            return;
        };
        let sent = self.terminal.update(cx, |terminal, cx| {
            if run {
                terminal.run_command(session, *bracketed, &shown.text, cx)
            } else {
                terminal.insert_command(session, &shown.text, cx)
            }
        });
        match sent {
            Ok(Ok(true)) => {
                self.close(window, cx);
                self.focus_terminal(window, cx);
            }
            Ok(Err(e)) => {
                notify_error(t("commands.picker.notSent", "Command not sent"), &e, cx);
                cx.notify();
            }
            Ok(Ok(false)) | Err(_) => {
                cx.notify();
                // The warnings of the question no longer hold: ask with the ones that do.
                if let Some(fresh) = self.evaluate(&shown.command_id, window, cx)
                    && run
                    && matches!(fresh.state, State::Ready { asks: true, .. })
                {
                    self.confirm_run(fresh, window, cx);
                }
            }
        }
    }

    fn close(&self, window: &mut Window, cx: &mut App) {
        if let Some(id) = self.dialog {
            window.close_dialog_by_id(id, cx);
        }
    }

    /// Focuses the terminal when its tab is the one on screen.
    fn focus_terminal(&self, window: &mut Window, cx: &mut App) {
        let Some(terminal) = self.terminal.upgrade() else {
            return;
        };
        let workspace = Workspace::global(cx);
        let active = workspace.read(cx).active_view();
        if active.is_some_and(|view| view.entity_id() == terminal.entity_id()) {
            terminal.update(cx, |t, cx| t.take_focus(window, cx));
        }
    }

    fn edit(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.highlighted(cx) else {
            return;
        };
        self.close(window, cx);
        window.defer(cx, move |window, cx| super::edit_command(id, window, cx));
    }

    fn new_command(&self, window: &mut Window, cx: &mut Context<Self>) {
        let project = AppModel::global(cx)
            .read(cx)
            .host(&self.host_id)
            .and_then(|h| h.project_id.clone());
        self.close(window, cx);
        window.defer(cx, move |window, cx| {
            super::new_command(project, None, window, cx)
        });
    }

    /// Shows where the missing value goes: the environment, the project, or the global ones.
    fn open_variables(&self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let project_id = AppModel::global(cx)
            .read(cx)
            .host(&self.host_id)
            .and_then(|h| h.project_id.clone());
        let scope = match (project_id, self.environment_id(cx)) {
            (Some(project_id), Some(environment_id)) => VariableScope::Environment {
                project_id,
                environment_id,
            },
            (Some(project_id), None) => VariableScope::Project { project_id },
            (None, _) => VariableScope::Global,
        };
        self.close(window, cx);
        window.defer(cx, move |_, cx| {
            Workspace::global(cx).update(cx, |w, cx| w.open_variables(scope, name, cx));
        });
    }

    /// Shows the whole text, which the preview cuts, and runs exactly that text.
    fn confirm_run(&self, shown: Shown, window: &mut Window, cx: &mut Context<Self>) {
        let State::Ready {
            lines, empty, tabs, ..
        } = &shown.state
        else {
            return;
        };
        let host = self.host_name(cx);
        let title = if *lines == 1 {
            tf(
                "commands.run.single",
                "Run this command on {host}?",
                &[("host", &host)],
            )
        } else {
            tf(
                "commands.run.title",
                "{count, plural, one {Run # line on {host}?} other {Run # lines on {host}?}}",
                &[("count", &lines.to_string()), ("host", &host)],
            )
        };
        let mut warnings = Vec::new();
        if !empty.is_empty() {
            warnings.push(tf(
                "commands.run.empty",
                "{names} {count, plural, one {is empty} other {are empty}}.",
                &[
                    ("names", &name_list(empty)),
                    ("count", &empty.len().to_string()),
                ],
            ));
        }
        if *tabs {
            warnings.push(t(
                "commands.run.tabs",
                "This shell completes on Tab: what it runs can differ from this text.",
            ));
        }
        let environment = self.environment_name(cx);
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, CONFIRM_ROWS)
                .default_value(shown.text.clone())
        });
        let (cancel_focus, run_focus) = (cx.focus_handle(), cx.focus_handle());
        // `rm -rf {{dir}}/*` without its value is another command.
        let cautious = !empty.is_empty();
        let picker = cx.entity().downgrade();
        let shown = Rc::new(shown);
        let first = Cell::new(true);
        let id = Rc::new(Cell::new(None::<DialogId>));
        let dialog_id = id.clone();
        let opened = window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                let first = if cautious { &cancel_focus } else { &run_focus };
                first.focus(window, cx);
            }
            let run = {
                let (picker, shown, id) = (picker.clone(), shown.clone(), dialog_id.clone());
                move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                    if let Some(id) = id.take() {
                        window.close_dialog_by_id(id, cx);
                        let _ = picker.update(cx, |p, cx| p.send(&shown, true, window, cx));
                    }
                }
            };
            let cancel = |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                window.close_dialog(cx)
            };
            dialog
                .title(title.clone())
                .w(px(WIDTH))
                .on_enter(|_, _| false)
                .child(
                    v_flex()
                        .gap_3()
                        .when_some(environment.clone(), |col, name| {
                            col.child(div().text_sm().child(tf(
                                "commands.run.environment",
                                "Environment: {name}",
                                &[("name", &name)],
                            )))
                        })
                        .child(
                            div()
                                .id("command-run-text")
                                .test_support()
                                .w_full()
                                .font_family(mono_font(cx))
                                .child(
                                    Textarea::new(&text)
                                        .readonly(true)
                                        .aria_label(t("commands.picker.preview", "Text to send")),
                                ),
                        )
                        .when(!warnings.is_empty(), |col| {
                            let color = status_text(cx.theme().warning, cx);
                            col.child(
                                v_flex()
                                    .id("command-run-warnings")
                                    .test_support()
                                    .role(Role::Status)
                                    .aria_label(SharedString::from(warnings.join(" ")))
                                    .gap_1()
                                    .text_sm()
                                    .text_color(color)
                                    .children(warnings.iter().cloned()),
                            )
                        }),
                )
                .footer(
                    DialogButtons::new()
                        .child(
                            Button::new("command-run-cancel")
                                .track_focus(&cancel_focus)
                                .label(t("common.cancel", "Cancel"))
                                .on_click(cancel),
                        )
                        .child(
                            Button::new("command-run-confirm")
                                .primary()
                                .track_focus(&run_focus)
                                .label(t("commands.run.submit", "Run"))
                                .on_click(run),
                        ),
                )
        });
        id.set(Some(opened));
    }

    fn status(&self, state: &State, cx: &App) -> SharedString {
        let counted = |n: usize| n.to_string();
        match state {
            State::Connecting => tf(
                "commands.status.connecting",
                "Connecting to {host}. Wait for the prompt.",
                &[("host", &self.host_name(cx))],
            ),
            State::Ended => t(
                "commands.status.ended",
                "This terminal is not connected. Reopen it to insert or run a command.",
            ),
            State::Problem(Problem::EnvironmentDeleted) => t(
                "commands.status.environmentDeleted",
                "The environment of this terminal was deleted. Reopen the terminal to use commands with variables.",
            ),
            State::Problem(Problem::Secret(names)) => tf(
                "commands.status.secret",
                "{names} {count, plural, one {is a secret variable} other {are secret variables}}. It would show on screen and stay in the shell history. Edit the command: let the program ask for the value, or read it from a protected file on the host.",
                &[
                    ("names", &name_list(names)),
                    ("count", &counted(names.len())),
                ],
            ),
            State::Problem(Problem::Missing(names)) => tf(
                "commands.status.missing",
                "No value for {names} in {place}.",
                &[("names", &name_list(names)), ("place", &self.place(cx))],
            ),
            State::Problem(Problem::TooLong) => tf(
                "commands.status.tooLong",
                "With its values, the command is longer than {max} KiB.",
                &[("max", &counted(MAX_RESOLVED_BYTES / 1024))],
            ),
            State::Ready {
                lines,
                bracketed: false,
                ..
            } if *lines > 1 => tf(
                "commands.status.noInsert",
                "This shell runs each line as it arrives, so {count, plural, one {# line} other {# lines}} cannot be inserted without running. Use Run.",
                &[("count", &counted(*lines))],
            ),
            State::Ready { tabs: true, .. } => t(
                "commands.status.tabs",
                "This shell completes on Tab, which can change the text, so a command with tabs cannot be inserted. Run asks first.",
            ),
            State::Ready { empty, .. } if !empty.is_empty() => tf(
                "commands.status.empty",
                "{names} {count, plural, one {is empty} other {are empty}}. Run asks first.",
                &[
                    ("names", &name_list(empty)),
                    ("count", &counted(empty.len())),
                ],
            ),
            State::Ready {
                lines, asks: true, ..
            } => tf(
                "commands.status.lines",
                "{count, plural, one {# line} other {# lines}}. Run asks first.",
                &[("count", &counted(*lines))],
            ),
            State::Ready {
                uses_variables: false,
                ..
            } => t("commands.status.readyPlain", "Ready."),
            State::Ready { .. } => match self.environment_name(cx) {
                Some(name) => tf(
                    "commands.status.readyEnvironment",
                    "Ready. Values from {environment}.",
                    &[("environment", &name)],
                ),
                None => tf(
                    "commands.status.ready",
                    "Ready. Values from {project}.",
                    &[("project", &self.place(cx))],
                ),
            },
        }
    }

    /// The text the terminal would get, whether it can, and the actions.
    fn footer(
        &self,
        this: &WeakEntity<Self>,
        highlighted: Option<IndexPath>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let shown = highlighted
            .and_then(|path| self.row(path))
            .and_then(|row| self.evaluate(&row.id, window, cx));
        self.shown.replace(shown.clone());

        let action = |f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let this = this.clone();
            move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |p, cx| f(p, window, cx));
            }
        };
        let hints = window.viewport_size().width >= px(SMALL_WINDOW);
        let button = |id: &'static str, label: SharedString, shortcut: &'static str| {
            let hint = Keystroke::parse(shortcut).ok().filter(|_| hints);
            Button::new(id)
                .small()
                .accessibility_label(label.clone())
                .tooltip(format!("{label} ({})", keys(shortcut)))
                .label(label)
                .when_some(hint, |b, stroke| b.child(Kbd::new(stroke)))
        };
        let new = Button::new("command-new")
            .small()
            .icon(IconName::Plus)
            .label(t("commands.new", "New command"))
            .on_click(action(|p, window, cx| p.new_command(window, cx)));
        let footer = v_flex()
            .key_context(dialog_buttons::CONTEXT)
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border);
        let Some(shown) = shown else {
            return footer.child(h_flex().child(new)).into_any_element();
        };
        let missing = match &shown.state {
            State::Problem(Problem::Missing(names)) => names.first().cloned(),
            _ => None,
        };
        footer
            .child(self.preview(&shown.text, this, cx))
            .child(self.status_line(&shown, window, cx))
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex().gap_2().child(new).child(
                            Button::new("command-edit")
                                .small()
                                .label(t("commands.picker.edit", "Edit"))
                                .on_click(action(|p, window, cx| p.edit(window, cx))),
                        ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .when_some(missing, |row, name| {
                                let this = this.clone();
                                row.child(
                                    Button::new("command-variables")
                                        .small()
                                        .label(t("commands.picker.openVariables", "Open variables"))
                                        .on_click(move |_, window, cx| {
                                            let name = Some(name.clone());
                                            let _ = this.update(cx, |p, cx| {
                                                p.open_variables(name, window, cx)
                                            });
                                        }),
                                )
                            })
                            .child(
                                button(
                                    "command-insert",
                                    t("commands.picker.insert", "Insert"),
                                    "enter",
                                )
                                .primary()
                                .disabled(!shown.can_insert())
                                .on_click(action(
                                    |p, window, cx| {
                                        if let Some(id) = p.highlighted(cx) {
                                            p.insert(&id, window, cx);
                                        }
                                    },
                                )),
                            )
                            .child(
                                button(
                                    "command-run",
                                    t("commands.picker.run", "Run"),
                                    RUN_SHORTCUT,
                                )
                                .disabled(!shown.can_run())
                                .on_click(action(|p, window, cx| p.run(window, cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn preview(&self, text: &str, this: &WeakEntity<Self>, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let start = shortened(text);
        let (width, this) = (self.preview_width.clone(), this.clone());
        div()
            .id("command-preview")
            .test_support()
            .role(Role::Note)
            .aria_label(t("commands.picker.preview", "Text to send"))
            .aria_value(start.clone())
            .w_full()
            .p_2()
            .rounded(theme.radius)
            .bg(theme.muted)
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(rems(PREVIEW_LINE * PREVIEW_LINES as f32))
                    .text_size(rems(PREVIEW_FONT))
                    .line_height(rems(PREVIEW_LINE))
                    .font_family(mono_font(cx))
                    // A narrower preview can cut a line that fitted: Run then asks.
                    .on_prepaint(move |bounds, window, _| {
                        if width.replace(bounds.size.width) != bounds.size.width {
                            window.on_next_frame(move |_, cx| {
                                let _ = this.update(cx, |_, cx| cx.notify());
                            });
                        }
                    })
                    .child(div().w_full().line_clamp(PREVIEW_LINES).child(start)),
            )
    }

    fn status_line(&self, shown: &Shown, window: &Window, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let text = self.status(&shown.state, cx);
        let calm = match &shown.state {
            State::Connecting => true,
            State::Ready { empty, .. } => shown.can_insert() && empty.is_empty(),
            _ => false,
        };
        let color = if calm {
            theme.muted_foreground
        } else {
            status_text(theme.warning, cx)
        };
        div()
            .id("command-status")
            .test_support()
            .role(Role::Status)
            .aria_label(text.clone())
            .min_h(rems(STATUS_LINE * status_lines(window)))
            .text_sm()
            .text_color(color)
            .child(text)
    }

    fn empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        EmptyState::new(t("commands.none", "No commands yet"))
            .icon(IconName::SquareChevronRight)
            .description(tf(
                "commands.picker.emptyText",
                "Save the commands you retype on {host}. They are listed here and in the sidebar.",
                &[("host", &self.host_name(cx))],
            ))
            .child(
                Button::new("command-new")
                    .primary()
                    .label(t("commands.new", "New command"))
                    .on_click(cx.listener(|p, _, window, cx| p.new_command(window, cx))),
            )
            .into_any_element()
    }
}

/// The start of a text, enough to fill the preview.
fn shortened(text: &str) -> SharedString {
    let end = text
        .match_indices('\n')
        .nth(PREVIEW_LINES)
        .map(|(i, _)| i)
        .into_iter()
        .chain(text.char_indices().nth(PREVIEW_CHARS).map(|(i, _)| i))
        .min();
    match end {
        Some(end) => format!("{}…", &text[..end]).into(),
        None => text.to_owned().into(),
    }
}

/// The commands of the host's project, then those of Home, in the order of the tree. A host of
/// Home has one group, which needs no heading.
fn groups(model: &AppModel, host_id: &str) -> Vec<Group> {
    fn walk(
        model: &AppModel,
        project: Option<&str>,
        parent: Option<&str>,
        place: &str,
        rows: &mut Vec<Row>,
    ) {
        for node in model.children(project, parent) {
            match node {
                Node::Command(c) => rows.push(Row {
                    id: c.id.clone(),
                    name: c.name.clone().into(),
                    place: place.to_owned().into(),
                    line: first_line(&c.text),
                    keywords: std::iter::once(c.text.clone())
                        .chain(c.description.clone())
                        .map(Into::into)
                        .collect(),
                }),
                Node::Collection(c) => {
                    let place = if place.is_empty() {
                        c.name.clone()
                    } else {
                        format!("{place} / {}", c.name)
                    };
                    walk(model, project, Some(&c.id), &place, rows);
                }
                Node::Host(_) | Node::Request(_) => {}
            }
        }
    }
    let project = model
        .host(host_id)
        .and_then(|h| h.project_id.as_deref())
        .and_then(|id| model.project(id));
    let home = project.map(|_| t("common.home", "Home"));
    let scopes = project
        .map(|p| (Some(p.id.as_str()), Some(p.name.clone().into())))
        .into_iter()
        .chain([(None, home)]);
    scopes
        .filter_map(|(scope, label)| {
            let mut rows = Vec::new();
            walk(model, scope, None, "", &mut rows);
            (!rows.is_empty()).then_some(Group { label, rows })
        })
        .collect()
}

fn item(row: &Row) -> CommandItem {
    let label = if row.place.is_empty() {
        row.name.clone()
    } else {
        format!("{}, {}", row.name, row.place).into()
    };
    let (name, place, line) = (row.name.clone(), row.place.clone(), row.line.clone());
    CommandItem::new()
        .label(label)
        .keywords(row.keywords.iter().cloned())
        .child(move |_, cx| {
            let muted = cx.theme().muted_foreground;
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap_3()
                        .justify_between()
                        .child(div().min_w_0().truncate().child(name.clone()))
                        .child(
                            div()
                                .max_w_1_2()
                                .text_xs()
                                .text_color(muted)
                                .truncate()
                                .child(place.clone()),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .font_family(mono_font(cx))
                        .truncate()
                        .child(line.clone()),
                )
        })
}

/// The room kept for the status, so the buttons stay in place from a command to the next.
fn status_lines(window: &Window) -> f32 {
    if window.viewport_size().width < px(NARROW_WINDOW) {
        3.
    } else {
        2.
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = v_flex()
            .id("command-picker")
            .test_support()
            .key_context(PICKER_CONTEXT)
            .on_action(cx.listener(|p, _: &RunCommand, window, cx| p.run(window, cx)))
            .gap_2();
        if self.groups.is_empty() {
            self.shown.replace(None);
            return body.child(self.empty_state(cx));
        }
        let height = if window.viewport_size().height < px(SMALL_WINDOW) {
            rems(11. - STATUS_LINE * (status_lines(window) - 2.))
        } else {
            rems(18.75)
        };
        let (confirming, footing) = (cx.entity().downgrade(), cx.entity().downgrade());
        let mut list = Command::new(&self.list)
            .bordered(false)
            .max_h(height)
            .placeholder(t("commands.picker.search", "Search commands"))
            .aria_label(t("commands.picker.search", "Search commands"));
        for group in &self.groups {
            let mut shown = CommandGroup::new().items(group.rows.iter().map(item));
            if let Some(label) = &group.label {
                shown = shown.label(label.clone());
            }
            list = list.group(shown);
        }
        let list = list
            .empty(|list, _, cx| {
                div()
                    .p_4()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tf(
                        "commands.picker.noMatch",
                        "No command matches “{query}”.",
                        &[("query", &list.query(cx))],
                    ))
            })
            .on_confirm(move |path, window, cx| {
                let _ = confirming.update(cx, |p, cx| {
                    if let Some(id) = p.row(path).map(|r| r.id.clone()) {
                        p.insert(&id, window, cx);
                    }
                });
            })
            .footer(move |list, window, cx| {
                let highlighted = list.selected_index();
                match footing.upgrade() {
                    Some(picker) => {
                        picker.update(cx, |p, cx| p.footer(&footing, highlighted, window, cx))
                    }
                    None => div().into_any_element(),
                }
            });
        body.when_some(self.environment_name(cx), |body, name| {
            let label = tf(
                "commands.picker.environment",
                "Environment: {name}",
                &[("name", &name)],
            );
            body.child(
                h_flex()
                    .id("command-environment")
                    .role(Role::Label)
                    .aria_label(label)
                    .child(Tag::secondary().small().child(name)),
            )
        })
        .child(list)
    }
}
