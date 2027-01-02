use std::sync::Arc;
use std::time::Duration;

use carapace_core::commands;
use carapace_core::config::model::AuthMethod;
use carapace_core::config::validate::MAX_COMMAND_CHARS;
use carapace_core::config::{
    CommandInput, ConfigStore, EnvironmentKind, HostInput, SavedCommand, Variable, VariableKind,
    VariableScope,
};
use carapace_core::terminal::{CloseReason, TerminalEvent, TerminalManager};
use futures::channel::mpsc;
use gpui_kit::base::Root;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, IntoElement, KeyDownEvent, KeyUpEvent,
    Keystroke, Modifiers, MouseButton, Render, SharedString, TestAppContext, VisualTestContext,
    Window, point, px, size,
};

use super::editor;
use crate::backend::Backend;
use crate::model::AppModel;
use crate::shell::workspace::Workspace;
use crate::terminal::{Phase, TerminalView};

const LINES: &str = "docker compose pull\ndocker compose up -d\ndocker compose ps";

const OPEN: &str = if cfg!(target_os = "macos") {
    "cmd-shift-p"
} else {
    "ctrl-shift-p"
};
const RUN: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};
/// Select all, in the terminal.
const SELECT_OUTPUT: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-shift-a"
};
/// Select all, in a text field.
const SELECT_ALL: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-a"
};

struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<ConfigStore>,
    project: String,
    environment: String,
    terminal: Entity<TerminalView>,
    output: mpsc::UnboundedSender<TerminalEvent>,
}

fn variable(name: &str, kind: VariableKind, value: Option<&str>) -> Variable {
    Variable {
        name: name.into(),
        kind,
        value: value.map(Into::into),
    }
}

/// A terminal on a host of the project Shop, with its environment Dev. `saved`: the commands of
/// the project, as (name, text).
fn open<'a>(
    saved: &[(&str, &str)],
    cx: &'a mut TestAppContext,
) -> (Fixture, &'a mut VisualTestContext) {
    open_sized(saved, 800., 700., cx)
}

fn open_sized<'a>(
    saved: &[(&str, &str)],
    width: f32,
    height: f32,
    cx: &'a mut TestAppContext,
) -> (Fixture, &'a mut VisualTestContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
    let store = backend.store.clone();
    let project = store.create_project("Shop").unwrap().id;
    let environment = store
        .create_environment(&project, "Dev", EnvironmentKind::Development)
        .unwrap()
        .id;
    store
        .set_variables(
            &VariableScope::Project {
                project_id: project.clone(),
            },
            &[
                variable("service", VariableKind::Plain, Some("app")),
                variable("token", VariableKind::Secret, None),
            ],
        )
        .unwrap();
    store
        .set_variables(
            &VariableScope::Environment {
                project_id: project.clone(),
                environment_id: environment.clone(),
            },
            &[variable("service", VariableKind::Plain, Some("app-dev"))],
        )
        .unwrap();
    let host = store
        .create_host(
            Some(&project),
            None,
            &HostInput {
                name: "web".into(),
                hostname: "web.test".into(),
                port: "22".into(),
                username: "deploy".into(),
                auth: AuthMethod::Agent,
                jump_host_id: None,
            },
        )
        .unwrap()
        .id;
    for (name, text) in saved {
        save(&store, Some(&project), name, text);
    }
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        cx.set_global(backend);
        crate::settings::init(cx);
        crate::theme::init(cx);
        crate::model::init(cx);
        crate::connect::init(cx);
        crate::shell::init(cx);
        crate::terminal::init(cx);
        crate::commands::init(cx);
    });
    let terminals = Arc::new(TerminalManager::default());
    let terminal = cx.new(|cx| TerminalView::new(host, 1, terminals, cx));
    let content = terminal.clone();
    let window: AnyWindowHandle = cx
        .open_window(size(px(width), px(height)), |window, cx| {
            Root::new(content, window, cx)
        })
        .into();
    let (output, rx) = mpsc::unbounded();
    let cx = VisualTestContext::from_window(window, cx).into_mut();
    cx.update(|window, cx| {
        let tab = terminal.clone();
        Workspace::global(cx).update(cx, |w, cx| w.open("t1", |_| tab, cx));
        terminal.update(cx, |t, cx| {
            t.open_for_test("s1", rx, cx);
            t.take_focus(window, cx);
        });
    });
    let (known, model_project) = (saved.len(), project.clone());
    wait(cx, |cx| {
        cx.read(|cx| {
            let model = AppModel::global(cx).read(cx);
            model.project(&model_project).is_some()
                && model
                    .config
                    .as_ref()
                    .is_some_and(|c| c.nodes.iter().filter_map(|n| n.as_command()).count() == known)
        })
    });
    let fixture = Fixture {
        _dir: dir,
        store,
        project,
        environment,
        terminal,
        output,
    };
    (fixture, cx)
}

fn save(store: &ConfigStore, project: Option<&str>, name: &str, text: &str) -> String {
    commands::create(
        store,
        project,
        None,
        &CommandInput {
            name: name.into(),
            text: text.into(),
            description: None,
        },
    )
    .unwrap()
    .id
}

fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
    for _ in 0..500 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out");
}

/// What the app does after each write of its own.
fn reload(cx: &mut VisualTestContext) {
    cx.update(|_, cx| AppModel::global(cx).update(cx, |m, cx| m.reload(cx)));
}

fn press(key: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.press(key, cx));
    draw(cx);
}

/// A key down without its release; `held` for the repeats of a held key.
fn hold(key: &'static str, held: bool, cx: &mut VisualTestContext) {
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held: held,
        prefer_character_input: false,
    });
    draw(cx);
}

fn release(key: &'static str, cx: &mut VisualTestContext) {
    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse(key).unwrap(),
    });
    draw(cx);
}

fn click(id: &'static str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.click(id, cx));
    draw(cx);
}

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
    }
    cx.run_until_parked();
}

fn shown(id: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.try_find(id).is_some())
}

/// What a screen reader says of the status line.
fn status(cx: &mut VisualTestContext) -> String {
    cx.update(|window, _| {
        window
            .find("command-status")
            .label()
            .unwrap_or_default()
            .to_string()
    })
}

fn preview(cx: &mut VisualTestContext) -> String {
    cx.update(|window, _| {
        window
            .find("command-preview")
            .value()
            .unwrap_or_default()
            .to_string()
    })
}

fn dialogs(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

impl Fixture {
    fn sent(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.terminal.update(cx, |t, _| t.take_sent())
    }

    fn output(&self, bytes: &[u8], cx: &mut VisualTestContext) {
        let data = data_encoding::BASE64.encode(bytes);
        self.output
            .unbounded_send(TerminalEvent::Data { data })
            .unwrap();
        draw(cx);
    }

    fn bracketed(&self, cx: &mut VisualTestContext) {
        self.output(b"\x1b[?2004h", cx);
    }

    fn set(&self, phase: Phase, environment: Option<&str>, cx: &mut VisualTestContext) {
        self.terminal.update(cx, |t, cx| {
            t.set_for_test(phase, environment.map(Into::into));
            cx.notify();
        });
        draw(cx);
    }

    fn open_picker(&self, cx: &mut VisualTestContext) {
        press(OPEN, cx);
        assert!(shown("command-picker", cx));
    }

    /// Whether a key typed now goes to the shell.
    fn terminal_has_keys(&self, cx: &mut VisualTestContext) -> bool {
        press("up", cx);
        self.sent(cx) == ["\x1b[A"]
    }
}

#[gpui_kit::test]
fn the_shortcut_is_for_the_app_and_ctrl_p_for_the_shell(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "journalctl -u {{service}} -f")], cx);
    press("ctrl-p", cx);
    assert_eq!(f.sent(cx), ["\x10"]);
    assert!(!dialogs(cx));
    f.open_picker(cx);
    assert!(f.sent(cx).is_empty());
}

#[gpui_kit::test]
fn insert_leaves_the_line_to_the_user_and_run_ends_it(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "journalctl -u {{service}} -f")], cx);
    f.open_picker(cx);
    assert_eq!(preview(cx), "journalctl -u app -f");
    assert_eq!(status(cx), "Ready. Values from Shop.");
    press("enter", cx);
    assert_eq!(f.sent(cx), ["journalctl -u app -f"]);
    assert!(!dialogs(cx));
    assert!(f.terminal_has_keys(cx));

    f.open_picker(cx);
    press(RUN, cx);
    assert_eq!(f.sent(cx), ["journalctl -u app -f\r"]);
    assert!(!dialogs(cx) && f.terminal_has_keys(cx));

    f.bracketed(cx);
    f.open_picker(cx);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["\x1b[200~journalctl -u app -f\x1b[201~"]);
    f.open_picker(cx);
    click("command-run", cx);
    assert_eq!(f.sent(cx), ["\x1b[200~journalctl -u app -f\x1b[201~\r"]);
}

#[gpui_kit::test]
fn several_lines_are_confirmed_and_only_inserted_as_a_block(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Redeploy", LINES)], cx);
    f.open_picker(cx);
    assert!(
        status(cx).contains("3 lines cannot be inserted"),
        "{}",
        status(cx)
    );
    press("enter", cx);
    assert!(f.sent(cx).is_empty() && shown("command-picker", cx));
    press(RUN, cx);
    assert!(f.sent(cx).is_empty() && shown("command-run-confirm", cx));
    press("enter", cx);
    assert_eq!(
        f.sent(cx),
        ["docker compose pull\rdocker compose up -d\rdocker compose ps\r"]
    );
    assert!(!dialogs(cx) && f.terminal_has_keys(cx));

    f.bracketed(cx);
    f.open_picker(cx);
    assert_eq!(status(cx), "3 lines. Run asks first.");
    press("enter", cx);
    let block = "\x1b[200~docker compose pull\rdocker compose up -d\rdocker compose ps\x1b[201~";
    assert_eq!(f.sent(cx), [block]);
    f.open_picker(cx);
    press(RUN, cx);
    click("command-run-confirm", cx);
    assert_eq!(f.sent(cx), [format!("{block}\r")]);
}

#[gpui_kit::test]
fn cancel_goes_back_to_the_commands(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Redeploy", LINES)], cx);
    f.open_picker(cx);
    press(RUN, cx);
    press("escape", cx);
    assert!(shown("command-picker", cx) && !shown("command-run-confirm", cx));
    press(RUN, cx);
    click("command-run-cancel", cx);
    assert!(shown("command-picker", cx) && !shown("command-run-confirm", cx));
    press("escape", cx);
    assert!(!dialogs(cx) && f.terminal_has_keys(cx));
}

#[gpui_kit::test]
fn a_line_the_preview_cuts_is_confirmed(cx: &mut TestAppContext) {
    let long = format!("echo {}", "word ".repeat(80));
    let (f, cx) = open(&[("Long", &long)], cx);
    f.open_picker(cx);
    assert_eq!(status(cx), "1 line. Run asks first.");
    press(RUN, cx);
    assert!(f.sent(cx).is_empty() && shown("command-run-confirm", cx));
}

#[gpui_kit::test]
fn a_tab_is_only_inserted_where_the_shell_does_not_complete(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Table", "printf 'a\tb'")], cx);
    f.open_picker(cx);
    assert!(status(cx).contains("completes on Tab"), "{}", status(cx));
    press("enter", cx);
    assert!(f.sent(cx).is_empty() && shown("command-picker", cx));
    press(RUN, cx);
    assert!(shown("command-run-warnings", cx));
    press("enter", cx);
    assert_eq!(f.sent(cx), ["printf 'a\tb'\r"]);

    f.bracketed(cx);
    f.open_picker(cx);
    assert_eq!(status(cx), "Ready.");
    press("enter", cx);
    assert_eq!(f.sent(cx), ["\x1b[200~printf 'a\tb'\x1b[201~"]);
}

#[gpui_kit::test]
fn an_empty_value_is_told_before_running(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Clean", "rm -rf {{dir}}/*")], cx);
    f.store
        .set_variables(
            &VariableScope::Global,
            &[variable("dir", VariableKind::Plain, Some(""))],
        )
        .unwrap();
    reload(cx);
    wait(cx, |cx| {
        cx.read(|cx| {
            let model = AppModel::global(cx).read(cx);
            model
                .config
                .as_ref()
                .is_some_and(|c| !c.variables.is_empty())
        })
    });
    f.open_picker(cx);
    assert_eq!(status(cx), "dir is empty. Run asks first.");
    press(RUN, cx);
    assert!(f.sent(cx).is_empty());
    let warning = cx.update(|window, _| {
        window
            .find("command-run-warnings")
            .label()
            .unwrap_or_default()
            .to_string()
    });
    assert_eq!(warning, "dir is empty.");
    press("enter", cx);
    assert!(f.sent(cx).is_empty(), "the question opens on Cancel");
    assert!(shown("command-picker", cx) && !shown("command-run-confirm", cx));
    press(RUN, cx);
    press("tab", cx);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["rm -rf /*\r"]);
    f.open_picker(cx);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["rm -rf /*"]);
}

#[gpui_kit::test]
fn each_reason_disables_the_keys_and_is_told(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "journalctl -u {{service}} -f")], cx);
    let dev = f.environment.clone();
    f.open_picker(cx);
    let open = Phase::Open("s1".into());
    f.set(open.clone(), Some(&dev), cx);
    assert_eq!(status(cx), "Ready. Values from Dev.");
    assert_eq!(preview(cx), "journalctl -u app-dev -f");
    for (phase, environment, expected) in [
        (
            Phase::Connecting,
            Some(dev.as_str()),
            "Connecting to web. Wait for the prompt.",
        ),
        (
            Phase::Ended(CloseReason::ConnectionLost),
            Some(dev.as_str()),
            "This terminal is not connected. Reopen it to insert or run a command.",
        ),
        (
            open.clone(),
            Some("gone"),
            "The environment of this terminal was deleted. Reopen the terminal to use commands with variables.",
        ),
    ] {
        f.set(phase, environment, cx);
        assert_eq!(status(cx), expected);
        press("enter", cx);
        press(RUN, cx);
        click("command-insert", cx);
        click("command-run", cx);
        assert!(f.sent(cx).is_empty() && shown("command-picker", cx));
        assert!(!shown("command-run-confirm", cx));
    }
    f.set(open, None, cx);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["journalctl -u app -f"]);
}

#[gpui_kit::test]
fn a_command_without_its_values_shows_the_text_as_saved(cx: &mut TestAppContext) {
    let long = "x".repeat(4000);
    let (f, cx) = open(
        &[
            ("Missing", "ping {{target}}"),
            ("Plain", "uptime"),
            ("Too long", &"{{big}}".repeat(17)),
        ],
        cx,
    );
    f.store
        .set_variables(
            &VariableScope::Global,
            &[variable("big", VariableKind::Plain, Some(&long))],
        )
        .unwrap();
    reload(cx);
    f.open_picker(cx);
    assert_eq!(preview(cx), "ping {{target}}");
    assert_eq!(status(cx), "No value for target in Shop.");
    press("enter", cx);
    press(RUN, cx);
    assert!(f.sent(cx).is_empty() && shown("command-variables", cx));
    press("down", cx);
    assert_eq!(status(cx), "Ready.");
    press("enter", cx);
    assert_eq!(f.sent(cx), ["uptime"]);
    f.open_picker(cx);
    press("up", cx);
    wait(cx, |cx| {
        draw(cx);
        status(cx).contains("longer than 64")
    });
    press(RUN, cx);
    assert!(f.sent(cx).is_empty());
}

#[gpui_kit::test]
fn a_variable_made_secret_after_the_save_blocks_the_command(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "echo {{service}}")], cx);
    f.open_picker(cx);
    assert!(status(cx).starts_with("Ready."));
    f.store
        .set_variables(
            &VariableScope::Project {
                project_id: f.project.clone(),
            },
            &[variable("service", VariableKind::Secret, None)],
        )
        .unwrap();
    reload(cx);
    wait(cx, |cx| {
        draw(cx);
        status(cx).starts_with("service is a secret variable.")
    });
    assert_eq!(preview(cx), "echo {{service}}");
    press("enter", cx);
    press(RUN, cx);
    assert!(f.sent(cx).is_empty() && shown("command-picker", cx));
}

/// The key acts on what the screen showed, not on what changed since.
#[gpui_kit::test]
fn what_is_not_on_screen_is_not_sent(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "echo {{service}}")], cx);
    f.open_picker(cx);
    assert_eq!(preview(cx), "echo app");
    let dev = f.environment.clone();
    cx.update(|window, cx| {
        f.terminal.update(cx, |t, _| {
            t.set_for_test(Phase::Open("s1".into()), Some(dev))
        });
        window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
    });
    draw(cx);
    assert!(f.sent(cx).is_empty() && shown("command-picker", cx));
    assert_eq!(preview(cx), "echo app-dev");
    release("enter", cx);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["echo app-dev"]);
}

/// A terminal reopened meanwhile has another shell, which was not asked about.
#[gpui_kit::test]
fn another_shell_is_asked_about_again(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Redeploy", LINES)], cx);
    f.open_picker(cx);
    press(RUN, cx);
    f.set(Phase::Open("s2".into()), None, cx);
    press("enter", cx);
    assert!(f.sent(cx).is_empty() && shown("command-run-confirm", cx));
    press("enter", cx);
    assert_eq!(f.sent(cx).len(), 1);

    f.open_picker(cx);
    press(RUN, cx);
    f.set(Phase::Ended(CloseReason::Exited), None, cx);
    press("enter", cx);
    assert!(f.sent(cx).is_empty() && !shown("command-run-confirm", cx));
    assert!(status(cx).contains("not connected"), "{}", status(cx));
}

/// A program can turn bracketed paste off under the question: each tab would then complete.
#[gpui_kit::test]
fn a_shell_that_reads_otherwise_is_asked_about_again(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Table", "printf 'a\tb'\nuptime")], cx);
    f.bracketed(cx);
    f.open_picker(cx);
    press(RUN, cx);
    assert!(shown("command-run-confirm", cx) && !shown("command-run-warnings", cx));
    f.output(b"\x1b[?2004l", cx);
    press("enter", cx);
    assert!(f.sent(cx).is_empty());
    assert!(shown("command-run-confirm", cx) && shown("command-run-warnings", cx));
    press("enter", cx);
    assert_eq!(f.sent(cx), ["printf 'a\tb'\ruptime\r"]);
}

#[gpui_kit::test]
fn a_write_that_fails_keeps_the_picker_open(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("One", "uptime")], cx);
    f.open_picker(cx);
    f.terminal.update(cx, |t, _| t.refuse_writes_for_test(true));
    for key in ["enter", RUN] {
        press(key, cx);
        assert!(shown("command-picker", cx), "{key}");
    }
    let notes = cx.update(|window, cx| window.notifications(cx).len());
    assert!(notes > 0, "the failure is told");
    f.terminal
        .update(cx, |t, _| t.refuse_writes_for_test(false));
    press("enter", cx);
    assert_eq!(f.sent(cx), ["uptime"]);
    assert!(!dialogs(cx));
}

/// The tab on screen can change under the picker: the text goes to the terminal it was opened
/// for, which does not take the keys from the other tab.
#[gpui_kit::test]
fn the_terminal_that_opened_the_picker_is_the_target(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "uptime")], cx);
    let host = f.terminal.read_with(cx, |t, _| t.host_id().to_owned());
    f.open_picker(cx);
    let other = cx.update(|window, cx| {
        let terminals = Arc::new(TerminalManager::default());
        let other = cx.new(|cx| TerminalView::new(host, 2, terminals, cx));
        let tab = other.clone();
        Workspace::global(cx).update(cx, |w, cx| w.open("t2", |_| tab, cx));
        let (_, rx) = mpsc::unbounded();
        other.update(cx, |t, cx| t.open_for_test("s2", rx, cx));
        window.render_frame(cx);
        other
    });
    press(RUN, cx);
    assert_eq!(f.sent(cx), ["uptime\r"]);
    assert!(other.update(cx, |t, _| t.take_sent()).is_empty());
}

#[gpui_kit::test]
fn a_held_enter_acts_once(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("One", "uptime"), ("Redeploy", LINES)], cx);
    f.open_picker(cx);
    hold(RUN, false, cx);
    for _ in 0..3 {
        hold(RUN, true, cx);
        hold("enter", true, cx);
    }
    assert_eq!(f.sent(cx), ["uptime\r"]);
    release("enter", cx);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["\r"]);

    // The press that opens the confirmation does not answer it.
    f.open_picker(cx);
    press("down", cx);
    hold(RUN, false, cx);
    assert!(shown("command-run-confirm", cx));
    hold(RUN, true, cx);
    hold("enter", true, cx);
    release("enter", cx);
    assert!(f.sent(cx).is_empty() && shown("command-run-confirm", cx));
    hold("enter", false, cx);
    hold("enter", true, cx);
    release("enter", cx);
    assert_eq!(f.sent(cx).len(), 1);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["\r"]);
}

#[gpui_kit::test]
fn escape_clears_the_search_then_closes(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "journalctl -f"), ("Load", "uptime")], cx);
    f.open_picker(cx);
    cx.update(|window, cx| window.input("uptime", cx));
    draw(cx);
    assert_eq!(preview(cx), "uptime", "found by its text");
    press("escape", cx);
    assert!(shown("command-picker", cx));
    press("escape", cx);
    assert!(!dialogs(cx) && f.terminal_has_keys(cx));

    f.open_picker(cx);
    cx.update(|window, cx| window.input("nothing like it", cx));
    draw(cx);
    assert!(!shown("command-preview", cx) && shown("command-new", cx));
    press("enter", cx);
    press(RUN, cx);
    assert!(f.sent(cx).is_empty() && shown("command-picker", cx));
}

#[gpui_kit::test]
fn tab_goes_from_the_search_to_the_buttons(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "uptime")], cx);
    f.open_picker(cx);
    // New command, Edit, Insert, Run.
    for _ in 0..4 {
        press("tab", cx);
    }
    press("enter", cx);
    assert_eq!(f.sent(cx), ["uptime\r"]);
}

#[gpui_kit::test]
fn the_commands_of_the_project_come_before_those_of_home(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Zeta", "echo project")], cx);
    save(&f.store, None, "Alpha", "echo home");
    reload(cx);
    wait(cx, |cx| {
        cx.read(|cx| {
            let model = AppModel::global(cx).read(cx);
            model.children(None, None).count() == 1
        })
    });
    f.open_picker(cx);
    assert_eq!(preview(cx), "echo project");
    press("down", cx);
    assert_eq!(preview(cx), "echo home");
    reload(cx);
}

#[gpui_kit::test]
fn a_change_keeps_the_same_command_highlighted(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Beta", "echo beta")], cx);
    f.open_picker(cx);
    assert_eq!(preview(cx), "echo beta");
    save(&f.store, Some(&f.project), "Alpha", "echo alpha");
    reload(cx);
    wait(cx, |cx| {
        cx.read(|cx| {
            let config = AppModel::global(cx).read(cx).config.clone().unwrap();
            config.nodes.iter().filter_map(|n| n.as_command()).count() == 2
        })
    });
    draw(cx);
    draw(cx);
    assert_eq!(preview(cx), "echo beta");
}

#[gpui_kit::test]
fn without_commands_enter_writes_the_first_one(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    f.open_picker(cx);
    assert!(!shown("command-preview", cx));
    press("enter", cx);
    assert!(shown("command-name", cx) && !shown("command-picker", cx));
}

/// Tab to the close button of `layer`: `dialog-0`, or `dialog-1` for a dialog over it.
fn tab_to_close(layer: &'static str, cx: &mut VisualTestContext) {
    for _ in 0..8 {
        press("tab", cx);
        if cx.update(|window, _| window.within(layer).find("close").focused()) == Some(true) {
            return;
        }
    }
    panic!("Tab does not reach it");
}

#[gpui_kit::test]
fn without_commands_enter_on_the_close_button_closes(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    f.open_picker(cx);
    tab_to_close("dialog-0", cx);
    press("enter", cx);
    assert!(!dialogs(cx) && f.terminal_has_keys(cx));
}

#[gpui_kit::test]
fn enter_on_the_close_button_runs_nothing(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Redeploy", LINES)], cx);
    f.open_picker(cx);
    press(RUN, cx);
    assert!(shown("command-run-confirm", cx));
    tab_to_close("dialog-1", cx);
    press("enter", cx);
    assert!(shown("command-picker", cx) && !shown("command-run-confirm", cx));
    tab_to_close("dialog-0", cx);
    press("enter", cx);
    assert!(!dialogs(cx) && f.sent(cx).is_empty());
}

#[gpui_kit::test]
fn a_missing_value_opens_the_variables_it_is_read_from(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Ping", "ping {{target}}")], cx);
    let dev = f.environment.clone();
    for (environment, scope) in [
        (
            None,
            VariableScope::Project {
                project_id: f.project.clone(),
            },
        ),
        (
            Some(dev.as_str()),
            VariableScope::Environment {
                project_id: f.project.clone(),
                environment_id: dev.clone(),
            },
        ),
    ] {
        f.open_picker(cx);
        f.set(Phase::Open("s1".into()), environment, cx);
        click("command-variables", cx);
        assert!(!dialogs(cx));
        let asked = cx.update(|window, cx| {
            f.terminal.update(cx, |t, cx| t.take_focus(window, cx));
            Workspace::global(cx).update(cx, |w, _| w.take_variables())
        });
        assert_eq!(asked, Some((scope, Some("target".to_owned()))));
    }
}

/// From the menu, where the focus is on the item chosen, and Enter may still be down.
#[gpui_kit::test]
fn the_menu_opens_the_commands_and_gives_the_focus_back(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "uptime")], cx);
    let menu = |cx: &mut VisualTestContext| {
        let at = point(px(300.), px(300.));
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        draw(cx);
    };
    menu(cx);
    cx.update(|window, _| assert!(window.try_find_by_label("Save as command…").is_some()));
    let item = cx.update(|window, _| window.find_by_label("Insert command…").bounds().center());
    cx.simulate_click(item, Modifiers::default());
    draw(cx);
    assert!(shown("command-picker", cx));
    press("escape", cx);
    assert!(!dialogs(cx) && f.terminal_has_keys(cx));

    menu(cx);
    // Copy is disabled and skipped: Paste, Select all, Find, Insert command.
    for _ in 0..4 {
        press("down", cx);
    }
    hold("enter", false, cx);
    hold("enter", true, cx);
    hold("enter", true, cx);
    assert!(f.sent(cx).is_empty() && shown("command-picker", cx));
    release("enter", cx);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["uptime"]);
}

#[gpui_kit::test]
fn the_selection_becomes_the_text_of_a_command(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    f.output(b"df -h /srv\r\n", cx);
    press(SELECT_OUTPUT, cx);
    cx.dispatch_action(crate::terminal::SaveAsCommand);
    draw(cx);
    typed("Disk", cx);
    press("enter", cx);
    wait(cx, |cx| !dialogs(cx));
    assert_eq!(saved(&f), [("Disk".into(), "df -h /srv".into(), None)]);
}

#[gpui_kit::test]
fn a_copy_opens_under_a_free_name_and_delete_asks(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "uptime")], cx);
    let id = save(&f.store, Some(&f.project), "Disk", "df -h");
    reload(cx);
    wait(cx, |cx| cx.read(|cx| super::find(&id, cx).is_some()));
    cx.update(|window, cx| super::duplicate_command(id.clone(), window, cx));
    wait(cx, |cx| {
        draw(cx);
        shown("command-text", cx)
    });
    press("escape", cx);
    assert!(!dialogs(cx));
    let names: Vec<_> = saved(&f).into_iter().map(|(name, ..)| name).collect();
    assert_eq!(names, ["Log", "Disk", "Disk copy"]);

    cx.update(|window, cx| super::delete_command(id.clone(), window, cx));
    draw(cx);
    press("escape", cx);
    assert!(!dialogs(cx));
    assert_eq!(saved(&f).len(), 3);
    cx.update(|window, cx| super::delete_command(id.clone(), window, cx));
    draw(cx);
    press("enter", cx);
    assert!(!dialogs(cx));
    assert_eq!(saved(&f).len(), 3, "the question opens on Cancel");
    cx.update(|window, cx| super::delete_command(id.clone(), window, cx));
    draw(cx);
    click("ok", cx);
    wait(cx, |_| saved(&f).len() == 2);
}

#[test]
fn the_search_reads_the_name_the_text_and_the_description() {
    let command = SavedCommand {
        id: "c".into(),
        name: "Follow LOG".into(),
        project_id: None,
        parent_id: None,
        text: "journalctl -u App -f".into(),
        description: Some("On call".into()),
    };
    for query in ["", "log", "-u app", "on call"] {
        assert!(super::matches(&command, query), "{query}");
    }
    assert!(!super::matches(&command, "nginx"));
    assert_eq!(super::first_line("df -h"), "df -h");
    assert_eq!(super::first_line("a\nb"), "a (+1 line)");
    assert_eq!(super::first_line("a\nb\nc"), "a (+2 lines)");
}

#[gpui_kit::test]
fn a_card_shows_the_first_line_and_opens_the_editor(cx: &mut TestAppContext) {
    struct Card(SavedCommand);
    impl Render for Card {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::ui::CommandCard::new(&self.0)
        }
    }

    let (f, cx) = open(&[("Redeploy", LINES)], cx);
    let config = f.store.snapshot().unwrap();
    let command = config.nodes.iter().find_map(|n| n.as_command()).unwrap();
    let id = format!("command-card-{}", command.id);
    let card = command.clone();
    let window: AnyWindowHandle = cx
        .open_window(size(px(400.), px(600.)), |window, cx| {
            let view = cx.new(|_| Card(card));
            Root::new(view, window, cx)
        })
        .into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let card = window.find(SharedString::from(id.clone()));
        assert_eq!(
            card.label().unwrap_or_default().to_string(),
            "Redeploy, docker compose pull (+2 lines)"
        );
        window.click(SharedString::from(id.clone()), cx);
        window.render_frame(cx);
        assert!(window.try_find("command-text").is_some());
    })
    .unwrap();
}

/// The smallest window of the app.
#[gpui_kit::test]
fn the_buttons_stay_in_a_small_window(cx: &mut TestAppContext) {
    let saved: Vec<(String, String)> = (0..30)
        .map(|i| (format!("Command {i}"), format!("{LINES}\necho {i}")))
        .collect();
    let saved: Vec<(&str, &str)> = saved
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    let (f, cx) = open_sized(&saved, 480., 480., cx);
    f.open_picker(cx);
    cx.update(|window, _| {
        for id in [
            "command-insert",
            "command-run",
            "command-new",
            "command-edit",
        ] {
            let bounds = window.find(id).bounds();
            assert!(
                bounds.bottom() <= px(480.)
                    && bounds.right() <= px(480.)
                    && bounds.left() >= px(0.),
                "{id}: {bounds:?}"
            );
        }
    });
}

fn typed(text: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.input(text, cx));
    draw(cx);
}

fn saved(f: &Fixture) -> Vec<(String, String, Option<String>)> {
    f.store
        .snapshot()
        .unwrap()
        .nodes
        .iter()
        .filter_map(|n| n.as_command())
        .map(|c| (c.name.clone(), c.text.clone(), c.description.clone()))
        .collect()
}

fn new_command(f: &Fixture, text: &str, cx: &mut VisualTestContext) {
    let (project, text) = (f.project.clone(), text.to_owned());
    cx.update(|window, cx| super::new_command_with(Some(project), text, window, cx));
    draw(cx);
    assert!(shown("command-text", cx));
}

#[gpui_kit::test]
fn tab_leaves_the_text_and_ctrl_enter_saves(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    new_command(&f, "", cx);
    typed("Log", cx);
    press("tab", cx);
    typed("journalctl", cx);
    press("enter", cx);
    typed("uptime", cx);
    press("tab", cx);
    typed("Follows", cx);
    press("shift-tab", cx);
    typed("\u{20}-f", cx);
    press(RUN, cx);
    wait(cx, |cx| !dialogs(cx));
    let commands = saved(&f);
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].0, "Log");
    assert!(
        commands[0].1.contains("-f") && commands[0].1.lines().count() == 2,
        "{:?}",
        commands[0].1
    );
    assert!(!commands[0].1.contains('\t'));
    assert_eq!(commands[0].2.as_deref(), Some("Follows"));
}

#[gpui_kit::test]
fn closing_with_changes_asks(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "uptime")], cx);
    let id = f
        .store
        .snapshot()
        .unwrap()
        .nodes
        .iter()
        .find_map(|n| n.as_command())
        .unwrap()
        .id
        .clone();
    let edit = |cx: &mut VisualTestContext| {
        let id = id.clone();
        cx.update(|window, cx| super::edit_command(id, window, cx));
        draw(cx);
    };
    edit(cx);
    press("escape", cx);
    assert!(!dialogs(cx), "nothing to lose");

    edit(cx);
    typed(" -p", cx);
    press("escape", cx);
    assert!(shown("command-text", cx));
    // Escape keeps editing, and so does Enter: the question opens on "Keep editing".
    for key in ["escape", "enter"] {
        press(key, cx);
        assert!(shown("command-text", cx) && !shown("ok", cx), "{key}");
        press("escape", cx);
        assert!(shown("ok", cx));
    }
    press("tab", cx);
    press("enter", cx);
    wait(cx, |cx| !dialogs(cx));
    assert_eq!(saved(&f)[0].1, "uptime");
}

#[gpui_kit::test]
fn a_selection_that_is_too_long_is_told_when_the_editor_opens(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    let long = "a".repeat(MAX_COMMAND_CHARS + 1);
    let form =
        cx.update(|window, cx| editor::open_new(Some(f.project.clone()), None, long, window, cx));
    draw(cx);
    let error = |cx: &mut VisualTestContext| {
        form.read_with(cx, |f, _| f.errors_for_tests()[1].clone())
            .unwrap_or_default()
    };
    assert!(error(cx).contains("longer than 8192"), "{}", error(cx));
    press("tab", cx);
    typed("b", cx);
    assert!(error(cx).contains("longer than 8192"), "{}", error(cx));
    press(SELECT_ALL, cx);
    typed("uptime", cx);
    assert_eq!(error(cx), "");
}

#[gpui_kit::test]
fn enter_on_cancel_does_not_save(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    new_command(&f, "uptime", cx);
    typed("Log", cx);
    // Command, Description, Location, Cancel.
    for _ in 0..4 {
        press("tab", cx);
    }
    press("enter", cx);
    assert!(shown("ok", cx), "asks about the unsaved name");
    press("enter", cx);
    assert!(shown("command-text", cx) && !shown("ok", cx));
    assert!(saved(&f).is_empty());
}

/// The repeats of the keys that saved would run the line waiting in the terminal.
#[gpui_kit::test]
fn a_held_save_does_not_reach_the_terminal_behind(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    new_command(&f, "uptime", cx);
    typed("Log", cx);
    hold(RUN, false, cx);
    hold(RUN, true, cx);
    wait(cx, |cx| !dialogs(cx));
    cx.executor().advance_clock(Duration::from_millis(300));
    for _ in 0..2 {
        hold(RUN, true, cx);
        hold("enter", true, cx);
    }
    assert!(f.sent(cx).is_empty());
    release("enter", cx);
    press("enter", cx);
    assert_eq!(f.sent(cx), ["\r"]);
    assert_eq!(saved(&f).len(), 1);
}

#[gpui_kit::test]
fn a_secret_is_refused_while_typing(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    let form = cx.update(|window, cx| {
        editor::open_new(
            Some(f.project.clone()),
            None,
            "curl {{token}}".into(),
            window,
            cx,
        )
    });
    draw(cx);
    let [_, text, ..] = form.read_with(cx, |f, _| f.errors_for_tests());
    assert!(text.unwrap().starts_with("token is a secret variable."));
    form.update(cx, |f, cx| f.save(cx));
    draw(cx);
    let [name, ..] = form.read_with(cx, |f, _| f.errors_for_tests());
    assert!(name.is_some(), "the name is required too");
    assert!(saved(&f).is_empty());
}

#[gpui_kit::test]
fn what_stays_text_is_told_without_blocking(cx: &mut TestAppContext) {
    let (f, cx) = open(&[], cx);
    let notes = |text: &str, cx: &mut VisualTestContext| {
        let form = cx.update(|window, cx| {
            editor::open_new(Some(f.project.clone()), None, text.into(), window, cx)
        });
        draw(cx);
        form.read_with(cx, |f, _| {
            assert!(f.errors_for_tests().iter().all(Option::is_none));
            f.notes_for_tests()
        })
    };
    assert_eq!(
        notes("docker ps --format {{name}}", cx),
        [r"No value yet: name. To keep {{name}} as plain text, write \{{name}}."]
    );
    assert_eq!(
        notes("echo ${service}", cx),
        ["${service} is sent to the shell as is. For the Carapace variable, write {{service}}."]
    );
    assert_eq!(
        notes(r"dir C:\logs\{{service}}", cx),
        [
            r"\{{service}} stays as plain text because of the backslash. To use the variable after a backslash, write \\{{service}}."
        ]
    );
    assert!(notes("echo {{service}} $HOME", cx).is_empty());
}

#[gpui_kit::test]
fn a_taken_name_is_told_under_the_name(cx: &mut TestAppContext) {
    let (f, cx) = open(&[("Log", "uptime")], cx);
    let form = cx.update(|window, cx| {
        editor::open_new(Some(f.project.clone()), None, "uptime".into(), window, cx)
    });
    draw(cx);
    typed("Log", cx);
    press("enter", cx);
    wait(cx, |cx| {
        form.read_with(cx, |f, _| f.errors_for_tests()[0].is_some())
    });
    let [name, text, description, other] = form.read_with(cx, |f, _| f.errors_for_tests());
    assert!(name.unwrap().contains("already"));
    assert!(text.is_none() && description.is_none() && other.is_none());
    assert_eq!(saved(&f).len(), 1);
}
