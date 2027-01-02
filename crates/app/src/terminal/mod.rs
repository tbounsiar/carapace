//! Terminal tabs: a shell on a host's connection, emulated and drawn natively.

mod element;
mod emulator;
mod keys;
mod palette;
mod paste;
mod view;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::ShowContextMenu;
use gpui_kit::{
    App, AppContext as _, Global, KeyBinding, KeyBindingContextPredicate, KeybindingKeystroke,
    Keystroke, NoAction, OperatingSystem, PlatformKeyboardMapper, SharedString, Window, actions,
};

use crate::backend::BackendExt as _;
use crate::model::AppModel;
use crate::shell::workspace::Workspace;
#[cfg(test)]
pub use view::Phase;
pub use view::{Live, TerminalView};

actions!(
    terminal,
    [
        /// Copies the terminal selection.
        Copy,
        /// Pastes the clipboard into the shell.
        Paste,
        /// Selects the whole scrollback.
        SelectAll,
        /// Clears the scrollback; the screen stays.
        ClearScrollback,
        /// Opens the scrollback search, or selects its text when it is open.
        Find,
        /// Jumps to the next match up, towards older output.
        FindNext,
        /// Jumps to the next match down, towards newer output.
        FindPrevious,
        /// Closes the scrollback search and focuses the terminal.
        CloseFind,
        /// Makes this terminal's text bigger.
        ZoomIn,
        /// Makes this terminal's text smaller.
        ZoomOut,
        /// Back to the font size from the settings.
        ZoomReset,
        /// Opens another terminal on the active tab's host.
        NewTerminal,
        /// Opens the saved commands, to insert or run one here.
        InsertCommand,
        /// Saves the selected text as a command.
        SaveAsCommand,
    ]
);

const CONTEXT: &str = "Terminal";
const SEARCH_CONTEXT: &str = "TerminalSearch";

/// Ctrl+Shift+letter belongs to the terminal, so no key of the shell is lost: Ctrl+P still
/// reaches it.
pub(crate) const INSERT_COMMAND_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "cmd-shift-p"
} else {
    "ctrl-shift-p"
};

/// "Terminal N" numbers per host: they grow and are never reused.
#[derive(Default)]
struct Counters(HashMap<String, usize>);

impl Global for Counters {}

/// The monospace family picked at start: the first installed of the platform's usual ones.
struct MonoFont(SharedString);

impl Global for MonoFont {}

pub fn init(cx: &mut App) {
    cx.set_global(Counters::default());
    let installed = cx.text_system().all_font_names();
    let preferred: &[&str] = if cfg!(target_os = "windows") {
        &["Cascadia Mono", "Consolas"]
    } else if cfg!(target_os = "macos") {
        &["Menlo", "SF Mono", "Monaco"]
    } else {
        &["DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono"]
    };
    let family = preferred
        .iter()
        .find(|name| installed.iter().any(|f| f == *name))
        .map(|name| SharedString::new_static(name))
        .unwrap_or_else(|| cx.theme().mono_font_family.clone());
    cx.set_global(MonoFont(family));

    cx.bind_keys(bindings());
    bind_positional(cx);
    cx.on_keyboard_layout_change(bind_positional).detach();
}

/// Positional keystrokes bound so far. A layout change adds the new layout's keys; on every OS
/// the old ones stay bound (GPUI has no way to remove one binding), so after switching from
/// AZERTY `ctrl-à` / `cmd-à` still resets the zoom. They are `ZoomReset` in the terminal only.
#[derive(Default)]
struct PositionalBound(HashSet<KeybindingKeystroke>);

impl Global for PositionalBound {}

fn bind_positional(cx: &mut App) {
    let fresh: Vec<KeyBinding> = positional_bindings(cx)
        .into_iter()
        .filter(|b| {
            let stroke = b.keystrokes()[0].clone();
            cx.default_global::<PositionalBound>().0.insert(stroke)
        })
        .collect();
    if !fresh.is_empty() {
        cx.bind_keys(fresh);
    }
}

/// The zoom reset bound by the key's position as well as its character. On layouts where the
/// digit row needs Shift (AZERTY: the 0 key types `à`), `ctrl-0` / `cmd-0` never match.
/// - Windows: GPUI maps `0` to the character of the key at the US `0` position.
/// - macOS: GPUI maps with its table of Apple layouts (AZERTY layouts give `cmd-à`).
/// - Linux: GPUI does not map keys (`DummyKeyboardMapper`), so `ctrl-à` is bound too: the 0
///   key of French and Belgian AZERTY. Other layouts with a non-digit 0 key are not covered,
///   and Ctrl+à also resets the zoom on layouts that have à elsewhere (Italian).
///
/// Each entry is a keystroke and whether GPUI maps it to the key position.
fn positional_keys() -> &'static [(&'static str, bool)] {
    if cfg!(target_os = "macos") {
        &[("cmd-0", true)]
    } else if cfg!(target_os = "windows") {
        &[("ctrl-0", true)]
    } else {
        &[("ctrl-0", true), ("ctrl-à", false)]
    }
}

/// The entries of `positional_keys` worth binding with `mapper`, as GPUI's `KeyBinding::load`
/// maps them. A mapped key equal to the plain one is left out: `bindings` has it already.
fn positional_keystrokes(
    mapper: &dyn PlatformKeyboardMapper,
    os: OperatingSystem,
) -> Vec<(&'static str, bool, KeybindingKeystroke)> {
    let mut out: Vec<(&'static str, bool, KeybindingKeystroke)> = Vec::new();
    for &(source, equivalents) in positional_keys() {
        let Ok(plain) = Keystroke::parse_with_os(source, os) else {
            continue;
        };
        let mapped = KeybindingKeystroke::new_with_mapper(plain.clone(), equivalents, mapper);
        if (equivalents && mapped.inner() == &plain) || out.iter().any(|(_, _, k)| k == &mapped) {
            continue;
        }
        out.push((source, equivalents, mapped));
    }
    out
}

fn positional_bindings(cx: &App) -> Vec<KeyBinding> {
    let context = KeyBindingContextPredicate::parse(CONTEXT).ok().map(Rc::new);
    let os = cx.platform_info().os;
    positional_keystrokes(cx.keyboard_mapper().as_ref(), os)
        .into_iter()
        .filter_map(|(source, equivalents, _)| {
            KeyBinding::load(
                source,
                Box::new(ZoomReset),
                context.clone(),
                equivalents,
                None,
                cx,
            )
            .ok()
        })
        .collect()
}

/// The terminal's keymap. Inside a terminal every key not listed here goes to the shell (see
/// `keys`): the `NoAction` entries take back keys that the app or GPUI Kit bind globally.
fn bindings() -> Vec<KeyBinding> {
    let c = Some(CONTEXT);
    let s = Some(SEARCH_CONTEXT);
    let mut bindings = if cfg!(target_os = "macos") {
        vec![
            KeyBinding::new("cmd-c", Copy, c),
            KeyBinding::new("cmd-v", Paste, c),
            KeyBinding::new("cmd-a", SelectAll, c),
            KeyBinding::new("cmd-k", ClearScrollback, c),
            KeyBinding::new("cmd-f", Find, c),
            KeyBinding::new("cmd-f", Find, s),
            KeyBinding::new("cmd-=", ZoomIn, c),
            KeyBinding::new("cmd-+", ZoomIn, c),
            KeyBinding::new("cmd-shift-=", ZoomIn, c),
            KeyBinding::new("cmd--", ZoomOut, c),
            KeyBinding::new("cmd-0", ZoomReset, c),
            KeyBinding::new("cmd-g", FindNext, s),
            KeyBinding::new("cmd-shift-g", FindPrevious, s),
        ]
    } else {
        vec![
            KeyBinding::new("ctrl-shift-c", Copy, c),
            KeyBinding::new("ctrl-shift-v", Paste, c),
            KeyBinding::new("ctrl-shift-a", SelectAll, c),
            KeyBinding::new("ctrl-=", ZoomIn, c),
            KeyBinding::new("ctrl-+", ZoomIn, c),
            KeyBinding::new("ctrl-shift-=", ZoomIn, c),
            KeyBinding::new("ctrl--", ZoomOut, c),
            KeyBinding::new("ctrl-0", ZoomReset, c),
            // GPUI Kit's Root binds Ctrl+C to Copy: here it is the shell's interrupt.
            KeyBinding::new("ctrl-c", NoAction, c),
        ]
    };
    bindings.extend([
        KeyBinding::new("shift-insert", Paste, c),
        KeyBinding::new(INSERT_COMMAND_SHORTCUT, InsertCommand, c),
        KeyBinding::new(INSERT_COMMAND_SHORTCUT, InsertCommand, s),
        KeyBinding::new("ctrl-shift-k", ClearScrollback, c),
        KeyBinding::new("ctrl-shift-f", Find, c),
        KeyBinding::new("ctrl-shift-r", Find, c),
        KeyBinding::new("ctrl-shift-f", Find, s),
        KeyBinding::new("ctrl-shift-r", Find, s),
        KeyBinding::new("f3", FindNext, s),
        KeyBinding::new("shift-f3", FindPrevious, s),
        KeyBinding::new("escape", CloseFind, s),
        // Tab and Shift+Tab move the focus in GPUI Kit's Root: here they are completion and
        // back-tab. Ctrl+W (delete word), Ctrl+K (kill line) and Shift+F10 are the shell's too.
        KeyBinding::new("tab", NoAction, c),
        KeyBinding::new("shift-tab", NoAction, c),
        KeyBinding::new("ctrl-w", NoAction, c),
        KeyBinding::new("ctrl-k", NoAction, c),
        KeyBinding::new("shift-f10", NoAction, c),
        KeyBinding::new("ctrl-shift-w", crate::shell::CloseTab, c),
        KeyBinding::new("menu", ShowContextMenu, c),
    ]);
    bindings.push(if cfg!(target_os = "macos") {
        KeyBinding::new("cmd-t", NewTerminal, None)
    } else {
        KeyBinding::new("ctrl-shift-t", NewTerminal, None)
    });
    bindings
}

pub(crate) fn mono_font(cx: &App) -> SharedString {
    cx.try_global::<MonoFont>()
        .map(|f| f.0.clone())
        .unwrap_or_else(|| cx.theme().mono_font_family.clone())
}

fn next_number(host_id: &str, cx: &mut App) -> usize {
    let counters = cx.default_global::<Counters>();
    let n = counters.0.entry(host_id.to_owned()).or_default();
    *n += 1;
    *n
}

/// Brings the host's most recent terminal tab to the front. `false` when it has none.
pub fn focus_existing(host_id: &str, window: &mut Window, cx: &mut App) -> bool {
    let prefix = format!("terminal:{host_id}:");
    let workspace = Workspace::global(cx);
    let Some(index) = workspace
        .read(cx)
        .tabs
        .iter()
        .rposition(|tab| tab.key.starts_with(&prefix))
    else {
        return false;
    };
    workspace.update(cx, |w, cx| w.activate(index, cx));
    if let Ok(view) = workspace.read(cx).tabs[index]
        .view
        .clone()
        .downcast::<TerminalView>()
    {
        view.update(cx, |v, cx| window.focus(&v.focus, cx));
    }
    true
}

/// The host of the active tab, which a new terminal from the tab strip opens on.
pub fn active_host(cx: &App) -> Option<String> {
    let workspace = Workspace::global(cx);
    let workspace = workspace.read(cx);
    let tab = workspace.tabs.get(workspace.active?)?;
    tab.info(cx).host_id
}

/// Opens another terminal on the active tab's host. `false` when the active tab has no host or
/// that host was deleted.
pub fn open_on_active_host(window: &mut Window, cx: &mut App) -> bool {
    let Some(host_id) = active_host(cx) else {
        return false;
    };
    if AppModel::global(cx).read(cx).host(&host_id).is_none() {
        return false;
    }
    open(host_id, window, cx);
    true
}

/// Opens a new terminal tab on `host_id` (connecting first when needed), numbered per host.
pub fn open(host_id: String, window: &mut Window, cx: &mut App) {
    let number = next_number(&host_id, cx);
    let key = format!("terminal:{host_id}:{number}");
    let workspace = Workspace::global(cx);
    let mut created = None;
    workspace.update(cx, |w, cx| {
        w.open(
            key,
            |cx| {
                let terminals = cx.backend().terminals.clone();
                let view = cx.new(|cx| TerminalView::new(host_id, number, terminals, cx));
                created = Some(view.clone());
                view
            },
            cx,
        )
    });
    if let Some(view) = created {
        view.update(cx, |v, cx| {
            v.start(window, cx);
            window.focus(&v.focus, cx);
        });
    }
}
