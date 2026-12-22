//! The terminal state: `alacritty_terminal` fed with the shell's bytes, plus the size, selection
//! and mouse-report helpers the view needs. No GPUI here, so it is tested on its own.

use std::cell::RefCell;
use std::rc::Rc;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::{Config, Osc52, TermMode};
use alacritty_terminal::vte::ansi::{ClearMode, Handler, Processor};

use carapace_core::terminal::{MAX_COLS, MAX_ROWS};

/// Lines kept above the screen, as the previous app's xterm `scrollback`.
pub const SCROLLBACK: usize = 10_000;
pub const DEFAULT_COLS: u16 = 80;
pub const DEFAULT_ROWS: u16 = 24;
/// Matches highlighted at once: enough for a full screen, bounded for a pathological pattern.
const MAX_VISIBLE_MATCHES: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for GridSize {
    fn default() -> Self {
        Self {
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
        }
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }

    fn screen_lines(&self) -> usize {
        self.rows as usize
    }

    fn columns(&self) -> usize {
        self.cols as usize
    }
}

/// The grid that fits `width` x `height` pixels with cells of `cell_width` x `line_height`,
/// within the limits the core accepts.
pub fn grid_size(width: f32, height: f32, cell_width: f32, line_height: f32) -> GridSize {
    let fit = |space: f32, cell: f32| {
        if cell > 0.0 && space.is_finite() {
            (space / cell).floor().max(0.0) as u32
        } else {
            0
        }
    };
    GridSize {
        cols: fit(width, cell_width).clamp(2, MAX_COLS) as u16,
        rows: fit(height, line_height).clamp(1, MAX_ROWS) as u16,
    }
}

/// Collects what the emulator asks of the outside: replies to the shell.
#[derive(Clone, Default)]
pub struct Listener(Rc<RefCell<Vec<Event>>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if matches!(event, Event::PtyWrite(_) | Event::TextAreaSizeRequest(_)) {
            self.0.borrow_mut().push(event);
        }
    }
}

pub struct Emulator {
    term: Term<Listener>,
    parser: Processor,
    events: Listener,
    size: GridSize,
    /// Pixel size of one cell, for size reports (`CSI 14 t`).
    cell: (u16, u16),
    /// The scrollback search: its pattern and the match last jumped to.
    search: Option<RegexSearch>,
    current: Option<Match>,
}

impl Emulator {
    pub fn new(size: GridSize) -> Self {
        let events = Listener::default();
        let config = Config {
            scrolling_history: SCROLLBACK,
            // The previous app had no OSC 52: a remote program cannot read or set the clipboard.
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &size, events.clone()),
            parser: Processor::new(),
            events,
            size,
            cell: (8, 16),
            search: None,
            current: None,
        }
    }

    pub fn term(&self) -> &Term<Listener> {
        &self.term
    }

    pub fn size(&self) -> GridSize {
        self.size
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// Feeds shell output; returns the replies the emulator owes the shell (device status,
    /// size reports), in order.
    pub fn advance(&mut self, bytes: &[u8]) -> Vec<String> {
        let history = self.term.grid().history_size();
        let alt_screen = self.mode().contains(TermMode::ALT_SCREEN);
        self.parser.advance(&mut self.term, bytes);
        self.follow_current_match(history, alt_screen);
        let window = WindowSize {
            num_lines: self.size.rows,
            num_cols: self.size.cols,
            cell_width: self.cell.0,
            cell_height: self.cell.1,
        };
        self.events
            .0
            .borrow_mut()
            .drain(..)
            .filter_map(|event| match event {
                Event::PtyWrite(text) => Some(text),
                Event::TextAreaSizeRequest(format) => Some(format(window)),
                _ => None,
            })
            .collect()
    }

    /// Returns whether the grid changed.
    pub fn resize(&mut self, size: GridSize) -> bool {
        if size == self.size {
            return false;
        }
        self.size = size;
        self.term.resize(size);
        // Reflow moves the text: the match is found again from the bottom on the next step.
        self.current = None;
        true
    }

    pub fn set_cell_size(&mut self, width: f32, height: f32) {
        self.cell = (width.round() as u16, height.round() as u16);
    }

    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_page(&mut self, up: bool) {
        self.term
            .scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// The grid point under viewport cell (`row`, `col`), and the half of the cell.
    pub fn point_at(&self, row: usize, col: usize, right_half: bool) -> (Point, Side) {
        let line = Line(row.min(self.size.rows as usize - 1) as i32) - self.display_offset();
        let col = Column(col.min(self.size.cols as usize - 1));
        (
            Point::new(line, col),
            if right_half { Side::Right } else { Side::Left },
        )
    }

    /// Starts a selection: 1 click by character, 2 by word, 3 by line.
    pub fn start_selection(&mut self, point: Point, side: Side, clicks: usize) {
        let ty = match clicks {
            0 | 1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(ty, point, side));
    }

    pub fn extend_selection(&mut self, point: Point, side: Side) {
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    /// Selects from the top of the scrollback to the last line with text or the cursor, so a
    /// copy does not end with the screen's blank rows.
    pub fn select_all(&mut self) {
        let start = Point::new(self.term.topmost_line(), Column(0));
        let grid = self.term.grid();
        let mut last = self.term.bottommost_line();
        while last > grid.cursor.point.line && grid[last].is_clear() {
            last -= 1;
        }
        let end = Point::new(last, self.term.last_column());
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    /// The selected text; `None` when nothing (or only an empty range) is selected.
    pub fn selection_text(&self) -> Option<String> {
        self.term
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    /// Clears the scrollback locally; nothing is sent to the shell and the screen stays.
    pub fn clear_scrollback(&mut self) {
        self.term.clear_screen(ClearMode::Saved);
        self.current = None;
    }

    /// Sets the text searched for in the scrollback, taken literally. An empty `query` ends the
    /// search. Returns whether a match was found, jumping to the nearest one above the bottom.
    pub fn set_search(&mut self, query: &str) -> bool {
        self.current = None;
        self.search = if query.is_empty() {
            None
        } else {
            RegexSearch::new(&literal_pattern(query)).ok()
        };
        self.search.is_some() && self.find(true)
    }

    /// Jumps to the next match, `up` towards older output; wraps around at either end. Returns
    /// whether there is any match.
    pub fn find(&mut self, up: bool) -> bool {
        let Some(regex) = self.search.as_mut() else {
            return false;
        };
        let term = &self.term;
        let origin = match (&self.current, up) {
            (Some(m), true) => m.start().sub(term, Boundary::None, 1),
            (Some(m), false) => m.start().add(term, Boundary::None, 1),
            (None, true) => Point::new(term.bottommost_line(), term.last_column()),
            (None, false) => Point::new(term.topmost_line(), Column(0)),
        };
        let direction = if up {
            Direction::Left
        } else {
            Direction::Right
        };
        self.current = term.search_next(regex, origin, direction, Side::Left, None);
        if let Some(m) = &self.current {
            let start = *m.start();
            self.term.scroll_to_point(start);
        }
        self.current.is_some()
    }

    pub fn current_match(&self) -> Option<&Match> {
        self.current.as_ref()
    }

    /// The matches on screen, top to bottom.
    pub fn visible_matches(&mut self) -> Vec<Match> {
        let Some(regex) = self.search.as_mut() else {
            return Vec::new();
        };
        let offset = self.term.grid().display_offset() as i32;
        let start = Point::new(Line(-offset), Column(0));
        let end = Point::new(
            Line(self.size.rows as i32 - 1 - offset),
            self.term.last_column(),
        );
        RegexIter::new(start, end, Direction::Right, &self.term, regex)
            .take(MAX_VISIBLE_MATCHES)
            .collect()
    }

    /// Keeps the current match on its text while output scrolls it into the history: lines
    /// there are numbered from the screen's top, so each line pushed into the history shifts it
    /// up by one. The match is dropped whenever that count is unknown or the text moved another
    /// way: the history was already full (it stops growing while lines keep scrolling), it
    /// shrank (`clear`, `reset`), the screen switched to or from the alternate screen (less,
    /// vim), or the text under the match changed.
    fn follow_current_match(&mut self, history_before: usize, alt_screen_before: bool) {
        let Some(m) = self.current.take() else {
            return;
        };
        let history = self.term.grid().history_size();
        let alt_screen = self.mode().contains(TermMode::ALT_SCREEN);
        if history < history_before
            || history_before >= SCROLLBACK
            || alt_screen != alt_screen_before
        {
            return;
        }
        let pushed = (history - history_before) as i32;
        let (mut start, mut end) = m.into_inner();
        start.line -= pushed;
        end.line -= pushed;
        if start.line < self.term.topmost_line() || end.line > self.term.bottommost_line() {
            return;
        }
        let Some(regex) = self.search.as_mut() else {
            return;
        };
        if self.term.regex_search_right(regex, start, end) == Some(start..=end) {
            self.current = Some(start..=end);
        }
    }
}

/// `text` as a regex matching it literally.
fn literal_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButtonCode {
    Left = 0,
    Middle = 1,
    Right = 2,
    /// Motion with no button held.
    None = 3,
    WheelUp = 64,
    WheelDown = 65,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ReportModifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

/// The report for a mouse event at viewport cell (`col`, `row`), in the encoding `mode` asked for
/// (SGR, UTF-8 or X10). `None` when X10 cannot encode the position.
pub fn mouse_report(
    mode: TermMode,
    button: MouseButtonCode,
    pressed: bool,
    motion: bool,
    col: usize,
    row: usize,
    mods: ReportModifiers,
) -> Option<String> {
    let mut code = button as u32;
    if mods.shift {
        code += 4;
    }
    if mods.alt {
        code += 8;
    }
    if mods.control {
        code += 16;
    }
    if motion {
        code += 32;
    }
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if pressed { 'M' } else { 'm' };
        return Some(format!("\x1b[<{code};{};{}{end}", col + 1, row + 1));
    }
    if !pressed {
        // X10 and UTF-8 reports cannot say which button was released.
        code = (code & !3) | 3;
    }
    let limit = if mode.contains(TermMode::UTF8_MOUSE) {
        2015
    } else {
        223
    };
    if col + 1 > limit || row + 1 > limit {
        return None;
    }
    let encode = |n: u32| char::from_u32(32 + n);
    let mut out = String::from("\x1b[M");
    out.push(encode(code)?);
    out.push(encode(col as u32 + 1)?);
    out.push(encode(row as u32 + 1)?);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_text(emulator: &Emulator) -> String {
        let term = emulator.term();
        let mut out = String::new();
        for row in 0..emulator.size().rows as i32 {
            let line = &term.grid()[Line(row)];
            let text: String = (0..emulator.size().cols as usize)
                .map(|c| line[Column(c)].c)
                .collect();
            out.push_str(text.trim_end());
            out.push('\n');
        }
        out
    }

    #[test]
    fn grid_size_fits_the_area_within_the_core_limits() {
        assert_eq!(
            grid_size(800.0, 480.0, 8.0, 16.0),
            GridSize {
                cols: 100,
                rows: 30
            }
        );
        assert_eq!(
            grid_size(805.0, 495.0, 8.0, 16.0),
            GridSize {
                cols: 100,
                rows: 30
            }
        );
        assert_eq!(
            grid_size(0.0, 0.0, 8.0, 16.0),
            GridSize { cols: 2, rows: 1 }
        );
        assert_eq!(
            grid_size(1e6, 1e6, 8.0, 16.0),
            GridSize {
                cols: MAX_COLS as u16,
                rows: MAX_ROWS as u16
            }
        );
        assert_eq!(
            grid_size(100.0, 100.0, 0.0, 0.0),
            GridSize { cols: 2, rows: 1 }
        );
    }

    #[test]
    fn output_lands_in_the_grid_with_colors_and_modes() {
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 3 });
        emulator.advance(b"hello\r\n\x1b[1;31mred\x1b[0m\x1b[?1h\x1b[?2004h");
        assert_eq!(screen_text(&emulator), "hello\nred\n\n");
        let mode = emulator.mode();
        assert!(mode.contains(TermMode::APP_CURSOR));
        assert!(mode.contains(TermMode::BRACKETED_PASTE));
    }

    #[test]
    fn scrollback_keeps_lines_above_the_screen() {
        let mut emulator = Emulator::new(GridSize { cols: 10, rows: 2 });
        for i in 0..5 {
            emulator.advance(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(emulator.term().grid().history_size(), 4);
        emulator.scroll(2);
        assert_eq!(emulator.display_offset(), 2);
        emulator.scroll_to_bottom();
        assert_eq!(emulator.display_offset(), 0);
        emulator.clear_scrollback();
        assert_eq!(emulator.term().grid().history_size(), 0);
    }

    #[test]
    fn device_status_requests_are_answered() {
        let mut emulator = Emulator::new(GridSize { cols: 10, rows: 5 });
        let replies = emulator.advance(b"ab\x1b[6n");
        assert_eq!(replies, vec!["\x1b[1;3R".to_owned()]);
    }

    #[test]
    fn resize_changes_the_grid_once() {
        let mut emulator = Emulator::new(GridSize::default());
        assert!(emulator.resize(GridSize {
            cols: 100,
            rows: 40
        }));
        assert!(!emulator.resize(GridSize {
            cols: 100,
            rows: 40
        }));
        assert_eq!(emulator.term().columns(), 100);
        assert_eq!(emulator.term().screen_lines(), 40);
    }

    #[test]
    fn selections_by_character_word_line_and_all() {
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 3 });
        emulator.advance(b"echo hello world\r\nnext");
        let (p, s) = emulator.point_at(0, 6, false);
        emulator.start_selection(p, s, 2);
        assert_eq!(emulator.selection_text().as_deref(), Some("hello"));
        emulator.start_selection(p, s, 3);
        assert_eq!(
            emulator.selection_text().as_deref(),
            Some("echo hello world\n")
        );
        let (start, side) = emulator.point_at(0, 0, false);
        emulator.start_selection(start, side, 1);
        let (end, side) = emulator.point_at(0, 3, true);
        emulator.extend_selection(end, side);
        assert_eq!(emulator.selection_text().as_deref(), Some("echo"));
        emulator.select_all();
        assert_eq!(
            emulator.selection_text().as_deref(),
            Some("echo hello world\nnext")
        );
        emulator.clear_selection();
        assert_eq!(emulator.selection_text(), None);
    }

    #[test]
    fn select_all_stops_at_the_last_text_or_the_cursor() {
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 10 });
        emulator.advance(b"one\r\n\r\ntwo\r\n$ ");
        emulator.select_all();
        assert_eq!(emulator.selection_text().as_deref(), Some("one\n\ntwo\n$"));
        // Text below the cursor (a full-screen program) is kept.
        emulator.advance(b"\x1b[8;1Hlow\x1b[1;1H");
        emulator.select_all();
        let text = emulator.selection_text().unwrap();
        assert!(text.ends_with("low"), "{text:?}");
        // The cursor on blank rows keeps them: they are where the user is typing.
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 10 });
        emulator.advance(b"top\r\n\r\n\r\n");
        emulator.select_all();
        assert_eq!(emulator.selection_text().as_deref(), Some("top\n\n\n"));
    }

    #[test]
    fn mouse_reports_in_sgr_and_x10() {
        let none = ReportModifiers::default();
        let sgr = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            mouse_report(sgr, MouseButtonCode::Left, true, false, 4, 1, none).as_deref(),
            Some("\x1b[<0;5;2M")
        );
        assert_eq!(
            mouse_report(sgr, MouseButtonCode::Left, false, false, 4, 1, none).as_deref(),
            Some("\x1b[<0;5;2m")
        );
        let ctrl = ReportModifiers {
            control: true,
            ..none
        };
        assert_eq!(
            mouse_report(sgr, MouseButtonCode::WheelUp, true, false, 0, 0, ctrl).as_deref(),
            Some("\x1b[<80;1;1M")
        );
        let x10 = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            mouse_report(x10, MouseButtonCode::Left, true, false, 0, 0, none).as_deref(),
            Some("\x1b[M !!")
        );
        assert_eq!(
            mouse_report(x10, MouseButtonCode::Left, false, false, 0, 0, none).as_deref(),
            Some("\x1b[M#!!")
        );
        assert_eq!(
            mouse_report(x10, MouseButtonCode::Left, true, false, 300, 0, none),
            None
        );
    }

    fn match_text(emulator: &Emulator) -> Option<String> {
        let m = emulator.current_match()?;
        Some(emulator.term().bounds_to_string(*m.start(), *m.end()))
    }

    #[test]
    fn search_walks_the_scrollback_up_and_down_and_wraps() {
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 3 });
        emulator.advance(b"error one\r\nok\r\nError two\r\nok\r\nerror three\r\n$ ");
        assert!(emulator.set_search("error"));
        assert_eq!(match_text(&emulator).as_deref(), Some("error"));
        assert_eq!(emulator.current_match().unwrap().start().line, Line(1));
        assert!(emulator.find(true));
        assert_eq!(match_text(&emulator).as_deref(), Some("Error"));
        assert_eq!(emulator.current_match().unwrap().start().line, Line(-1));
        assert!(emulator.find(true));
        assert_eq!(emulator.current_match().unwrap().start().line, Line(-3));
        // The view follows the match into the history.
        assert_eq!(emulator.display_offset(), 3);
        assert!(emulator.find(true), "wraps to the bottom");
        assert_eq!(emulator.current_match().unwrap().start().line, Line(1));
        assert!(emulator.find(false), "wraps to the top");
        assert_eq!(emulator.current_match().unwrap().start().line, Line(-3));
        assert!(emulator.find(false));
        assert_eq!(match_text(&emulator).as_deref(), Some("Error"));
    }

    #[test]
    fn search_is_literal_and_case_sensitive_only_with_capitals() {
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 3 });
        emulator.advance(b"a.b axb [x]\r\nError");
        assert!(emulator.set_search("a.b"));
        assert_eq!(emulator.current_match().unwrap().start().column, Column(0));
        emulator.find(true);
        assert_eq!(emulator.current_match().unwrap().start().column, Column(0));
        assert!(emulator.set_search("[x]"));
        assert!(emulator.set_search("error"));
        assert!(!emulator.set_search("ERROR"));
        assert_eq!(emulator.current_match(), None);
        assert!(!emulator.set_search(""));
        assert!(emulator.visible_matches().is_empty());
    }

    #[test]
    fn visible_matches_cover_the_screen_and_follow_new_output() {
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 3 });
        emulator.advance(b"foo foo\r\nbar\r\nfoo");
        assert!(emulator.set_search("foo"));
        assert_eq!(emulator.visible_matches().len(), 3);
        let before = emulator.current_match().cloned().unwrap();
        assert_eq!(before.start().line, Line(2));
        emulator.advance(b"\r\nnext\r\n");
        let after = emulator.current_match().cloned().unwrap();
        assert_eq!(after.start().line, Line(0));
        assert_eq!(match_text(&emulator).as_deref(), Some("foo"));
        // The text under the match changed: no stale highlight.
        emulator.advance(b"\x1b[1;1Hxxx");
        assert_eq!(emulator.current_match(), None);
    }

    #[test]
    fn the_match_is_dropped_when_the_history_shrinks_or_the_screen_switches() {
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 3 });
        // A deep history with the match just above the screen: once the history is gone, the
        // old position would be below the last row.
        emulator.advance(&b"x\r\n".repeat(9));
        emulator.advance(b"foo\r\n1\r\n2\r\n3");
        assert!(emulator.set_search("foo"));
        assert_eq!(emulator.current_match().unwrap().start().line, Line(-1));
        // less, vim, htop: the alternate screen has no history.
        emulator.advance(b"\x1b[?1049h");
        assert_eq!(emulator.current_match(), None);
        assert!(emulator.visible_matches().is_empty());
        emulator.advance(b"\x1b[?1049l");
        assert!(emulator.find(true));
        assert_eq!(emulator.current_match().unwrap().start().line, Line(-1));
        // `clear` erases the scrollback.
        emulator.advance(b"\x1b[3J");
        assert_eq!(emulator.current_match(), None);
        assert!(!emulator.find(true));
        emulator.advance(b"foo\r\nx\r\ny\r\nz");
        assert!(emulator.find(true));
        // `reset` (RIS) as well.
        emulator.advance(b"\x1bc");
        assert_eq!(emulator.current_match(), None);
        emulator.advance(b"a\r\nb\r\nc\r\nd\r\n");
        assert!(emulator.visible_matches().is_empty());
    }

    #[test]
    fn the_match_is_dropped_once_the_history_is_full() {
        let mut emulator = Emulator::new(GridSize { cols: 20, rows: 3 });
        let mut fill = Vec::new();
        for _ in 0..SCROLLBACK + 10 {
            fill.extend_from_slice(b"same\r\n");
        }
        emulator.advance(&fill);
        assert_eq!(emulator.term().grid().history_size(), SCROLLBACK);
        assert!(emulator.set_search("same"));
        emulator.advance(b"same\r\nsame\r\n");
        // Lines scrolled without growing the history: the old position would be wrong.
        assert_eq!(emulator.current_match(), None);
        assert!(emulator.find(true));
    }
}
