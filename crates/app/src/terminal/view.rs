//! One terminal tab: connects the host, opens a shell on its connection, feeds the emulator with
//! the output and sends keyboard, paste and mouse input back.

use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use alacritty_terminal::term::TermMode;
use carapace_core::config::{DEFAULT_FONT_SIZE, FONT_SIZE_MAX, FONT_SIZE_MIN};
use carapace_core::error::CommandError;
use carapace_core::ssh::SshError;
use carapace_core::terminal::{
    CloseReason, Emit, MAX_WRITE_BYTES, TerminalError, TerminalEvent, TerminalManager,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, EntityInputHandler, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, ScrollEvent,
    SharedString, Styled as _, Subscription, Task, UTF16Selection, Window, div, font,
    prelude::FluentBuilder as _, px,
};

use super::element::{TerminalElement, cell_at};
use super::emulator::{Emulator, GridSize, MouseButtonCode, ReportModifiers, mouse_report};
use super::keys::{KeyInput, key_input};
use super::palette::Palette;
use super::paste::{chunks, paste_payload, run_payload};
use super::{
    CONTEXT, ClearScrollback, CloseFind, Copy, Find, FindNext, FindPrevious, InsertCommand, Paste,
    SEARCH_CONTEXT, SaveAsCommand, SelectAll, ZoomIn, ZoomOut, ZoomReset, mono_font,
};
use crate::backend::BackendExt as _;
use crate::i18n::{error_text, t, tf};
use crate::model::AppModel;
use crate::shell::workspace::{TabInfo, TabItem};
use crate::ui::{ConnectionBar, DotStatus, EmptyState, notice};

const BLINK: Duration = Duration::from_millis(530);

/// Where the grid is drawn and the size of one cell, from the last layout.
#[derive(Debug, Clone, PartialEq)]
pub struct CellLayout {
    pub origin: Point<Pixels>,
    pub cell_width: Pixels,
    pub line_height: Pixels,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// Connecting the host or opening the shell.
    Connecting,
    /// The connection or the shell could not be opened.
    Failed(SharedString),
    /// The user cancelled the first connect.
    Cancelled,
    Open(String),
    Ended(CloseReason),
}

/// What a saved command can do in a terminal now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Live {
    Connecting,
    /// The shell `session` reads input. `bracketed`: it takes a paste of several lines without
    /// running them.
    Open {
        session: String,
        bracketed: bool,
    },
    Ended,
}

/// The scrollback search bar above the grid.
struct SearchBar {
    input: Entity<InputState>,
    /// Whether the text has a match (or is empty); otherwise the bar says so.
    found: bool,
    _events: Subscription,
}

pub struct TerminalView {
    host_id: String,
    number: usize,
    pub(super) focus: FocusHandle,
    pub(super) emulator: Emulator,
    phase: Phase,
    /// The environment of the last connect.
    environment: Option<String>,
    /// The jump host whose end closed the connection, by name.
    lost_jump: Option<String>,
    /// Which end of the connection is this shell's: a later one says nothing about this tab.
    /// `None` once that end is known.
    awaited_end: Option<u64>,
    /// The attempts of the connection when the shell ended: another one makes what follows its
    /// own.
    starts: u64,
    /// Why the last shell ended, shown again when a reconnect does not succeed.
    last_reason: CloseReason,
    /// A shell ran in this tab once: its scrollback stays and a new one is a reopen.
    started: bool,
    terminals: Arc<TerminalManager>,
    run: Task<()>,
    events: Task<()>,
    blink: Task<()>,
    pub(super) blink_on: bool,
    /// IME composition shown at the cursor until it is committed.
    pub(super) marked: Option<String>,
    layout: Option<CellLayout>,
    selecting: bool,
    reported_button: Option<MouseButtonCode>,
    last_motion: Option<(usize, usize)>,
    scroll_rest: f32,
    search: Option<SearchBar>,
    /// This tab's font size after zooming; `None` follows the settings.
    font_size: Option<u8>,
    /// Input handed to the core, for tests.
    #[cfg(test)]
    pub(super) sent: Vec<String>,
    /// Whether writes succeed, for tests without a shell.
    #[cfg(test)]
    writes: Option<bool>,
}

impl TerminalView {
    pub fn new(
        host_id: String,
        number: usize,
        terminals: Arc<TerminalManager>,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(connections) = crate::connect::Connections::global(cx) {
            cx.observe(&connections, |view, _, cx| view.follow_connection(cx))
                .detach();
        }
        Self {
            host_id,
            number,
            focus: cx.focus_handle(),
            emulator: Emulator::new(GridSize::default()),
            phase: Phase::Connecting,
            environment: None,
            lost_jump: None,
            awaited_end: None,
            starts: 0,
            last_reason: CloseReason::Closed,
            started: false,
            terminals,
            run: Task::ready(()),
            events: Task::ready(()),
            blink: Task::ready(()),
            blink_on: true,
            marked: None,
            layout: None,
            selecting: false,
            reported_button: None,
            last_motion: None,
            scroll_rest: 0.,
            search: None,
            font_size: None,
            #[cfg(test)]
            sent: Vec::new(),
            #[cfg(test)]
            writes: None,
        }
    }

    fn follow_connection(&mut self, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Connecting => cx.notify(),
            Phase::Ended(CloseReason::ConnectionLost) => {
                let Some(awaited) = self.awaited_end else {
                    return;
                };
                let last = self.connection_end(cx);
                if last.starts != self.starts {
                    self.awaited_end = None;
                } else if last.ends >= awaited {
                    self.awaited_end = None;
                    self.lost_jump = last.jump.filter(|_| last.ends == awaited);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    #[cfg(test)]
    pub(super) fn search_state(&self, cx: &App) -> Option<(String, bool)> {
        let bar = self.search.as_ref()?;
        Some((bar.input.read(cx).value().to_string(), bar.found))
    }

    fn connection_end(&self, cx: &App) -> crate::connect::LastEnd {
        crate::connect::last_end(&self.host_id, self.environment.as_deref(), cx)
    }

    #[cfg(test)]
    pub(crate) fn phase(&self) -> &Phase {
        &self.phase
    }

    #[cfg(test)]
    pub(crate) fn lost_jump(&self) -> Option<&str> {
        self.lost_jump.as_deref()
    }

    /// Puts the view in the state of a running shell `id`, without a connection.
    #[cfg(test)]
    pub(crate) fn open_for_test(
        &mut self,
        id: &str,
        rx: mpsc::UnboundedReceiver<TerminalEvent>,
        cx: &mut Context<Self>,
    ) {
        let size = self.emulator.size();
        self.writes = Some(true);
        self.opened(Ok(id.to_owned()), size, rx, cx);
    }

    #[cfg(test)]
    pub(crate) fn set_for_test(&mut self, phase: Phase, environment: Option<String>) {
        self.phase = phase;
        self.environment = environment;
    }

    #[cfg(test)]
    pub(crate) fn refuse_writes_for_test(&mut self, refuse: bool) {
        self.writes = Some(!refuse);
    }

    /// The input handed to the core since the last call.
    #[cfg(test)]
    pub(crate) fn take_sent(&mut self) -> Vec<String> {
        std::mem::take(&mut self.sent)
    }

    /// Connects (unless the connection is up) and opens a shell; also Retry and Reopen.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Open(_)) {
            return;
        }
        if self.started {
            self.emulator.advance(b"\r\n");
        }
        self.phase = Phase::Connecting;
        self.awaited_end = None;
        self.start_blink(window, cx);
        let environment = AppModel::global(cx)
            .read(cx)
            .active_environment(&self.host_id);
        self.environment = environment.clone();
        let connect = crate::connect::connect(self.host_id.clone(), environment, window, cx);
        let terminals = self.terminals.clone();
        let ssh = cx.backend().ssh.clone();
        self.run = cx.spawn(async move |this, cx| {
            let info = match connect.await {
                Ok(info) => info,
                Err(e) => {
                    let _ = this.update(cx, |v, cx| v.failed(e, false, cx));
                    return;
                }
            };
            let (tx, rx) = mpsc::unbounded();
            // Closed once this task is dropped with its tab: a shell opened after that is closed
            // here, as no view will ever own it.
            let probe = tx.clone();
            let emit: Emit = Arc::new(move |event| tx.unbounded_send(event).is_ok());
            let opener = terminals.clone();
            let Ok((size, opening)) = this.update(cx, |v, cx| {
                v.awaited_end = Some(v.connection_end(cx).ends + 1);
                let size = v.emulator.size();
                let opening: Pin<Box<dyn Future<Output = _>>> =
                    Box::pin(cx.backend().spawn(async move {
                        let (cols, rows) = (u32::from(size.cols), u32::from(size.rows));
                        let opened = opener
                            .open(&ssh, &info.connection_id, cols, rows, emit)
                            .await;
                        if let Ok(id) = &opened
                            && probe.is_closed()
                        {
                            let _ = opener.close(id);
                        }
                        opened
                    }));
                (size, opening)
            }) else {
                return;
            };
            let opened = opening.await.unwrap_or(Err(TerminalError::NotFound));
            let id = opened.as_ref().ok().cloned();
            if this
                .update(cx, |v, cx| v.opened(opened, size, rx, cx))
                .is_err()
                && let Some(id) = id
            {
                let _ = terminals.close(&id);
            }
        });
        cx.notify();
    }

    /// `notify`: whether to report the error; connection failures are reported by `connect`.
    fn failed(&mut self, error: CommandError, notify_error: bool, cx: &mut Context<Self>) {
        self.phase = if self.started {
            if notify_error {
                notify(
                    t("terminal.sessions.notOpened", "Terminal not opened"),
                    error_text(&error),
                    cx,
                );
            }
            self.awaited_end = None;
            Phase::Ended(self.last_reason)
        } else if error.code == SshError::Cancelled.code() {
            Phase::Cancelled
        } else {
            Phase::Failed(error_text(&error))
        };
        cx.notify();
    }

    fn opened(
        &mut self,
        result: Result<String, TerminalError>,
        sent: GridSize,
        mut rx: mpsc::UnboundedReceiver<TerminalEvent>,
        cx: &mut Context<Self>,
    ) {
        let id = match result {
            Ok(id) => id,
            Err(e) => return self.failed(e.into(), true, cx),
        };
        self.started = true;
        self.lost_jump = None;
        self.phase = Phase::Open(id.clone());
        let size = self.emulator.size();
        if size != sent {
            self.send_resize(&id, size);
        }
        self.events = cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while batch.len() < 256 {
                    match rx.try_recv() {
                        Ok(event) => batch.push(event),
                        Err(_) => break,
                    }
                }
                if this.update(cx, |v, cx| v.apply(batch, cx)).is_err() {
                    break;
                }
            }
        });
        cx.notify();
    }

    fn apply(&mut self, events: Vec<TerminalEvent>, cx: &mut Context<Self>) {
        for event in events {
            match event {
                TerminalEvent::Data { data } => {
                    let Ok(bytes) = data_encoding::BASE64.decode(data.as_bytes()) else {
                        log::warn!("terminal output not decoded");
                        continue;
                    };
                    for reply in self.emulator.advance(&bytes) {
                        let _ = self.send(&reply);
                    }
                }
                TerminalEvent::Exit { .. } => {}
                TerminalEvent::Closed { reason } => {
                    self.phase = Phase::Ended(reason);
                    self.last_reason = reason;
                    self.starts = self.connection_end(cx).starts;
                    self.follow_connection(cx);
                    self.marked = None;
                    self.reported_button = None;
                }
            }
        }
        cx.notify();
    }

    /// Sends input to the shell as is, split to the core's write limit. A failure is logged here:
    /// typed input has nothing else to tell, the shell is ending.
    fn send(&mut self, data: &str) -> Result<(), TerminalError> {
        let Phase::Open(id) = &self.phase else {
            return Ok(());
        };
        #[cfg(test)]
        if let Some(writes) = self.writes {
            return if writes {
                self.sent.push(data.to_owned());
                Ok(())
            } else {
                Err(TerminalError::NotFound)
            };
        }
        for chunk in chunks(data, MAX_WRITE_BYTES) {
            self.terminals
                .write(id, chunk)
                .inspect_err(|e| log::warn!("terminal input not sent: {}", e.code()))?;
        }
        Ok(())
    }

    /// Typed input: shown from the bottom, cursor visible.
    fn input(&mut self, data: &str, cx: &mut Context<Self>) -> Result<(), TerminalError> {
        if !matches!(self.phase, Phase::Open(_)) {
            return Ok(());
        }
        self.emulator.scroll_to_bottom();
        self.emulator.clear_selection();
        self.blink_on = true;
        cx.notify();
        self.send(data)
    }

    fn send_resize(&self, id: &str, size: GridSize) {
        if let Err(e) = self
            .terminals
            .resize(id, u32::from(size.cols), u32::from(size.rows))
        {
            log::warn!("terminal not resized: {}", e.code());
        }
    }

    pub(super) fn set_layout(&mut self, layout: CellLayout, size: GridSize) {
        self.emulator
            .set_cell_size(layout.cell_width.into(), layout.line_height.into());
        self.layout = Some(layout);
        if self.emulator.resize(size)
            && let Phase::Open(id) = &self.phase
        {
            self.send_resize(id, size);
        }
    }

    pub(super) fn shows_cursor(&self) -> bool {
        matches!(self.phase, Phase::Open(_))
    }

    fn start_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blink = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                let alive = this.update_in(cx, |v, window, cx| {
                    let next = !v.focus.is_focused(window) || !v.blink_on;
                    if next != v.blink_on {
                        v.blink_on = next;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.prefer_character_input {
            return;
        }
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        if m.shift && !m.control && !m.alt && !m.platform {
            let page = match keystroke.key.as_str() {
                "pageup" => Some(true),
                "pagedown" => Some(false),
                _ => None,
            };
            if let Some(up) = page {
                self.emulator.scroll_page(up);
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        let app_cursor = self.emulator.mode().contains(TermMode::APP_CURSOR);
        match key_input(keystroke, app_cursor, cfg!(not(target_os = "macos"))) {
            Some(KeyInput::Send(data)) => {
                let _ = self.input(&data, cx);
                cx.stop_propagation();
            }
            Some(KeyInput::Swallow) => cx.stop_propagation(),
            None => {}
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.emulator.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Open(_)) {
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            notify(
                t("terminal.menu.pasteFailed", "Paste failed"),
                t(
                    "terminal.menu.pasteFailedText",
                    "The clipboard could not be read. Try Shift+Insert.",
                ),
                cx,
            );
            return;
        };
        let _ = self.paste_text(&text, cx);
    }

    pub(super) fn paste_text(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), TerminalError> {
        if text.is_empty() {
            return Ok(());
        }
        let bracketed = self.emulator.mode().contains(TermMode::BRACKETED_PASTE);
        self.input(&paste_payload(text, bracketed), cx)
    }

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn environment(&self) -> Option<&str> {
        self.environment.as_deref()
    }

    pub fn live(&self) -> Live {
        match &self.phase {
            Phase::Connecting => Live::Connecting,
            Phase::Open(id) => Live::Open {
                session: id.clone(),
                bracketed: self.emulator.mode().contains(TermMode::BRACKETED_PASTE),
            },
            Phase::Failed(_) | Phase::Cancelled | Phase::Ended(_) => Live::Ended,
        }
    }

    /// Puts `text` at the cursor of the shell `session`, as a paste does, and never runs it.
    /// `false` when nothing was sent: another shell, or one that would run each line.
    pub fn insert_command(
        &mut self,
        session: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, CommandError> {
        match self.live() {
            Live::Open {
                session: id,
                bracketed,
            } if id == session && (bracketed || !text.contains(['\n', '\r'])) => {
                self.paste_text(text, cx)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Runs `text` in the shell `session`: its paste, then Enter. `false` when nothing was sent:
    /// another shell, or one that no longer takes a paste as `bracketed` tells.
    pub fn run_command(
        &mut self,
        session: &str,
        bracketed: bool,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, CommandError> {
        let asked = Live::Open {
            session: session.to_owned(),
            bracketed,
        };
        if self.live() != asked {
            return Ok(false);
        }
        self.input(&run_payload(text, bracketed), cx)?;
        Ok(true)
    }
    pub fn take_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
    }

    fn insert_saved(&mut self, _: &InsertCommand, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = cx.entity();
        // The picker reads this view, which is being updated.
        window.defer(cx, move |window, cx| {
            crate::commands::open_picker(&terminal, window, cx)
        });
    }

    fn save_selection(&mut self, _: &SaveAsCommand, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.emulator.selection_text() else {
            return;
        };
        let project = AppModel::global(cx)
            .read(cx)
            .host(&self.host_id)
            .and_then(|h| h.project_id.clone());
        window.defer(cx, move |window, cx| {
            crate::commands::new_command_with(project, text, window, cx)
        });
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.emulator.select_all();
        cx.notify();
    }

    fn clear_scrollback(&mut self, _: &ClearScrollback, _: &mut Window, cx: &mut Context<Self>) {
        self.emulator.clear_scrollback();
        cx.notify();
    }

    fn find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        // A one-line selection is what the user most likely wants to look for.
        let selected = self
            .emulator
            .selection_text()
            .filter(|text| !text.contains('\n'));
        let input = match &self.search {
            Some(bar) => bar.input.clone(),
            None => {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(t("terminal.search.placeholder", "Find in terminal"))
                });
                let events = cx.subscribe(&input, |v, input, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        let query = input.read(cx).value();
                        v.search_for(&query, cx);
                    }
                    InputEvent::PressEnter { shift, .. } => v.step_search(!*shift, cx),
                    _ => {}
                });
                self.search = Some(SearchBar {
                    input: input.clone(),
                    found: true,
                    _events: events,
                });
                input
            }
        };
        input.update(cx, |state, cx| {
            if let Some(text) = &selected {
                state.set_value(text.clone(), window, cx);
            }
            state.focus(window, cx);
            state.select_all(window, cx);
        });
        if let Some(text) = selected {
            self.search_for(&text, cx);
        }
        cx.notify();
    }

    pub(super) fn search_for(&mut self, query: &str, cx: &mut Context<Self>) {
        let found = self.emulator.set_search(query) || query.is_empty();
        if let Some(bar) = self.search.as_mut() {
            bar.found = found;
        }
        cx.notify();
    }

    /// `up`: towards older output.
    pub(super) fn step_search(&mut self, up: bool, cx: &mut Context<Self>) {
        if self.search.is_none() {
            return;
        }
        let found = self.emulator.find(up);
        if let Some(bar) = self.search.as_mut() {
            bar.found = found || bar.input.read(cx).value().is_empty();
        }
        cx.notify();
    }

    fn find_next(&mut self, _: &FindNext, _: &mut Window, cx: &mut Context<Self>) {
        self.step_search(true, cx);
    }

    fn find_previous(&mut self, _: &FindPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.step_search(false, cx);
    }

    fn close_find(&mut self, _: &CloseFind, window: &mut Window, cx: &mut Context<Self>) {
        self.search = None;
        self.emulator.set_search("");
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn font_size(&self, cx: &App) -> u8 {
        self.font_size.unwrap_or_else(|| {
            crate::settings::try_get(cx)
                .and_then(|s| s.terminal_font_size)
                .unwrap_or(DEFAULT_FONT_SIZE)
        })
    }

    fn zoom(&mut self, delta: i8, cx: &mut Context<Self>) {
        let size = self
            .font_size(cx)
            .saturating_add_signed(delta)
            .clamp(FONT_SIZE_MIN, FONT_SIZE_MAX);
        self.font_size = Some(size);
        cx.notify();
    }

    fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom(1, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom(-1, cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, _: &mut Window, cx: &mut Context<Self>) {
        self.font_size = None;
        cx.notify();
    }

    fn mouse_mode(&self, shift: bool) -> Option<TermMode> {
        let mode = self.emulator.mode();
        (mode.intersects(TermMode::MOUSE_MODE) && !shift && matches!(self.phase, Phase::Open(_)))
            .then_some(mode)
    }

    /// Returns whether the event was used (reported to the program or started a selection).
    pub(super) fn mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(layout) = self.layout.clone() else {
            return false;
        };
        let (row, col, right) = cell_at(&layout, event.position);
        if let Some(mode) = self.mouse_mode(event.modifiers.shift) {
            let Some(button) = report_button(event.button) else {
                return false;
            };
            self.reported_button = Some(button);
            self.report(mode, button, true, false, col, row, event.modifiers);
            return true;
        }
        if event.button != MouseButton::Left {
            return false;
        }
        let (point, side) = self.emulator.point_at(row, col, right);
        if event.modifiers.shift && self.emulator.term().selection.is_some() {
            self.emulator.extend_selection(point, side);
        } else {
            self.emulator
                .start_selection(point, side, event.click_count);
        }
        self.selecting = true;
        cx.notify();
        true
    }

    pub(super) fn mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let (row, col, right) = cell_at(&layout, event.position);
        if let Some(mode) = self.mouse_mode(event.modifiers.shift) {
            let held = self.reported_button;
            let wanted = mode.contains(TermMode::MOUSE_MOTION)
                || (mode.contains(TermMode::MOUSE_DRAG) && held.is_some());
            if wanted && self.last_motion != Some((row, col)) && self.is_inside(&layout, row, col) {
                self.last_motion = Some((row, col));
                let button = held.unwrap_or(MouseButtonCode::None);
                self.report(mode, button, true, true, col, row, event.modifiers);
            }
            return;
        }
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            let (point, side) = self.emulator.point_at(row, col, right);
            self.emulator.extend_selection(point, side);
            cx.notify();
        }
    }

    pub(super) fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Context<Self>) {
        self.selecting = false;
        let Some(button) = self.reported_button.take() else {
            return;
        };
        let (Some(layout), Some(mode)) = (self.layout.clone(), self.mouse_mode(false)) else {
            return;
        };
        let (row, col, _) = cell_at(&layout, event.position);
        self.report(mode, button, false, false, col, row, event.modifiers);
    }

    pub(super) fn scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let line: f32 = layout.line_height.into();
        self.scroll_rest += f32::from(event.delta.pixel_delta(layout.line_height).y);
        let lines = (self.scroll_rest / line).trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_rest -= lines as f32 * line;
        let up = lines > 0;
        let count = lines.unsigned_abs().min(100) as usize;
        if let Some(mode) = self.mouse_mode(event.modifiers.shift) {
            let (row, col, _) = cell_at(&layout, event.position);
            let button = if up {
                MouseButtonCode::WheelUp
            } else {
                MouseButtonCode::WheelDown
            };
            for _ in 0..count {
                self.report(mode, button, true, false, col, row, event.modifiers);
            }
            return;
        }
        let mode = self.emulator.mode();
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            if matches!(self.phase, Phase::Open(_)) {
                let arrow = match (mode.contains(TermMode::APP_CURSOR), up) {
                    (true, true) => "\x1bOA",
                    (true, false) => "\x1bOB",
                    (false, true) => "\x1b[A",
                    (false, false) => "\x1b[B",
                };
                let _ = self.send(&arrow.repeat(count));
            }
            return;
        }
        self.emulator.scroll(lines);
        cx.notify();
    }

    fn is_inside(&self, _: &CellLayout, row: usize, col: usize) -> bool {
        let size = self.emulator.size();
        row < size.rows as usize && col < size.cols as usize
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &mut self,
        mode: TermMode,
        button: MouseButtonCode,
        pressed: bool,
        motion: bool,
        col: usize,
        row: usize,
        m: gpui_kit::Modifiers,
    ) {
        let size = self.emulator.size();
        let (col, row) = (
            col.min(size.cols as usize - 1),
            row.min(size.rows as usize - 1),
        );
        let mods = ReportModifiers {
            shift: m.shift,
            alt: m.alt,
            control: m.control,
        };
        if let Some(report) = mouse_report(mode, button, pressed, motion, col, row, mods) {
            let _ = self.send(&report);
        }
    }

    fn render_overlay(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        if self.started {
            return None;
        }
        let state = match &self.phase {
            Phase::Connecting => {
                let environment = self.environment.as_deref();
                let word = crate::connect::progress(&self.host_id, environment, cx)
                    .unwrap_or_else(|| t("workspace.status.connecting", "Connecting…"));
                EmptyState::new(word)
                    .announced()
                    .child(crate::connect::cancel_button(&self.host_id, environment))
            }
            Phase::Failed(message) => {
                EmptyState::new(t("common.connection.error", "Connection failed"))
                    .description(message.clone())
                    .child(
                        Button::new("terminal-retry")
                            .label(t("common.retry", "Retry"))
                            .on_click(cx.listener(|v, _, window, cx| v.start(window, cx))),
                    )
            }
            Phase::Cancelled => EmptyState::new(t("files.panel.notConnected", "Not connected"))
                .child(
                    Button::new("terminal-connect")
                        .label(t("files.panel.connect", "Connect"))
                        .on_click(cx.listener(|v, _, window, cx| v.start(window, cx))),
                ),
            _ => return None,
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(state)
                .into_any_element(),
        )
    }

    fn render_search(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let bar = self.search.as_ref()?;
        let theme = cx.theme();
        Some(
            div()
                .id("terminal-search")
                .key_context(SEARCH_CONTEXT)
                .on_action(cx.listener(Self::find))
                .on_action(cx.listener(Self::find_next))
                .on_action(cx.listener(Self::find_previous))
                .on_action(cx.listener(Self::close_find))
                .on_action(cx.listener(Self::insert_saved))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    div().w_64().child(
                        Input::new(&bar.input)
                            .small()
                            .prefix(Icon::new(IconName::Search).small()),
                    ),
                )
                .when(!bar.found, |d| {
                    d.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(t("terminal.search.noMatches", "No matches")),
                    )
                })
                .child(div().flex_1())
                .child(
                    Button::new("terminal-find-up")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronUp)
                        .tooltip(t("terminal.search.older", "Older match (Enter)"))
                        .on_click(cx.listener(|v, _, _, cx| v.step_search(true, cx))),
                )
                .child(
                    Button::new("terminal-find-down")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronDown)
                        .tooltip(t("terminal.search.newer", "Newer match (Shift+Enter)"))
                        .on_click(cx.listener(|v, _, _, cx| v.step_search(false, cx))),
                )
                .child(
                    Button::new("terminal-find-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .tooltip(t("terminal.search.close", "Close search (Esc)"))
                        .on_click(
                            cx.listener(|v, _, window, cx| v.close_find(&CloseFind, window, cx)),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The bar above the old scrollback while an ended tab connects again.
    fn render_reconnecting(&self, cx: &mut Context<Self>) -> Option<ConnectionBar> {
        if !self.started || self.phase != Phase::Connecting {
            return None;
        }
        let environment = self.environment.as_deref();
        let word = crate::connect::progress(&self.host_id, environment, cx)
            .unwrap_or_else(|| t("workspace.status.connecting", "Connecting…"));
        Some(
            ConnectionBar::new("terminal-reconnecting", word)
                .child(crate::connect::cancel_button(&self.host_id, environment)),
        )
    }

    fn render_banner(&self, cx: &mut Context<Self>) -> Option<ConnectionBar> {
        let Phase::Ended(reason) = &self.phase else {
            return self.render_reconnecting(cx);
        };
        let lost = *reason == CloseReason::ConnectionLost;
        let text = if let Some(jump) = self.lost_jump.as_deref().filter(|_| lost) {
            crate::connect::jump_ended_text(jump)
        } else if lost {
            t("terminal.panel.lost", "Connection lost.")
        } else {
            let reason = match reason {
                CloseReason::Exited => t("terminal.panel.reasons.exited", "The shell exited."),
                CloseReason::Closed => {
                    t("terminal.panel.reasons.closed", "The terminal was closed.")
                }
                CloseReason::ConnectionLost => t(
                    "terminal.panel.reasons.connectionLost",
                    "The connection was lost.",
                ),
            };
            tf(
                "terminal.panel.endedWith",
                "Session ended. {reason}",
                &[("reason", &reason)],
            )
        };
        Some(
            ConnectionBar::new("terminal-ended", text)
                .warning(lost)
                .child(
                    Button::new("terminal-reopen")
                        .small()
                        .outline()
                        .label(t("terminal.panel.reopen", "Reopen"))
                        .on_click(cx.listener(|v, _, window, cx| {
                            v.start(window, cx);
                            window.focus(&v.focus, cx);
                        })),
                ),
        )
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        // Closing the tab closes its shell; the host connection stays up.
        if let Phase::Open(id) = &self.phase {
            let _ = self.terminals.close(id);
        }
    }
}

fn report_button(button: MouseButton) -> Option<MouseButtonCode> {
    match button {
        MouseButton::Left => Some(MouseButtonCode::Left),
        MouseButton::Middle => Some(MouseButtonCode::Middle),
        MouseButton::Right => Some(MouseButtonCode::Right),
        _ => None,
    }
}

fn notify(title: SharedString, message: SharedString, cx: &mut App) {
    crate::ui::notify(notice::error(message).title(title), cx);
}

impl TabItem for TerminalView {
    fn tab_info(&self, _: &App) -> TabInfo {
        let n = self.number.to_string();
        TabInfo {
            title: tf("workspace.tab.terminal", "Terminal {n}", &[("n", &n)]),
            status: match &self.phase {
                Phase::Connecting => DotStatus::Connecting,
                Phase::Open(_) => DotStatus::Connected,
                Phase::Ended(CloseReason::ConnectionLost) => DotStatus::Lost,
                Phase::Failed(_) | Phase::Cancelled | Phase::Ended(_) => DotStatus::Idle,
            }
            .into(),
            host_id: Some(self.host_id.clone()),
        }
    }

    fn focus_target(&self, _: &App) -> Option<FocusHandle> {
        Some(self.focus.clone())
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let palette = Palette::from_theme(theme);
        let size = self.font_size(cx);
        let element = TerminalElement::new(
            cx.entity(),
            self.focus.clone(),
            font(mono_font(cx)),
            px(f32::from(size)),
            palette.clone(),
        );
        let grid = div()
            .id("terminal-grid")
            .relative()
            .flex_1()
            .min_h_0()
            .px_2()
            .pt_1()
            .child(element)
            .children(self.render_overlay(cx));
        // A program reading the mouse owns the right click, as in the previous app.
        let grid = if self.mouse_mode(false).is_some() {
            grid.into_any_element()
        } else {
            let focus = self.focus.clone();
            let has_selection = self.emulator.selection_text().is_some();
            let open = matches!(self.phase, Phase::Open(_));
            grid.context_menu(move |menu, _, _| {
                menu.action_context(focus.clone())
                    .menu_with_disabled(
                        t("terminal.menu.copy", "Copy"),
                        Box::new(Copy),
                        !has_selection,
                    )
                    .menu_with_disabled(t("terminal.menu.paste", "Paste"), Box::new(Paste), !open)
                    .menu(
                        t("terminal.menu.selectAll", "Select all"),
                        Box::new(SelectAll),
                    )
                    .menu(t("terminal.menu.find", "Find"), Box::new(Find))
                    .separator()
                    .menu(
                        t("terminal.menu.insertCommand", "Insert command…"),
                        Box::new(InsertCommand),
                    )
                    .menu_with_disabled(
                        t("terminal.menu.saveCommand", "Save as command…"),
                        Box::new(SaveAsCommand),
                        !has_selection,
                    )
                    .separator()
                    .menu(
                        t("terminal.menu.clear", "Clear scrollback"),
                        Box::new(ClearScrollback),
                    )
                    .separator()
                    .menu(t("terminal.menu.zoomIn", "Zoom in"), Box::new(ZoomIn))
                    .menu(t("terminal.menu.zoomOut", "Zoom out"), Box::new(ZoomOut))
                    .menu(
                        t("terminal.menu.zoomReset", "Reset zoom"),
                        Box::new(ZoomReset),
                    )
            })
            .into_any_element()
        };
        // The search bar sits outside the terminal's key context: keys typed in it never reach
        // the shell.
        let panel = div()
            .id("terminal-panel")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::clear_scrollback))
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            .on_action(cx.listener(Self::insert_saved))
            .on_action(cx.listener(Self::save_selection))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(grid);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.background)
            .text_color(palette.foreground)
            .children(self.render_banner(cx))
            .children(self.render_search(cx))
            .child(panel)
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        let _ = self.input(text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!text.is_empty()).then(|| text.to_owned());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let term = self.emulator.term();
        let cursor = term.grid().cursor.point;
        let row = cursor.line.0 + self.emulator.display_offset() as i32;
        Some(Bounds::new(
            gpui_kit::point(
                layout.origin.x + layout.cell_width * cursor.column.0 as f32,
                layout.origin.y + layout.line_height * row.max(0) as f32,
            ),
            gpui_kit::size(layout.cell_width, layout.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
