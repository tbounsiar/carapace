//! The state behind a key/value table: one pair of inputs per row. It notifies on every edit,
//! so the request tab observing it re-renders and recomputes its draft.

use carapace_core::config::model::Row;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Entity, Subscription, Window};

/// Rows of the stored definition are capped at this many.
pub const MAX_ROWS: usize = 100;

pub struct RowState {
    pub key: Entity<InputState>,
    pub value: Entity<InputState>,
    pub enabled: bool,
    _watch: [Subscription; 2],
}

pub struct KvRows {
    pub rows: Vec<RowState>,
    key_placeholder: &'static str,
}

impl KvRows {
    pub fn new(
        rows: &[Row],
        key_placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            rows: Vec::new(),
            key_placeholder,
        };
        for row in rows {
            this.push(row, window, cx);
        }
        this
    }

    fn push(&mut self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        let mut input = |value: &str, placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value.to_owned())
                    .placeholder(placeholder)
            })
        };
        let key = input(&row.name, self.key_placeholder, cx);
        let value = input(&row.value, "", cx);
        let watch = |input: &Entity<InputState>, cx: &mut Context<Self>| {
            cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            })
        };
        let _watch = [watch(&key, cx), watch(&value, cx)];
        self.rows.push(RowState {
            key,
            value,
            enabled: row.enabled,
            _watch,
        });
    }

    /// Adds an empty enabled row and focuses its key.
    pub fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows.len() >= MAX_ROWS {
            return;
        }
        let empty = Row {
            name: String::new(),
            value: String::new(),
            enabled: true,
        };
        self.push(&empty, window, cx);
        if let Some(row) = self.rows.last() {
            row.key.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Replaces every row, without moving the focus.
    pub fn set(&mut self, rows: &[Row], window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        self.append(rows, window, cx);
    }

    /// Adds `rows` after the existing ones, without moving the focus.
    pub fn append(&mut self, rows: &[Row], window: &mut Window, cx: &mut Context<Self>) {
        for row in rows {
            self.push(row, window, cx);
        }
        cx.notify();
    }

    pub fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.rows.len() {
            self.rows.remove(index);
            cx.notify();
        }
    }

    pub fn set_enabled(&mut self, index: usize, enabled: bool, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get_mut(index) {
            row.enabled = enabled;
            cx.notify();
        }
    }

    /// The rows as stored. A row with neither key nor value is left out.
    pub fn values(&self, cx: &gpui_kit::App) -> Vec<Row> {
        self.rows
            .iter()
            .map(|r| Row {
                name: r.key.read(cx).value().to_string(),
                value: r.value.read(cx).value().to_string(),
                enabled: r.enabled,
            })
            .filter(|r| !r.name.is_empty() || !r.value.is_empty())
            .collect()
    }

    pub fn enabled_count(&self, cx: &gpui_kit::App) -> usize {
        self.values(cx).iter().filter(|r| r.enabled).count()
    }
}
