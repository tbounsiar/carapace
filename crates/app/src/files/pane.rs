//! One side of a files tab: a directory listing with its path bar, toolbar, multi-selection,
//! keyboard navigation, context menus, and drag and drop to the other pane.

use std::ops::Range;

use carapace_core::error::CommandError;
use carapace_core::files::{EntryKind, FileEntry, Listing};
use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
};
use gpui_kit::{
    App, AppContext as _, ClickEvent, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _,
    Render, Role, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    UniformListScrollHandle, Window, actions, div, prelude::FluentBuilder as _, uniform_list,
};

use super::dialogs;
use super::listing::{self, SortDirection, SortKey};
use super::path::{Side, crumbs, up_target};
use super::selection::Selection;
use super::source::Source;
use super::transfers::{TransferQueue, dir_key};
use crate::i18n::{error_text, t, tf};
use crate::ui::{FileHeader, FileRow, PathBar};

actions!(
    files,
    [
        /// Selects the previous entry.
        SelectPrev,
        /// Selects the next entry.
        SelectNext,
        /// Extends the selection up.
        ExtendPrev,
        /// Extends the selection down.
        ExtendNext,
        /// Selects the first entry.
        SelectFirst,
        /// Selects the last entry.
        SelectLast,
        /// Opens the selected directory, or edits the selected file.
        OpenSelected,
        /// Opens the selected remote file in the external editor.
        OpenExternal,
        /// Lists the parent directory.
        GoUp,
        /// Renames the selected entry.
        RenameSelected,
        /// Deletes the selected entries.
        DeleteSelected,
        /// Selects every entry.
        SelectAll,
        /// Lists the directory again.
        Refresh,
    ]
);

const CONTEXT: &str = "FilePane";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, Some(CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(CONTEXT)),
        KeyBinding::new("shift-up", ExtendPrev, Some(CONTEXT)),
        KeyBinding::new("shift-down", ExtendNext, Some(CONTEXT)),
        KeyBinding::new("home", SelectFirst, Some(CONTEXT)),
        KeyBinding::new("end", SelectLast, Some(CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(CONTEXT)),
        KeyBinding::new("shift-enter", OpenExternal, Some(CONTEXT)),
        KeyBinding::new("backspace", GoUp, Some(CONTEXT)),
        KeyBinding::new("f2", RenameSelected, Some(CONTEXT)),
        KeyBinding::new("delete", DeleteSelected, Some(CONTEXT)),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            SelectAll,
            Some(CONTEXT),
        ),
        KeyBinding::new("f5", Refresh, Some(CONTEXT)),
    ]);
}

/// Paths to copy and the directory they go into.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneTransfer {
    pub sources: Vec<String>,
    pub target_dir: String,
}

pub enum PaneEvent {
    PathChanged(String),
    /// The selection, to copy into the other pane's directory.
    Send(PaneTransfer),
    /// Entries dropped here from the other pane.
    Receive(PaneTransfer),
    /// A remote call found the connection gone.
    NotConnected,
}

/// Entries dragged out of a pane.
#[derive(Clone)]
pub struct DraggedFiles {
    pub side: Side,
    pub paths: Vec<String>,
}

struct DragPreview(SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .text_sm()
            .rounded(theme.radius)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .child(self.0.clone())
    }
}

#[derive(Default)]
struct Load {
    /// `Some(None)` clears the selection, `Some(path)` selects `path`.
    select: Option<Option<String>>,
    fallback_home: bool,
    /// Shown above the listing once it loads: why another folder than the asked one is listed.
    notice: Option<SharedString>,
}

pub struct FilePane {
    source: Source,
    queue: Option<Entity<TransferQueue>>,
    label: SharedString,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    listing: Option<Listing>,
    rows: Vec<FileEntry>,
    selection: Selection,
    sort: SortKey,
    direction: SortDirection,
    show_hidden: bool,
    loading: bool,
    busy: bool,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    /// The other pane's directory, when copying there is possible.
    transfer_target: Option<String>,
    /// The row a right click landed on; `None` for the pane's background.
    menu_row: Option<String>,
    /// The host and environment of a remote pane, for the editors.
    host: Option<(String, Option<String>)>,
    seen_revision: Option<(String, u64)>,
    load_task: Task<()>,
    op_task: Task<()>,
}

impl EventEmitter<PaneEvent> for FilePane {}

impl Focusable for FilePane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FilePane {
    /// Lists `start` (the home directory when `None` or when it cannot be listed).
    pub fn new(
        source: Source,
        label: SharedString,
        start: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        // Absent only in tests without a backend.
        let queue = TransferQueue::existing(cx);
        if let Some(queue) = &queue {
            cx.observe(queue, |this, _, cx| this.on_queue(cx)).detach();
        }
        let mut pane = Self {
            source,
            queue,
            label,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            listing: None,
            rows: Vec::new(),
            selection: Selection::default(),
            sort: SortKey::Name,
            direction: SortDirection::Ascending,
            show_hidden: false,
            loading: false,
            busy: false,
            error: None,
            notice: None,
            transfer_target: None,
            menu_row: None,
            host: None,
            seen_revision: None,
            load_task: Task::ready(()),
            op_task: Task::ready(()),
        };
        match start {
            Some(path) => pane.load(
                path,
                Load {
                    fallback_home: true,
                    ..Load::default()
                },
                cx,
            ),
            None => pane.load_home(None, cx),
        }
        pane
    }

    pub fn side(&self) -> Side {
        self.source.side()
    }

    pub fn path(&self) -> Option<&str> {
        self.listing.as_ref().map(|l| l.path.as_str())
    }

    #[cfg(test)]
    pub fn rows(&self) -> &[FileEntry] {
        &self.rows
    }

    #[cfg(test)]
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    #[cfg(test)]
    pub fn notice(&self) -> Option<&SharedString> {
        self.notice.as_ref()
    }

    #[cfg(test)]
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn set_transfer_target(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        if self.transfer_target != target {
            self.transfer_target = target;
            cx.notify();
        }
    }

    fn load_home(&mut self, notice: Option<SharedString>, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let home = source.home(cx);
        self.loading = true;
        self.load_task = cx.spawn(async move |this, cx| {
            let result = match home.await {
                Ok(path) => {
                    let Ok(list) = this.update(cx, |this, cx| this.source.list(path, cx)) else {
                        return;
                    };
                    list.await
                }
                Err(e) => Err(e),
            };
            let load = Load {
                notice,
                ..Load::default()
            };
            let _ = this.update(cx, |this, cx| this.loaded(result, load, cx));
        });
    }

    fn load(&mut self, path: String, load: Load, cx: &mut Context<Self>) {
        let list = self.source.list(path, cx);
        self.loading = true;
        cx.notify();
        self.load_task = cx.spawn(async move |this, cx| {
            let result = list.await;
            let _ = this.update(cx, |this, cx| this.loaded(result, load, cx));
        });
    }

    fn loaded(
        &mut self,
        result: Result<Listing, CommandError>,
        load: Load,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        match result {
            Ok(listing) => {
                let moved = self.path() != Some(listing.path.as_str());
                let path = listing.path.clone();
                self.listing = Some(listing);
                self.error = None;
                self.notice = load.notice;
                match load.select {
                    Some(select) => {
                        self.selection.clear();
                        if let Some(path) = select {
                            self.selection.select(&path);
                        }
                    }
                    None if moved => self.selection.clear(),
                    None => {}
                }
                self.rebuild();
                let listed = self.ordered();
                let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
                self.selection.retain(&listed);
                self.scroll_to_primary();
                self.seen_revision = Some((path.clone(), self.revision_of(&path, cx)));
                cx.emit(PaneEvent::PathChanged(path));
            }
            Err(e) if e.code == "not_connected" && self.side() == Side::Remote => {
                self.notice = None;
                cx.emit(PaneEvent::NotConnected);
            }
            Err(e) if load.fallback_home => {
                let notice = tf(
                    "files.pane.startNotOpened",
                    "The last folder could not be opened ({reason}). Showing the home folder.",
                    &[("reason", &error_text(&e))],
                );
                self.load_home(Some(notice), cx);
            }
            Err(e) => {
                self.notice = None;
                self.error = Some(
                    format!(
                        "{}: {}",
                        t("files.pane.folderNotOpened", "Folder not opened"),
                        error_text(&e)
                    )
                    .into(),
                );
            }
        }
        cx.notify();
    }

    fn revision_of(&self, path: &str, cx: &App) -> u64 {
        let id = self.source.connection_id().unwrap_or_default();
        self.queue
            .as_ref()
            .map_or(0, |q| q.read(cx).revision(&dir_key(id, self.side(), path)))
    }

    /// Lists the directory again when a finished transfer wrote into it.
    fn on_queue(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path().map(str::to_owned) else {
            return;
        };
        let now = self.revision_of(&path, cx);
        if self
            .seen_revision
            .as_ref()
            .is_some_and(|(p, n)| *p == path && *n != now)
        {
            self.seen_revision = Some((path, now));
            self.refresh(cx);
        }
    }

    fn rebuild(&mut self) {
        let entries = self.listing.as_ref().map_or(&[][..], |l| &l.entries);
        self.rows = listing::rows(entries, self.show_hidden, self.sort, self.direction);
    }

    fn ordered(&self) -> Vec<String> {
        self.rows.iter().map(|e| e.path.clone()).collect()
    }

    fn selected_entries(&self) -> Vec<FileEntry> {
        self.rows
            .iter()
            .filter(|e| self.selection.has(&e.path))
            .cloned()
            .collect()
    }

    fn selected_paths(&self) -> Vec<String> {
        let ordered = self.ordered();
        let ordered: Vec<&str> = ordered.iter().map(String::as_str).collect();
        self.selection
            .in_order(&ordered)
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn primary_index(&self) -> Option<usize> {
        let primary = self.selection.primary()?;
        self.rows.iter().position(|e| e.path == primary)
    }

    fn scroll_to_primary(&self) {
        if let Some(ix) = self.primary_index() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    pub fn navigate(&mut self, path: String, cx: &mut Context<Self>) {
        self.load(path, Load::default(), cx);
    }

    /// Lists `dir` and selects `select` there (transfer "Show in pane").
    pub fn show(&mut self, dir: String, select: Option<String>, cx: &mut Context<Self>) {
        self.load(
            dir,
            Load {
                select: Some(select),
                ..Load::default()
            },
            cx,
        );
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.path().map(str::to_owned) {
            self.navigate(path, cx);
        }
    }

    fn up_path(&self) -> Option<String> {
        let listing = self.listing.as_ref()?;
        up_target(&listing.path, listing.parent.as_deref(), self.side())
    }

    pub fn go_up(&mut self, cx: &mut Context<Self>) {
        if let Some(target) = self.up_path() {
            let current = self.path().map(str::to_owned);
            self.load(
                target,
                Load {
                    select: Some(current),
                    ..Load::default()
                },
                cx,
            );
        }
    }

    pub fn sort_by(&mut self, key: SortKey, cx: &mut Context<Self>) {
        if self.sort == key {
            self.direction = self.direction.flip();
        } else {
            self.sort = key;
            self.direction = SortDirection::Ascending;
        }
        self.rebuild();
        cx.notify();
    }

    pub fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        self.rebuild();
        let listed: Vec<String> = self.rows.iter().map(|e| e.path.clone()).collect();
        let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
        self.selection.retain(&listed);
        cx.notify();
    }

    pub fn set_host(&mut self, host_id: String, environment_id: Option<String>) {
        self.host = Some((host_id, environment_id));
    }

    /// Directories (and links, tried as directories) are listed; files open in the editor.
    pub fn open(&mut self, entry: &FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        if listing::is_openable(entry) {
            self.navigate(entry.path.clone(), cx);
        } else if entry.kind == EntryKind::File {
            self.edit(entry, false, window, cx);
        }
    }

    /// Opens `entry` in the built-in editor, or in the external one (remote files only).
    pub fn edit(&self, entry: &FileEntry, external: bool, window: &mut Window, cx: &mut App) {
        let (path, size) = (entry.path.clone(), entry.size);
        match (&self.source, &self.host) {
            (Source::Local, _) if !external => crate::editor::open_local(path, size, window, cx),
            (Source::Remote { connection_id }, Some((host, env))) => {
                let (host, env, conn) = (host.clone(), env.clone(), connection_id.clone());
                if external {
                    crate::external::open(host, env, conn, path, size, window, cx);
                } else {
                    crate::editor::open_remote(host, env, conn, path, size, window, cx);
                }
            }
            _ => {}
        }
    }

    fn click_row(
        &mut self,
        ix: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.rows.get(ix).cloned() else {
            return;
        };
        if event.click_count() >= 2 {
            self.open(&entry, window, cx);
            return;
        }
        let modifiers = event.modifiers();
        if modifiers.secondary(cx) {
            self.selection.toggle(&entry.path);
        } else if modifiers.shift {
            let ordered = self.ordered();
            let ordered: Vec<&str> = ordered.iter().map(String::as_str).collect();
            self.selection.range(&ordered, &entry.path);
        } else {
            self.selection.select(&entry.path);
        }
        // A click from a screen reader does not go through the list's mouse-down, which is
        // what focuses the pane for the mouse; Enter must then open the selected row.
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub fn select_index(&mut self, ix: usize, extend: bool, cx: &mut Context<Self>) {
        let Some(path) = self.rows.get(ix).map(|e| e.path.clone()) else {
            return;
        };
        if extend {
            let ordered = self.ordered();
            let ordered: Vec<&str> = ordered.iter().map(String::as_str).collect();
            self.selection.range(&ordered, &path);
        } else {
            self.selection.select(&path);
        }
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn step(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let next = match self.primary_index() {
            Some(ix) => ix.saturating_add_signed(delta).min(last),
            None if delta < 0 => last,
            None => 0,
        };
        self.select_index(next, extend, cx);
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let ordered = self.ordered();
        let ordered: Vec<&str> = ordered.iter().map(String::as_str).collect();
        self.selection.select_all(&ordered);
        cx.notify();
    }

    /// Right click rule: an unselected row becomes the selection, a selected one keeps it.
    fn target_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(path) = self.rows.get(ix).map(|e| e.path.clone()) else {
            return;
        };
        if self.selection.has(&path) {
            self.selection.focus(&path);
        } else {
            self.selection.select(&path);
        }
        self.menu_row = Some(path);
        cx.notify();
    }

    pub fn send_selection(&mut self, cx: &mut Context<Self>) {
        let sources = self.selected_paths();
        self.send(sources, cx);
    }

    fn send(&mut self, sources: Vec<String>, cx: &mut Context<Self>) {
        if let Some(target_dir) = self.transfer_target.clone()
            && !sources.is_empty()
        {
            cx.emit(PaneEvent::Send(PaneTransfer {
                sources,
                target_dir,
            }));
        }
    }

    fn receive(&mut self, dragged: &DraggedFiles, target_dir: String, cx: &mut Context<Self>) {
        if dragged.side != self.side() && !target_dir.is_empty() {
            cx.emit(PaneEvent::Receive(PaneTransfer {
                sources: dragged.paths.clone(),
                target_dir,
            }));
        }
    }

    fn fail(
        &mut self,
        title: SharedString,
        e: &CommandError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if e.code == "not_connected" && self.side() == Side::Remote {
            cx.emit(PaneEvent::NotConnected);
        }
        window.push_notification(Notification::error(error_text(e)).title(title), cx);
    }

    pub fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.path().filter(|p| !p.is_empty()).map(str::to_owned) else {
            return;
        };
        let pane = cx.entity();
        dialogs::ask_name(
            t("files.pane.newFolder", "New folder"),
            self.side(),
            "",
            t("common.create", "Create"),
            move |name, _, cx| {
                let (source, parent) = (pane.read(cx).source.clone(), parent.clone());
                let mkdir = source.mkdir(parent.clone(), name, cx);
                let pane = pane.clone();
                let mut cx = cx.to_async();
                Box::pin(async move {
                    let created = mkdir.await?;
                    pane.update(&mut cx, |p, cx| p.show(parent, Some(created.path), cx));
                    Ok(())
                })
            },
            window,
            cx,
        );
    }

    pub fn rename(&mut self, entry: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.path().map(str::to_owned) else {
            return;
        };
        let pane = cx.entity();
        let path = entry.path.clone();
        dialogs::ask_name(
            tf(
                "files.pane.renameTitle",
                "Rename \"{name}\"",
                &[("name", &entry.name)],
            ),
            self.side(),
            &entry.name,
            t("common.rename", "Rename"),
            move |name, _, cx| {
                let source = pane.read(cx).source.clone();
                let rename = source.rename(path.clone(), name, cx);
                let (pane, parent) = (pane.clone(), parent.clone());
                let mut cx = cx.to_async();
                Box::pin(async move {
                    let renamed = rename.await?;
                    pane.update(&mut cx, |p, cx| p.show(parent, Some(renamed.path), cx));
                    Ok(())
                })
            },
            window,
            cx,
        );
    }

    pub fn delete(&mut self, entries: Vec<FileEntry>, window: &mut Window, cx: &mut Context<Self>) {
        if entries.is_empty() {
            return;
        }
        if self.busy {
            window.push_notification(
                Notification::info(t(
                    "files.pane.deleteBusy",
                    "Wait until the current deletion finishes.",
                )),
                cx,
            );
            return;
        }
        let pane = cx.entity();
        let confirmed = entries.clone();
        dialogs::confirm_delete(
            &entries,
            move |window, cx| {
                let entries = confirmed.clone();
                pane.update(cx, |p, cx| p.delete_now(entries, window, cx));
            },
            window,
            cx,
        );
    }

    /// Deletes one after the other, then lists the folder again and reports what failed.
    fn delete_now(&mut self, entries: Vec<FileEntry>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self.path().map(str::to_owned) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let ops: Vec<_> = entries
            .iter()
            .map(|e| {
                (
                    e.clone(),
                    self.source
                        .delete(e.path.clone(), e.kind == EntryKind::Dir, cx),
                )
            })
            .collect();
        let total = entries.len();
        self.op_task = cx.spawn_in(window, async move |this, cx| {
            let mut failed: Vec<(FileEntry, CommandError)> = Vec::new();
            for (entry, op) in ops {
                if let Err(e) = op.await {
                    failed.push((entry, e));
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let [(entry, e)] = failed.as_slice()
                    && total == 1
                {
                    let title = if entry.kind == EntryKind::Dir {
                        t("files.pane.folderNotDeleted", "Folder not deleted")
                    } else {
                        t("files.pane.fileNotDeleted", "File not deleted")
                    };
                    this.fail(title, e, window, cx);
                } else if let Some((_, first)) = failed.first() {
                    let names: Vec<&str> = failed.iter().map(|(e, _)| e.name.as_str()).collect();
                    let text = tf(
                        "files.menu.notDeletedText",
                        "{failed} of {count} items not deleted: {names}. {reason}",
                        &[
                            ("failed", &failed.len().to_string()),
                            ("count", &total.to_string()),
                            ("names", &dialogs::file_names(&names, 3)),
                            ("reason", &error_text(first)),
                        ],
                    );
                    window.push_notification(
                        Notification::error(text).title(t("files.menu.notDeleted", "Not deleted")),
                        cx,
                    );
                }
                if this.path() == Some(parent.as_str()) {
                    this.show(parent, None, cx);
                }
                cx.notify();
            });
        });
    }

    fn copy_paths(&mut self, paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let count = paths.len();
        cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\n")));
        window.push_notification(
            Notification::success(tf(
                "files.menu.pathsCopied",
                "{count, plural, one {Path copied} other {# paths copied}}",
                &[("count", &count.to_string())],
            )),
            cx,
        );
    }

    fn selection_target(&self) -> Option<FileEntry> {
        let primary = self.selection.primary()?;
        self.rows.iter().find(|e| e.path == primary).cloned()
    }

    fn on_select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.step(-1, false, cx);
    }
    fn on_select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.step(1, false, cx);
    }
    fn on_extend_prev(&mut self, _: &ExtendPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.step(-1, true, cx);
    }
    fn on_extend_next(&mut self, _: &ExtendNext, _: &mut Window, cx: &mut Context<Self>) {
        self.step(1, true, cx);
    }
    fn on_select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select_index(0, false, cx);
    }
    fn on_select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        self.select_index(last, false, cx);
    }
    fn on_open(&mut self, _: &OpenSelected, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.selection_target() {
            self.open(&entry, window, cx);
        }
    }
    fn on_open_external(&mut self, _: &OpenExternal, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self
            .selection_target()
            .filter(|e| e.kind == EntryKind::File)
        {
            self.edit(&entry, true, window, cx);
        }
    }
    fn on_go_up(&mut self, _: &GoUp, _: &mut Window, cx: &mut Context<Self>) {
        self.go_up(cx);
    }
    fn on_rename(&mut self, _: &RenameSelected, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.selection_target() {
            self.rename(entry, window, cx);
        }
    }
    fn on_delete(&mut self, _: &DeleteSelected, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.selected_entries();
        self.delete(entries, window, cx);
    }
    fn on_select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.select_all(cx);
    }
    fn on_refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.refresh(cx);
    }

    fn transfer_label(&self) -> SharedString {
        match self.side() {
            Side::Local => t("files.pane.upload", "Upload to remote"),
            Side::Remote => t("files.pane.download", "Download to local"),
        }
    }

    fn transfer_icon(&self) -> IconName {
        match self.side() {
            Side::Local => IconName::Upload,
            Side::Remote => IconName::Download,
        }
    }

    /// The menu of the right-clicked rows, or of the listed folder.
    fn context_menu(&self, menu: PopupMenu, pane: Entity<Self>) -> PopupMenu {
        let item = |label: SharedString, icon: IconName| PopupMenuItem::new(label).icon(icon);
        let run = |f: fn(&mut FilePane, &mut Window, &mut Context<FilePane>)| {
            let pane = pane.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                pane.update(cx, |p, cx| f(p, window, cx))
            }
        };
        if self.menu_row.is_none() {
            let mut menu = menu;
            if self.path().is_some_and(|p| !p.is_empty()) {
                menu = menu.item(
                    item(
                        t("files.pane.newFolder", "New folder"),
                        IconName::FolderPlus,
                    )
                    .on_click(run(|p, w, cx| p.new_folder(w, cx))),
                );
            }
            if self.path().is_some() {
                menu = menu.item(
                    item(t("files.pane.refresh", "Refresh"), IconName::RefreshCw)
                        .on_click(run(|p, _, cx| p.refresh(cx))),
                );
            }
            menu = menu
                .item(
                    item(
                        t("files.pane.showHidden", "Show hidden files"),
                        IconName::Eye,
                    )
                    .checked(self.show_hidden)
                    .on_click(run(|p, _, cx| p.toggle_hidden(cx))),
                )
                .separator();
            if !self.rows.is_empty() {
                menu = menu.item(
                    item(
                        t("files.menu.selectAll", "Select all"),
                        IconName::ListChecks,
                    )
                    .on_click(run(|p, _, cx| p.select_all(cx))),
                );
            }
            if let Some(path) = self.path().filter(|p| !p.is_empty()) {
                let path = path.to_owned();
                let pane = pane.clone();
                menu = menu.item(
                    item(
                        t("files.menu.copyFolderPath", "Copy folder path"),
                        IconName::Copy,
                    )
                    .on_click(move |_, window, cx| {
                        pane.update(cx, |p, cx| p.copy_paths(vec![path.clone()], window, cx))
                    }),
                );
            }
            return menu;
        }
        let entries = self.selected_entries();
        let paths = self.selected_paths();
        let mut menu = menu;
        let no_target = self.transfer_target.is_none();
        let transfer = {
            let (pane, paths) = (pane.clone(), paths.clone());
            item(self.transfer_label(), self.transfer_icon())
                .disabled(no_target)
                .on_click(move |_, _, cx| pane.update(cx, |p, cx| p.send(paths.clone(), cx)))
        };
        let copy = {
            let (pane, paths) = (pane.clone(), paths.clone());
            let label = if paths.len() > 1 {
                t("files.menu.copyPaths", "Copy paths")
            } else {
                t("files.menu.copyPath", "Copy path")
            };
            item(label, IconName::Copy).on_click(move |_, window, cx| {
                pane.update(cx, |p, cx| p.copy_paths(paths.clone(), window, cx))
            })
        };
        let delete = {
            let (pane, entries) = (pane.clone(), entries.clone());
            item(t("common.delete", "Delete"), IconName::Trash)
                .disabled(self.busy)
                .on_click(move |_, window, cx| {
                    pane.update(cx, |p, cx| p.delete(entries.clone(), window, cx))
                })
        };
        if let [entry] = entries.as_slice() {
            if listing::is_openable(entry) {
                let (pane, entry) = (pane.clone(), entry.clone());
                menu = menu.item(
                    item(t("files.menu.open", "Open"), IconName::FolderOpen).on_click(
                        move |_, window, cx| pane.update(cx, |p, cx| p.open(&entry, window, cx)),
                    ),
                );
            }
            if matches!(entry.kind, EntryKind::File | EntryKind::Symlink) {
                menu = self.edit_items(menu, entry, &pane);
            }
            let rename = {
                let (pane, entry) = (pane.clone(), entry.clone());
                item(t("common.rename", "Rename"), IconName::Pencil).on_click(
                    move |_, window, cx| {
                        pane.update(cx, |p, cx| p.rename(entry.clone(), window, cx))
                    },
                )
            };
            menu.item(transfer)
                .separator()
                .item(copy)
                .item(rename)
                .separator()
                .item(delete)
        } else {
            menu.label(tf(
                "files.pane.selected",
                "{count, plural, other {# selected}}",
                &[("count", &entries.len().to_string())],
            ))
            .item(transfer)
            .separator()
            .item(copy)
            .separator()
            .item(delete)
        }
    }

    /// "Edit", and "Open in external editor" on the remote side, with why they are disabled.
    fn edit_items(&self, menu: PopupMenu, entry: &FileEntry, pane: &Entity<Self>) -> PopupMenu {
        let size = entry.size.unwrap_or(0);
        let entry_item = |label: SharedString, reason: Option<SharedString>, icon, external| {
            let (pane, entry) = (pane.clone(), entry.clone());
            let label = match &reason {
                Some(reason) => SharedString::from(format!("{label} ({reason})")),
                None => label,
            };
            PopupMenuItem::new(label)
                .icon(icon)
                .disabled(reason.is_some())
                .on_click(move |_, window, cx| {
                    pane.update(cx, |p, cx| p.edit(&entry, external, window, cx));
                })
        };
        let too_large = |max: u64, text: SharedString| (size > max).then_some(text);
        let mut menu = menu.item(entry_item(
            t("common.edit", "Edit"),
            too_large(
                crate::editor::MAX_EDIT_BYTES,
                t("files.pane.tooLargeEdit", "Too large to edit (max 5 MiB)"),
            ),
            IconName::FilePen,
            false,
        ));
        if self.side() == Side::Remote && self.host.is_some() {
            menu = menu.item(entry_item(
                t("files.pane.openExternal", "Open in external editor"),
                too_large(
                    crate::external::view::MAX_EXTERNAL_BYTES,
                    t("files.pane.tooLargeExternal", "Too large (max 1 GiB)"),
                ),
                IconName::ExternalLink,
                true,
            ));
        }
        menu
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui_kit::AnyElement> {
        let side = self.side();
        let remote = side == Side::Remote;
        let drop_bg = cx.theme().drop_target;
        let selected_paths = self.selected_paths();
        let count = self.rows.len();
        range
            .filter_map(|ix| self.rows.get(ix).cloned().map(|e| (ix, e)))
            .map(|(ix, entry)| {
                let selected = self.selection.has(&entry.path);
                let dragged = DraggedFiles {
                    side,
                    paths: if selected {
                        selected_paths.clone()
                    } else {
                        vec![entry.path.clone()]
                    },
                };
                let size = match (entry.kind, entry.size) {
                    (EntryKind::Dir, _) | (_, None) => String::new(),
                    (_, Some(size)) => listing::format_size(size),
                };
                let modified = entry
                    .modified
                    .map(listing::format_modified)
                    .unwrap_or_default();
                let row = FileRow::new(listing::kind_icon(entry.kind), entry.name.clone())
                    .size(size)
                    .modified(modified)
                    .selected(selected)
                    .dimmed(entry.hidden)
                    .when(remote, |r| {
                        r.permissions(entry.permissions.clone().map(SharedString::from))
                    });
                let is_dir = entry.kind == EntryKind::Dir;
                let dir = entry.path.clone();
                div()
                    .id(("file-row", ix))
                    // A list option rather than a table row: Windows exposes selection only on
                    // list options, so a screen reader can select a file, then Enter opens it.
                    .role(Role::ListBoxOption)
                    .aria_label(entry.name.clone())
                    .aria_selected(selected)
                    .aria_position_in_set(ix + 1)
                    .aria_size_of_set(count)
                    .h_7()
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.click_row(ix, event, window, cx)
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| this.target_row(ix, cx)),
                    )
                    .on_drag(dragged, |dragged, _, _, cx| {
                        let label: SharedString = match dragged.paths.as_slice() {
                            [one] => super::path::file_name(one).to_owned().into(),
                            many => tf(
                                "files.pane.selected",
                                "{count, plural, other {# selected}}",
                                &[("count", &many.len().to_string())],
                            ),
                        };
                        cx.new(|_| DragPreview(label))
                    })
                    .when(is_dir, |row| {
                        row.drag_over::<DraggedFiles>(move |style, dragged, _, _| {
                            if dragged.side != side {
                                style.bg(drop_bg)
                            } else {
                                style
                            }
                        })
                        .on_drop(cx.listener(
                            move |this, dragged: &DraggedFiles, _, cx| {
                                if dragged.side != side {
                                    cx.stop_propagation();
                                    this.receive(dragged, dir.clone(), cx);
                                }
                            },
                        ))
                    })
                    .child(row)
                    .into_any_element()
            })
            .collect()
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let count = self.selection.len();
        let can_send = self.transfer_target.is_some() && count > 0;
        let can_create = self.path().is_some_and(|p| !p.is_empty());
        let hidden_label = if self.show_hidden {
            t("files.pane.hideHidden", "Hide hidden files")
        } else {
            t("files.pane.showHidden", "Show hidden files")
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .child(
                div()
                    .flex_1()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_sm()
                    .text_color(theme.foreground)
                    .child(self.label.clone()),
            )
            .when(count > 0, |d| {
                d.child(Tag::secondary().small().child(tf(
                    "files.pane.selected",
                    "{count, plural, other {# selected}}",
                    &[("count", &count.to_string())],
                )))
            })
            .child(
                Button::new("pane-transfer")
                    .ghost()
                    .xsmall()
                    .icon(self.transfer_icon())
                    .tooltip(self.transfer_label())
                    .disabled(!can_send)
                    .on_click(cx.listener(|this, _, _, cx| this.send_selection(cx))),
            )
            .child(
                Button::new("pane-up")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ArrowUp)
                    .tooltip(t("files.pane.upHint", "Up one level"))
                    .disabled(self.up_path().is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.go_up(cx))),
            )
            .child(
                Button::new("pane-refresh")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .tooltip(t("files.pane.refresh", "Refresh"))
                    .disabled(self.path().is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .child(
                Button::new("pane-mkdir")
                    .ghost()
                    .xsmall()
                    .icon(IconName::FolderPlus)
                    .tooltip(t("files.pane.newFolder", "New folder"))
                    .disabled(!can_create)
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder(window, cx))),
            )
            .child(
                Button::new("pane-hidden")
                    .ghost()
                    .xsmall()
                    .icon(if self.show_hidden {
                        IconName::Eye
                    } else {
                        IconName::EyeOff
                    })
                    .selected(self.show_hidden)
                    .tooltip(hidden_label)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_hidden(cx))),
            )
    }
}

impl Render for FilePane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let side = self.side();
        let pane = cx.entity();
        let crumbs: Vec<(SharedString, String)> = self
            .path()
            .map(|p| crumbs(p, side))
            .unwrap_or_default()
            .into_iter()
            .map(|c| (SharedString::from(c.label), c.path))
            .collect();
        let path_bar = PathBar::new(
            match side {
                Side::Local => "path-local",
                Side::Remote => "path-remote",
            },
            crumbs,
        )
        .on_navigate({
            let pane = pane.clone();
            move |path, _, cx| pane.update(cx, |p, cx| p.navigate(path.to_owned(), cx))
        });
        let header = FileHeader::new("file-header", self.sort, self.direction)
            .permissions(side == Side::Remote)
            .on_sort({
                let pane = pane.clone();
                move |key, _, cx| pane.update(cx, |p, cx| p.sort_by(key, cx))
            });
        let theme = cx.theme();
        let (muted, danger, drop_bg, border) = (
            theme.muted_foreground,
            theme.danger,
            theme.drop_target,
            theme.border,
        );
        let empty = self.listing.is_some() && self.rows.is_empty();
        let only_hidden = empty
            && self
                .listing
                .as_ref()
                .is_some_and(|l| l.entries.iter().any(|e| e.hidden));
        let current = self.path().map(str::to_owned);
        let status = if self.busy {
            Some(t("files.pane.deleting", "Deleting…"))
        } else if self.loading {
            Some(t("common.loading", "Loading…"))
        } else {
            None
        };
        let (popover, popover_fg) = (theme.popover, theme.popover_foreground);
        let count = self.rows.len();
        let list_label = self.label.clone();
        let list = uniform_list(
            "file-rows",
            count,
            cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let menu_pane = pane.clone();
        div()
            .id(match side {
                Side::Local => "pane-local",
                Side::Remote => "pane-remote",
            })
            .track_focus(&self.focus)
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::on_select_prev))
            .on_action(cx.listener(Self::on_select_next))
            .on_action(cx.listener(Self::on_extend_prev))
            .on_action(cx.listener(Self::on_extend_next))
            .on_action(cx.listener(Self::on_select_first))
            .on_action(cx.listener(Self::on_select_last))
            .on_action(cx.listener(Self::on_open))
            .on_action(cx.listener(Self::on_open_external))
            .on_action(cx.listener(Self::on_go_up))
            .on_action(cx.listener(Self::on_rename))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_refresh))
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .child(self.toolbar(cx))
            .child(div().px_2().pb_1().child(path_bar))
            .when_some(self.error.clone(), |d, error| {
                d.child(
                    div()
                        .mx_2()
                        .mb_1()
                        .px_2()
                        .py_1()
                        .text_sm()
                        .text_color(danger)
                        .border_1()
                        .border_color(danger)
                        .rounded_md()
                        .child(error),
                )
            })
            .when_some(self.notice.clone(), |d, notice| {
                d.child(
                    div()
                        .mx_2()
                        .mb_1()
                        .child(Alert::warning("pane-notice", notice).small()),
                )
            })
            .child(header)
            .child(
                div()
                    .id("file-list")
                    .role(Role::ListBox)
                    .aria_label(list_label)
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .border_b_1()
                    .border_color(border)
                    .when(self.loading || self.busy, |d| d.opacity(0.6))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.focus.focus(window, cx)),
                    )
                    .capture_any_mouse_down(cx.listener(|this, event: &gpui_kit::MouseDownEvent, _, _| {
                        if event.button == MouseButton::Right {
                            this.menu_row = None;
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, window, cx| {
                            this.focus.focus(window, cx);
                            if this.menu_row.is_none() {
                                this.selection.clear();
                                cx.notify();
                            }
                        }),
                    )
                    .drag_over::<DraggedFiles>(move |style, dragged, _, _| {
                        if dragged.side != side {
                            style.bg(drop_bg)
                        } else {
                            style
                        }
                    })
                    .on_drop(cx.listener(move |this, dragged: &DraggedFiles, _, cx| {
                        if let Some(dir) = current.clone()
                            && dragged.side != side
                        {
                            this.receive(dragged, dir, cx);
                        }
                    }))
                    .child(list)
                    .when_some(status, |d, status| {
                        d.child(
                            div()
                                .absolute()
                                .top_2()
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .child(
                                    div()
                                        .id("pane-status")
                                        .role(Role::Status)
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .px_3()
                                        .py_1()
                                        .text_sm()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(border)
                                        .bg(popover)
                                        .text_color(popover_fg)
                                        .child(Spinner::new().xsmall())
                                        .child(status),
                                ),
                        )
                    })
                    .when(empty && !self.loading, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0()
                                .p_4()
                                .text_sm()
                                .text_center()
                                .text_color(muted)
                                .child(if only_hidden {
                                    t(
                                        "files.pane.onlyHidden",
                                        "Only hidden items. Show hidden files to see them.",
                                    )
                                } else {
                                    t(
                                        "files.pane.empty",
                                        "This folder is empty. Drop files here from the other pane, or create a folder.",
                                    )
                                }),
                        )
                    })
                    .context_menu(move |menu, _, cx| {
                        let pane = menu_pane.clone();
                        pane.read(cx).context_menu(menu, pane.clone())
                    }),
            )
    }
}

#[cfg(test)]
mod tests;
