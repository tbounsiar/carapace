use std::sync::Arc;

use alacritty_terminal::index::{Column, Line};
use carapace_core::terminal::{CloseReason, TerminalEvent, TerminalManager};
use futures::channel::mpsc;
use gpui_kit::base::Root;
use gpui_kit::test::{TestInput, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, Bounds, DummyKeyboardMapper, ElementInputHandler, Entity, KeyBinding,
    KeybindingKeystroke, Keystroke, OperatingSystem, PlatformKeyboardMapper, TestAppContext,
    WindowHandle, point, px, size,
};
use rustc_hash::FxHashMap;

use super::view::{Phase, TerminalView};
use crate::shell::workspace::TabItem as _;
use crate::ui::DotStatus;

struct Fixture {
    window: WindowHandle<Root>,
    view: Entity<TerminalView>,
    output: mpsc::UnboundedSender<TerminalEvent>,
}

fn open(cx: &mut TestAppContext) -> Fixture {
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::init(cx);
        // The app's global bindings (see shell::init), which a terminal must leave to the shell.
        cx.bind_keys([
            KeyBinding::new("ctrl-tab", crate::shell::NextTab, None),
            KeyBinding::new("ctrl-shift-tab", crate::shell::PreviousTab, None),
            KeyBinding::new("ctrl-w", crate::shell::CloseTab, None),
            KeyBinding::new("ctrl-k", crate::shell::FocusFilter, None),
        ]);
    });
    let mut content = None;
    let window = cx.open_window(size(px(800.), px(600.)), |window, cx| {
        let terminals = Arc::new(TerminalManager::default());
        let view = cx.new(|cx| TerminalView::new("h1".into(), 1, terminals, cx));
        content = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = content.unwrap();
    let (output, rx) = mpsc::unbounded();
    cx.update_window(window.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            v.open_for_test("t1", rx, cx);
            window.focus(&v.focus, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    Fixture {
        window,
        view,
        output,
    }
}

fn row_text(view: &Entity<TerminalView>, row: i32, cx: &mut TestAppContext) -> String {
    view.read_with(cx, |v, _| {
        let term = v.emulator.term();
        let line = &term.grid()[Line(row)];
        let cols = v.emulator.size().cols as usize;
        (0..cols)
            .map(|c| line[Column(c)].c)
            .collect::<String>()
            .trim_end()
            .to_owned()
    })
}

#[gpui_kit::test]
fn renders_the_shell_output_and_fits_the_grid_to_the_window(cx: &mut TestAppContext) {
    let f = open(cx);
    let data = data_encoding::BASE64.encode(b"hello\r\nworld");
    f.output
        .unbounded_send(TerminalEvent::Data { data })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(row_text(&f.view, 0, cx), "hello");
    assert_eq!(row_text(&f.view, 1, cx), "world");
    let (grid, info) = f
        .view
        .read_with(cx, |v, cx| (v.emulator.size(), v.tab_info(cx)));
    assert!(grid.cols > 80 && grid.rows > 24, "{grid:?}");
    assert_eq!(info.title.as_ref(), "Terminal 1");
    assert_eq!(info.status, DotStatus::Connected.into());
    assert_eq!(info.host_id.as_deref(), Some("h1"));
}

#[gpui_kit::test]
fn forwards_keys_and_text_to_the_shell(cx: &mut TestAppContext) {
    let f = open(cx);
    cx.update_window(f.window.into(), |_, window, cx| {
        window.press("enter", cx);
        window.press("ctrl-c", cx);
        window.press("ctrl-w", cx);
        window.press("up", cx);
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)));
        TestInput::new(ElementInputHandler::new(bounds, f.view.clone()), window)
            .commit_text("ls -la", cx);
    })
    .unwrap();
    let sent = f.view.read_with(cx, |v, _| v.sent.clone());
    assert_eq!(sent, ["\r", "\x03", "\x17", "\x1b[A", "ls -la"]);
}

#[gpui_kit::test]
fn pastes_safe_text_bracketed_when_the_program_asks(cx: &mut TestAppContext) {
    let f = open(cx);
    let data = data_encoding::BASE64.encode(b"\x1b[?2004h");
    f.output
        .unbounded_send(TerminalEvent::Data { data })
        .unwrap();
    cx.run_until_parked();
    f.view
        .update(cx, |v, cx| v.paste_text("echo a\x1b\necho b", cx))
        .unwrap();
    let sent = f.view.read_with(cx, |v, _| v.sent.clone());
    assert_eq!(sent, ["\x1b[200~echo a\recho b\x1b[201~"]);
}

#[gpui_kit::test]
fn a_closed_shell_ends_the_tab_and_offers_reopen(cx: &mut TestAppContext) {
    let f = open(cx);
    f.output
        .unbounded_send(TerminalEvent::Closed {
            reason: CloseReason::ConnectionLost,
        })
        .unwrap();
    cx.run_until_parked();
    let (phase, status) = f
        .view
        .read_with(cx, |v, cx| (v.phase().clone(), v.tab_info(cx).status));
    assert_eq!(phase, Phase::Ended(CloseReason::ConnectionLost));
    assert_eq!(status, DotStatus::Lost.into());
    cx.update_window(f.window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("terminal-reopen").is_some());
        window.press("a", cx);
        window.press("enter", cx);
    })
    .unwrap();
    assert!(f.view.read_with(cx, |v, _| v.sent.is_empty()));
}

fn sent(f: &Fixture, cx: &mut TestAppContext) -> Vec<String> {
    f.view.update(cx, |v, _| std::mem::take(&mut v.sent))
}

fn press(f: &Fixture, keys: &[&str], cx: &mut TestAppContext) {
    cx.update_window(f.window.into(), |_, window, cx| {
        for key in keys {
            window.press(key, cx);
        }
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn output(f: &Fixture, bytes: &[u8], cx: &mut TestAppContext) {
    let data = data_encoding::BASE64.encode(bytes);
    f.output
        .unbounded_send(TerminalEvent::Data { data })
        .unwrap();
    cx.run_until_parked();
}

/// The modifier of the terminal's own shortcuts: Cmd on macOS, Ctrl+Shift elsewhere.
fn shortcut(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-shift-{key}")
    }
}

#[gpui_kit::test]
fn shell_keys_reach_the_shell_despite_app_and_kit_bindings(cx: &mut TestAppContext) {
    let f = open(cx);
    let mut table = vec![
        ("tab", "\t"),
        ("shift-tab", "\x1b[Z"),
        ("ctrl-c", "\x03"),
        ("ctrl-d", "\x04"),
        ("ctrl-z", "\x1a"),
        ("ctrl-r", "\x12"),
        ("ctrl-w", "\x17"),
        ("ctrl-u", "\x15"),
        ("ctrl-k", "\x0b"),
        ("ctrl-a", "\x01"),
        ("ctrl-e", "\x05"),
        ("ctrl-l", "\x0c"),
        ("ctrl-left", "\x1b[1;5D"),
        ("ctrl-right", "\x1b[1;5C"),
        ("ctrl-up", "\x1b[1;5A"),
        ("ctrl-down", "\x1b[1;5B"),
        ("home", "\x1b[H"),
        ("end", "\x1b[F"),
        ("pageup", "\x1b[5~"),
        ("pagedown", "\x1b[6~"),
        ("insert", "\x1b[2~"),
        ("delete", "\x1b[3~"),
        ("escape", "\x1b"),
        ("f1", "\x1bOP"),
        ("f2", "\x1bOQ"),
        ("f3", "\x1bOR"),
        ("f4", "\x1bOS"),
        ("f5", "\x1b[15~"),
        ("f6", "\x1b[17~"),
        ("f7", "\x1b[18~"),
        ("f8", "\x1b[19~"),
        ("f9", "\x1b[20~"),
        ("f10", "\x1b[21~"),
        ("f11", "\x1b[23~"),
        ("f12", "\x1b[24~"),
    ];
    if !cfg!(target_os = "macos") {
        // Option composes characters on macOS; elsewhere Alt is Meta.
        table.extend([("alt-b", "\x1bb"), ("alt-f", "\x1bf"), ("alt-.", "\x1b.")]);
    }
    let keys: Vec<_> = table.iter().map(|(k, _)| *k).collect();
    press(&f, &keys, cx);
    let expected: Vec<_> = table.iter().map(|(_, s)| s.to_string()).collect();
    assert_eq!(sent(&f, cx), expected);
}

#[gpui_kit::test]
fn application_cursor_mode_switches_arrows_and_home_end_to_ss3(cx: &mut TestAppContext) {
    let f = open(cx);
    output(&f, b"\x1b[?1h", cx);
    press(&f, &["up", "left", "home", "end", "ctrl-up"], cx);
    assert_eq!(
        sent(&f, cx),
        ["\x1bOA", "\x1bOD", "\x1bOH", "\x1bOF", "\x1b[1;5A"]
    );
    output(&f, b"\x1b[?1l", cx);
    press(&f, &["up"], cx);
    assert_eq!(sent(&f, cx), ["\x1b[A"]);
}

#[gpui_kit::test]
fn find_opens_a_search_bar_whose_keys_stay_out_of_the_shell(cx: &mut TestAppContext) {
    let f = open(cx);
    output(&f, b"one match\r\ntwo\r\nmatch three\r\n", cx);
    for open_key in ["ctrl-shift-f", "ctrl-shift-r"] {
        press(&f, &[open_key], cx);
        assert!(f.view.read_with(cx, |v, cx| v.search_state(cx)).is_some());
        assert!(sent(&f, cx).is_empty());
        press(&f, &["escape"], cx);
        assert!(f.view.read_with(cx, |v, cx| v.search_state(cx)).is_none());
        assert!(sent(&f, cx).is_empty(), "Escape closed the bar only");
    }

    press(&f, &["ctrl-shift-f"], cx);
    f.view.update(cx, |v, cx| v.search_for("match", cx));
    let line = |cx: &mut TestAppContext| {
        f.view.read_with(cx, |v, _| {
            v.emulator.current_match().map(|m| m.start().line.0)
        })
    };
    assert_eq!(
        line(cx),
        Some(2),
        "starts at the nearest match above the bottom"
    );
    press(&f, &["enter"], cx);
    assert_eq!(line(cx), Some(0), "Enter goes up to older output");
    press(&f, &["shift-enter"], cx);
    assert_eq!(line(cx), Some(2), "Shift+Enter comes back down");
    press(&f, &["f3"], cx);
    assert_eq!(line(cx), Some(0));
    // Keys typed in the bar are not the shell's, and the app's own shortcuts work there.
    let closed = std::rc::Rc::new(std::cell::Cell::new(false));
    cx.update({
        let closed = closed.clone();
        move |cx| {
            cx.on_action(move |_: &crate::shell::CloseTab, _| closed.set(true));
        }
    });
    press(&f, &["up", "tab", "ctrl-w"], cx);
    assert!(closed.get(), "Ctrl+W outside the terminal closes the tab");
    assert!(sent(&f, cx).is_empty());

    f.view
        .update(cx, |v, cx| v.search_for("nothing like it", cx));
    let state = f.view.read_with(cx, |v, cx| v.search_state(cx));
    assert_eq!(state, Some(("".into(), false)));
    press(&f, &["escape", "x"], cx);
    assert!(
        f.view
            .read_with(cx, |v, _| v.emulator.current_match().is_none())
    );
    press(&f, &["ctrl-c"], cx);
    assert_eq!(sent(&f, cx), ["x", "\x03"], "focus is back in the terminal");
}

#[gpui_kit::test]
fn copy_paste_select_all_and_clear_shortcuts(cx: &mut TestAppContext) {
    let f = open(cx);
    output(&f, b"hello\x1b[?2004h", cx);
    press(&f, &[&shortcut("a"), &shortcut("c")], cx);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert!(copied.is_some_and(|text| text.starts_with("hello")));
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("ls\n".into()));
    press(&f, &[&shortcut("v")], cx);
    assert_eq!(sent(&f, cx), ["\x1b[200~ls\r\x1b[201~"]);
    press(&f, &["ctrl-shift-k", "ctrl-shift-x"], cx);
    assert!(sent(&f, cx).is_empty());
}

#[gpui_kit::test]
fn zoom_changes_this_terminal_font_size_within_limits(cx: &mut TestAppContext) {
    use carapace_core::config::{DEFAULT_FONT_SIZE, FONT_SIZE_MAX};
    let f = open(cx);
    let m = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    let size = |cx: &mut TestAppContext| f.view.read_with(cx, |v, cx| v.font_size(cx));
    press(&f, &[&format!("{m}-=")], cx);
    assert_eq!(size(cx), DEFAULT_FONT_SIZE + 1);
    press(&f, &[&format!("{m}--"), &format!("{m}--")], cx);
    assert_eq!(size(cx), DEFAULT_FONT_SIZE - 1);
    let many: Vec<String> = (0..30).map(|_| format!("{m}-=")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    press(&f, &many, cx);
    assert_eq!(size(cx), FONT_SIZE_MAX);
    press(&f, &[&format!("{m}-0")], cx);
    assert_eq!(size(cx), DEFAULT_FONT_SIZE);
    assert!(sent(&f, cx).is_empty());
}

#[gpui_kit::test]
fn new_terminal_shortcut_reaches_the_app_not_the_shell(cx: &mut TestAppContext) {
    let f = open(cx);
    let asked = std::rc::Rc::new(std::cell::Cell::new(0));
    cx.update({
        let asked = asked.clone();
        move |cx| {
            cx.on_action(move |_: &super::NewTerminal, _| asked.set(asked.get() + 1));
        }
    });
    let key = if cfg!(target_os = "macos") {
        "cmd-t"
    } else {
        "ctrl-shift-t"
    };
    press(&f, &[key], cx);
    assert_eq!(asked.get(), 1);
    assert!(sent(&f, cx).is_empty());
}

#[gpui_kit::test]
fn the_notice_shortcut_leaves_the_shell_and_the_focus_alone(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt as _;
    let f = open(cx);
    cx.update(crate::ui::notice::init);
    let key = if cfg!(target_os = "macos") {
        "cmd-shift-x"
    } else {
        "ctrl-shift-x"
    };
    let notices = |cx: &mut TestAppContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update_window(f.window.into(), |_, window, cx| {
            assert!(f.view.read(cx).focus.is_focused(window));
            window.notifications(cx).len()
        })
        .unwrap()
    };
    cx.update(|cx| crate::ui::notify(crate::ui::notice::error("lost"), cx));
    assert_eq!(notices(cx), 1);
    press(&f, &[key], cx);
    assert_eq!(notices(cx), 0);
    press(&f, &[key], cx);
    assert_eq!(notices(cx), 0);
    assert!(sent(&f, cx).is_empty());
}

/// A layout whose 0 key types `à`, as GPUI's macOS table has it for AZERTY. Like GPUI's
/// mappers, it maps only when asked to use key equivalents.
struct AzertyMapper;

impl PlatformKeyboardMapper for AzertyMapper {
    fn map_key_equivalent(&self, mut stroke: Keystroke, equivalents: bool) -> KeybindingKeystroke {
        if equivalents && stroke.key == "0" {
            stroke.key = "à".into();
        }
        KeybindingKeystroke::from_keystroke(stroke)
    }

    fn get_key_equivalents(&self) -> Option<&FxHashMap<char, char>> {
        None
    }
}

fn host_os() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        OperatingSystem::Windows
    } else {
        OperatingSystem::Linux
    }
}

fn unparsed(strokes: Vec<(&'static str, bool, KeybindingKeystroke)>) -> Vec<String> {
    strokes
        .iter()
        .map(|(_, _, k)| k.inner().unparse(host_os()))
        .collect()
}

#[test]
fn zoom_reset_follows_the_key_position_on_azerty() {
    let reset = if cfg!(target_os = "macos") {
        "cmd-à"
    } else {
        "ctrl-à"
    };
    assert_eq!(
        unparsed(super::positional_keystrokes(&AzertyMapper, host_os())),
        [reset]
    );
}

#[test]
fn zoom_reset_adds_no_binding_where_the_0_key_types_0() {
    let expected: &[&str] = if cfg!(any(target_os = "macos", target_os = "windows")) {
        &[]
    } else {
        // GPUI on Linux does not map keys: the AZERTY 0 key is bound by its character.
        &["ctrl-à"]
    };
    assert_eq!(
        unparsed(super::positional_keystrokes(
            &DummyKeyboardMapper,
            host_os()
        )),
        expected
    );
}

#[gpui_kit::test]
fn positional_zoom_reset_is_bound_once_and_resets_the_zoom(cx: &mut TestAppContext) {
    use carapace_core::config::DEFAULT_FONT_SIZE;
    let f = open(cx);
    let count =
        |cx: &mut TestAppContext| cx.update(|cx| cx.key_bindings().borrow().bindings().count());
    let before = count(cx);
    // What a keyboard layout change runs: nothing new to bind for the same layout.
    cx.update(super::bind_positional);
    assert_eq!(count(cx), before);
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        return;
    }
    let size = |cx: &mut TestAppContext| f.view.read_with(cx, |v, cx| v.font_size(cx));
    press(&f, &["ctrl-="], cx);
    assert_eq!(size(cx), DEFAULT_FONT_SIZE + 1);
    press(&f, &["ctrl-à"], cx);
    assert_eq!(size(cx), DEFAULT_FONT_SIZE);
    assert!(sent(&f, cx).is_empty());
}
