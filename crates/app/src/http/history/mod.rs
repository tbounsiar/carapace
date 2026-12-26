//! The history of a request, shown in place of its response: the list of its sends, then one
//! entry. The store is `carapace_core::http::history`; every call to it runs off the UI thread.

mod render;
mod settings;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use carapace_core::config::HistoryMode;
use carapace_core::http::format as pretty;
use carapace_core::http::history::{Detail, HistoryError, Row, StoredBody};
use chrono::{Local, TimeZone as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::EditorState;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable, Global,
    KeyBinding, ParentElement as _, ScrollStrategy, SharedString, Styled as _, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, actions, div,
};

use super::view::{RequestView, ResponseTab};
use crate::backend::BackendExt as _;
use crate::i18n::{t, tf};
pub use settings::settings_group;

actions!(
    request_history,
    [
        /// Selects the previous entry.
        PreviousEntry,
        /// Selects the next entry.
        NextEntry,
        /// Selects the newest entry.
        FirstEntry,
        /// Selects the oldest entry.
        LastEntry,
        /// Opens the selected entry.
        OpenEntry,
        /// Asks to delete the selected or open entry.
        DeleteEntry,
        /// Back to the list, or to the response.
        Back,
    ]
);

const CONTEXT: &str = "RequestHistory";
/// A load shorter than this shows nothing.
const LOADING_DELAY: Duration = Duration::from_millis(200);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", PreviousEntry, Some(CONTEXT)),
        KeyBinding::new("down", NextEntry, Some(CONTEXT)),
        KeyBinding::new("home", FirstEntry, Some(CONTEXT)),
        KeyBinding::new("end", LastEntry, Some(CONTEXT)),
        KeyBinding::new("enter", OpenEntry, Some(CONTEXT)),
        KeyBinding::new("delete", DeleteEntry, Some(CONTEXT)),
        KeyBinding::new("escape", Back, Some(CONTEXT)),
    ]);
}

enum Listing {
    /// `slow` once it is worth saying.
    Loading {
        slow: bool,
    },
    Ready(Vec<Row>),
    Failed(HistoryError),
}

enum Opened {
    Loading { slow: bool },
    Ready(Box<Detail>),
    Failed(HistoryError),
}

struct Entry {
    row: Row,
    detail: Opened,
    tab: ResponseTab,
    /// The stored body once formatted.
    formatted: Option<String>,
}

pub struct HistoryView {
    request: WeakEntity<RequestView>,
    request_id: String,
    list: Listing,
    selected: usize,
    entry: Option<Entry>,
    pretty: bool,
    body: Entity<EditorState>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    load: Task<()>,
    slow: Task<()>,
    open: Task<()>,
    _watch: [Subscription; 2],
}

/// Set after a change that other open histories have to show.
#[derive(Default)]
struct Emptied;

impl Global for Emptied {}

impl Focusable for HistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl HistoryView {
    pub fn new(
        request: &Entity<RequestView>,
        request_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut this = Self {
            request: request.downgrade(),
            request_id,
            list: Listing::Loading { slow: false },
            selected: 0,
            entry: None,
            pretty: true,
            body: cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("json")
                    .line_number(true)
            }),
            focus,
            scroll: UniformListScrollHandle::new(),
            load: Task::ready(()),
            slow: Task::ready(()),
            open: Task::ready(()),
            _watch: [
                // Whether an entry is what the editor holds.
                cx.observe(request, |_, _, cx| cx.notify()),
                cx.observe_global::<Emptied>(|this, cx| {
                    this.entry = None;
                    this.reload(cx);
                }),
            ],
        };
        this.wait_for_list(cx);
        this.reload(cx);
        this
    }

    fn wait_for_list(&mut self, cx: &mut Context<Self>) {
        self.list = Listing::Loading { slow: false };
        self.say_when_slow(cx);
    }

    fn say_when_slow(&mut self, cx: &mut Context<Self>) {
        self.slow = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOADING_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if let Listing::Loading { slow } = &mut this.list {
                    *slow = true;
                }
                if let Some(Entry {
                    detail: Opened::Loading { slow },
                    ..
                }) = &mut this.entry
                {
                    *slow = true;
                }
                cx.notify();
            });
        });
    }

    /// Reads the list again, keeping the selected entry selected.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let history = cx.backend().history.clone();
        let id = self.request_id.clone();
        let reading = cx.backend().blocking(move || history.list(&id));
        self.load = cx.spawn(async move |this, cx| {
            let result = reading.await.unwrap_or(Err(HistoryError::Disk));
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(rows) => {
                        let kept = this.selected_row().map(|r| r.id.clone());
                        this.selected = kept
                            .and_then(|id| rows.iter().position(|r| r.id == id))
                            .unwrap_or(this.selected)
                            .min(rows.len().saturating_sub(1));
                        this.list = Listing::Ready(rows);
                    }
                    Err(e) => this.list = Listing::Failed(e),
                }
                cx.notify();
            });
        });
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        self.wait_for_list(cx);
        self.reload(cx);
        cx.notify();
    }

    fn rows(&self) -> &[Row] {
        match &self.list {
            Listing::Ready(rows) => rows,
            _ => &[],
        }
    }

    fn selected_row(&self) -> Option<&Row> {
        self.rows().get(self.selected)
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.entry.is_some() || self.rows().is_empty() {
            return;
        }
        self.selected = ix.min(self.rows().len() - 1);
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Opens the entry at `ix`; one that cannot be read stays in the list.
    fn open_entry(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.select(ix, cx);
        let Some(row) = self.rows().get(ix).filter(|r| r.summary.is_some()).cloned() else {
            return;
        };
        self.load_entry(row, window, cx);
    }

    fn load_entry(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let id = row.id.clone();
        self.entry = Some(Entry {
            row,
            detail: Opened::Loading { slow: false },
            tab: ResponseTab::Request,
            formatted: None,
        });
        self.say_when_slow(cx);
        cx.notify();
        let history = cx.backend().history.clone();
        let reading = cx.backend().blocking(move || history.detail(&id));
        self.open = cx.spawn_in(window, async move |this, cx| {
            let result = reading.await.unwrap_or(Err(HistoryError::Disk));
            let body = this
                .update_in(cx, |this, window, cx| this.opened(result, window, cx))
                .ok()
                .flatten();
            let Some((text, content_type)) = body else {
                return;
            };
            let formatted = cx
                .background_executor()
                .spawn(async move {
                    let format = pretty::detect(content_type.as_deref(), &text)?;
                    pretty::pretty(format, &text)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(entry) = &mut this.entry {
                    entry.formatted = formatted;
                }
                this.show_body(window, cx);
            });
        });
    }

    /// Shows what was read; the body text to format, with its content type, when there is one.
    fn opened(
        &mut self,
        result: Result<Detail, HistoryError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(String, Option<String>)> {
        let entry = self.entry.as_mut()?;
        let mut body = None;
        match result {
            Ok(detail) => {
                if let Some(StoredBody::Text {
                    text, content_type, ..
                }) = detail.response.as_ref().map(|r| &r.body)
                {
                    body = Some((text.clone(), content_type.clone()));
                    entry.tab = ResponseTab::Body;
                }
                entry.detail = Opened::Ready(Box::new(detail));
            }
            // Deleted meanwhile, from another window or past the limits.
            Err(HistoryError::NotFound) => {
                self.entry = None;
                self.reload(cx);
            }
            Err(e) => entry.detail = Opened::Failed(e),
        }
        self.show_body(window, cx);
        body
    }

    fn stored_text(&self) -> Option<&str> {
        let Opened::Ready(detail) = &self.entry.as_ref()?.detail else {
            return None;
        };
        match &detail.response.as_ref()?.body {
            StoredBody::Text { text, .. } => Some(text),
            _ => None,
        }
    }

    fn show_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let formatted = self.entry.as_ref().and_then(|e| e.formatted.as_ref());
        let text = match formatted.filter(|_| self.pretty) {
            Some(text) => text.clone(),
            None => self.stored_text().unwrap_or_default().to_owned(),
        };
        self.body
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        cx.notify();
    }

    fn copy_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.stored_text().map(str::to_owned) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.push_notification(
            Notification::success(t("requests.response.copied", "Body copied")),
            cx,
        );
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.entry.take().is_some() {
            self.open = Task::ready(());
            self.show_body(window, cx);
            self.focus.focus(window, cx);
            return;
        }
        let request = self.request.clone();
        // The request drops this view.
        window.defer(cx, move |window, cx| {
            let _ = request.update(cx, |r, cx| r.close_history(window, cx));
        });
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Entry {
            row,
            detail: Opened::Ready(detail),
            ..
        }) = &self.entry
        else {
            return;
        };
        let environment = row
            .summary
            .as_ref()
            .and_then(|s| s.environment.as_ref())
            .map(|e| (e.id.clone(), e.name.clone()));
        let (definition, at) = (detail.definition.clone(), row.at);
        let _ = self.request.update(cx, |r, cx| {
            r.restore(definition, at, environment, window, cx)
        });
    }

    /// Asks, then deletes the open entry or the selected one.
    fn ask_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = match &self.entry {
            Some(entry) => Some(&entry.row),
            None => self.selected_row(),
        };
        let Some((id, at)) = row.map(|r| (r.id.clone(), r.at)) else {
            return;
        };
        let this = cx.entity().downgrade();
        confirm(
            t("history.deleteConfirm.title", "Delete this entry?"),
            tf(
                "history.deleteConfirm.text",
                "The entry of {time} will be deleted. This cannot be undone.",
                &[("time", &when(at))],
            ),
            t("common.delete", "Delete"),
            move |window, cx| {
                let id = id.clone();
                let _ = this.update(cx, |this, cx| {
                    this.focus.focus(window, cx);
                    let history = cx.backend().history.clone();
                    this.change(
                        Some(id.clone()),
                        move || history.delete(&id),
                        || t("history.deleteFailed", "Entry not deleted"),
                        window,
                        cx,
                    );
                });
            },
            window,
            cx,
        );
    }

    fn ask_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.request.upgrade().map(|r| r.read(cx).name(cx)) else {
            return;
        };
        let this = cx.entity().downgrade();
        confirm(
            tf(
                "history.clearConfirm.title",
                "Clear the history of {name}?",
                &[("name", &name)],
            ),
            tf(
                "history.clearConfirm.text",
                "{count, plural, one {# entry} other {# entries}} will be deleted. The request itself is kept. This cannot be undone.",
                &[("count", &self.rows().len().to_string())],
            ),
            t("history.clearConfirm.yes", "Clear"),
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.focus.focus(window, cx);
                    let history = cx.backend().history.clone();
                    let id = this.request_id.clone();
                    this.change(
                        None,
                        move || history.forget(&[id]),
                        || t("history.clearFailed", "History not cleared"),
                        window,
                        cx,
                    );
                });
            },
            window,
            cx,
        );
    }

    fn ask_start_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        confirm(
            t("history.startNewConfirm.title", "Start a new history?"),
            t(
                "history.startNewConfirm.text",
                "The current history file will be deleted. Your requests are kept. This cannot be undone.",
            ),
            t("history.startNewConfirm.yes", "Delete and start new"),
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.focus.focus(window, cx);
                    let history = cx.backend().history.clone();
                    this.change(
                        None,
                        move || history.start_new(),
                        || t("history.clearFailed", "History not cleared"),
                        window,
                        cx,
                    );
                });
            },
            window,
            cx,
        );
    }

    /// Runs a change of the store that removes `entry`, or every one, then goes back to the
    /// list as it is now.
    fn change(
        &mut self,
        entry: Option<String>,
        work: impl FnOnce() -> Result<(), HistoryError> + Send + 'static,
        failed: fn() -> SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let working = cx.backend().blocking(work);
        cx.spawn_in(window, async move |this, cx| {
            let result = working.await.unwrap_or(Err(HistoryError::Disk));
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    // Another entry may have been opened since.
                    Ok(()) => match entry {
                        Some(id) if this.entry.as_ref().is_some_and(|e| e.row.id != id) => {}
                        Some(_) => this.entry = None,
                        None => cx.set_global(Emptied),
                    },
                    Err(e) => window
                        .push_notification(Notification::error(problem(e).1).title(failed()), cx),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn on_previous(&mut self, _: &PreviousEntry, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.saturating_sub(1), cx);
    }

    fn on_next(&mut self, _: &NextEntry, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected + 1, cx);
    }

    fn on_first(&mut self, _: &FirstEntry, _: &mut Window, cx: &mut Context<Self>) {
        self.select(0, cx);
    }

    fn on_last(&mut self, _: &LastEntry, _: &mut Window, cx: &mut Context<Self>) {
        self.select(usize::MAX, cx);
    }

    fn on_open(&mut self, _: &OpenEntry, window: &mut Window, cx: &mut Context<Self>) {
        // Enter on a button of the view is the button's.
        if self.entry.is_some() || !self.focus.is_focused(window) {
            cx.propagate();
            return;
        }
        self.open_entry(self.selected, window, cx);
    }

    fn on_delete(&mut self, _: &DeleteEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_delete(window, cx);
    }

    fn on_back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        self.back(window, cx);
    }
}

fn mode(cx: &App) -> HistoryMode {
    crate::settings::try_get(cx)
        .and_then(|s| s.request_history)
        .unwrap_or_default()
}

/// The time of today, else the date and time as the file list writes them.
pub(super) fn when(ms: i64) -> String {
    let Some(at) = Local.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    if at.date_naive() == Local::now().date_naive() {
        at.format("%H:%M:%S").to_string()
    } else {
        at.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// Title and text for a history that does not open, or a change that failed.
fn problem(e: HistoryError) -> (SharedString, SharedString) {
    let unreadable = || t("history.error.unreadable.title", "History cannot be read");
    match e {
        HistoryError::Busy => (
            t("history.error.busy.title", "History is in use"),
            t(
                "history.error.busy.text",
                "Another Carapace window is using it. Close it, then retry.",
            ),
        ),
        HistoryError::Locked => (
            t("history.error.locked.title", "History is locked"),
            t(
                "history.error.locked.text",
                "The system keychain that holds its key is not available. Unlock it, then retry.",
            ),
        ),
        HistoryError::NoKey => (
            unreadable(),
            t(
                "history.error.noKey",
                "Its key is no longer in the system keychain, or this folder comes from another computer.",
            ),
        ),
        HistoryError::Newer => (
            t(
                "history.error.newer.title",
                "History was written by a newer version",
            ),
            t("history.error.newer.text", "Update Carapace to read it."),
        ),
        HistoryError::Damaged | HistoryError::Unreadable | HistoryError::NotFound => (
            unreadable(),
            t(
                "history.error.damaged",
                "The file history.db is damaged. Your requests are not affected.",
            ),
        ),
        HistoryError::Disk | HistoryError::Skipped => (
            unreadable(),
            t(
                "history.error.disk",
                "The file history.db could not be read or written.",
            ),
        ),
    }
}

/// The line under a response that is not in the history. `None` when there is nothing to say.
pub(super) fn not_recorded(e: HistoryError) -> Option<SharedString> {
    let reason = match e {
        HistoryError::Skipped => return None,
        HistoryError::Busy => t("history.reason.busy", "another Carapace window is using it"),
        HistoryError::Locked => t(
            "history.reason.locked",
            "the system keychain is not available",
        ),
        HistoryError::Disk => t("history.reason.disk", "the file could not be written"),
        HistoryError::NoKey
        | HistoryError::Damaged
        | HistoryError::Newer
        | HistoryError::NotFound
        | HistoryError::Unreadable => t(
            "history.reason.unreadable",
            "the history file cannot be read",
        ),
    };
    Some(tf(
        "history.notRecorded",
        "Not added to history: {reason}",
        &[("reason", &reason)],
    ))
}

/// Asks before something that cannot be undone. The focus starts on Cancel, and Enter acts
/// only on the button that has it.
pub(super) fn confirm(
    title: SharedString,
    text: SharedString,
    yes: SharedString,
    act: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (keep, go) = (cx.focus_handle(), cx.focus_handle());
    let first = Cell::new(true);
    // After the dialog closes, so the focus ends where `act` puts it.
    let act = Rc::new(act);
    let act = Rc::new(move |window: &mut Window, cx: &mut App| {
        let act = act.clone();
        window.defer(cx, move |window, cx| act(window, cx));
    });
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            keep.focus(window, cx);
        }
        let (clicked, entered, on_yes) = (act.clone(), act.clone(), go.clone());
        dialog
            .title(title.clone())
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text.clone()),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("history-confirm-cancel")
                            .label(t("common.cancel", "Cancel"))
                            .track_focus(&keep)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("history-confirm")
                            .danger()
                            .label(yes.clone())
                            .track_focus(&go)
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                clicked(window, cx);
                            }),
                    ),
            )
            .on_ok(move |_, window, cx| {
                if on_yes.is_focused(window) {
                    entered(window, cx);
                }
                true
            })
    });
}

/// The sentence a delete confirmation adds when `requests` have history. It is read off the UI
/// thread, so it may come after the dialog opened.
pub fn deleted_with(
    requests: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) -> Rc<RefCell<String>> {
    let sentence = Rc::new(RefCell::new(String::new()));
    if requests.is_empty() {
        return sentence;
    }
    let history = cx.backend().history.clone();
    let counting = cx.backend().blocking(move || history.count(&requests));
    let shown = sentence.clone();
    window
        .spawn(cx, async move |cx| {
            let Some(Ok(count @ 1..)) = counting.await else {
                return;
            };
            let _ = cx.update(|window, _| {
                *shown.borrow_mut() = format!(
                    " {}",
                    tf(
                        "history.deletedWith",
                        "{count, plural, one {Its # history entry is deleted too.} other {Its # history entries are deleted too.}}",
                        &[("count", &count.to_string())],
                    )
                );
                window.refresh();
            });
        })
        .detach();
    sentence
}

/// Deletes the history of deleted requests. What fails here is deleted at the next start.
pub fn forget(requests: Vec<String>, cx: &App) {
    if requests.is_empty() {
        return;
    }
    let history = cx.backend().history.clone();
    drop(cx.backend().blocking(move || {
        if let Err(e) = history.forget(&requests) {
            log::warn!("the history of deleted requests was not removed: {e}");
        }
    }));
}
