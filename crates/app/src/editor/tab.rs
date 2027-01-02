//! One file in a workspace tab: GPUI Kit's code editor over a remote (SFTP) or local text file,
//! with save, reload, dirty state and the conflict question when the file changed since it was
//! read. The buffer lives in memory only; file contents never reach logs or errors.

use carapace_core::error::CommandError;
use carapace_core::files::FsError;
use carapace_core::localfs;
use carapace_core::sftp::{Eol, LineEnding, Saved, TextFile, WriteText};
use carapace_core::ssh::EndReason;
use futures::FutureExt as _;
use futures::future::LocalBoxFuture;
use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, RopeExt as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, AsyncWindowContext, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Task, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};

use super::choice::{self, Choice, ChoiceKind};
use super::language::{self, HIGHLIGHT_LIMIT, Language};
use super::{Save, ToggleWrap};
use crate::backend::BackendExt;
use crate::connect::{ConnState, Connections};
use crate::files::listing::format_size;
use crate::i18n::{error_text, t, tf};
use crate::model::AppModel;
use crate::shell::workspace::{TabInfo, TabItem};
use crate::ui::{Answers as _, DotStatus, notice};

/// Biggest file the editor opens (bytes on disk); larger ones are refused before reading.
pub const MAX_EDIT_BYTES: u64 = carapace_core::sftp::MAX_TEXT_BYTES as u64;

/// Where the file of a tab lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRef {
    Remote {
        host_id: String,
        environment_id: Option<String>,
        connection_id: String,
        path: String,
    },
    Local {
        path: String,
    },
}

impl FileRef {
    pub fn path(&self) -> &str {
        match self {
            Self::Remote { path, .. } | Self::Local { path } => path,
        }
    }

    pub fn host_id(&self) -> Option<&str> {
        match self {
            Self::Remote { host_id, .. } => Some(host_id),
            Self::Local { .. } => None,
        }
    }

    /// The workspace tab key: one tab per file (and environment, for a remote one).
    pub fn key(&self) -> String {
        match self {
            Self::Remote {
                host_id,
                environment_id,
                path,
                ..
            } => format!(
                "edit:{host_id}:{}:{path}",
                environment_id.as_deref().unwrap_or("")
            ),
            Self::Local { path } => format!("edit:local:{path}"),
        }
    }

    pub fn name(&self) -> String {
        crate::files::path::file_name(self.path()).to_owned()
    }

    fn read(&self, cx: &App) -> LocalBoxFuture<'static, Result<TextFile, CommandError>> {
        let backend = cx.backend();
        match self.clone() {
            Self::Remote {
                connection_id,
                path,
                ..
            } => {
                let (ssh, sftp) = (backend.ssh.clone(), backend.sftp.clone());
                let run = backend.spawn(async move {
                    sftp.read_text(&ssh, &connection_id, &path)
                        .await
                        .map_err(CommandError::from)
                });
                async move {
                    run.await
                        .unwrap_or_else(|| Err(FsError::NotConnected.into()))
                }
                .boxed_local()
            }
            Self::Local { path } => {
                let run = backend.blocking(move || localfs::read_text(&path));
                async move {
                    run.await
                        .unwrap_or_else(|| Err(localfs::interrupted()))
                        .map_err(CommandError::from)
                }
                .boxed_local()
            }
        }
    }

    fn write(
        &self,
        save: Snapshot,
        cx: &App,
    ) -> LocalBoxFuture<'static, Result<Saved, CommandError>> {
        let backend = cx.backend();
        match self.clone() {
            Self::Remote {
                connection_id,
                path,
                ..
            } => {
                let (ssh, sftp) = (backend.ssh.clone(), backend.sftp.clone());
                let run = backend.spawn(async move {
                    sftp.write_text(&ssh, &connection_id, save.request(&path))
                        .await
                        .map_err(CommandError::from)
                });
                async move {
                    run.await
                        .unwrap_or_else(|| Err(FsError::NotConnected.into()))
                }
                .boxed_local()
            }
            Self::Local { path } => {
                let run = backend.blocking(move || localfs::write_text(save.request(&path)));
                async move {
                    run.await
                        .unwrap_or_else(|| Err(localfs::interrupted()))
                        .map_err(CommandError::from)
                }
                .boxed_local()
            }
        }
    }
}

/// What a save sends, taken when it starts.
struct Snapshot {
    text: String,
    expected: Option<String>,
    target: Option<String>,
    eol: Eol,
    bom: bool,
}

impl Snapshot {
    fn request<'a>(&'a self, path: &'a str) -> WriteText<'a> {
        WriteText {
            path,
            text: &self.text,
            expected: self.expected.as_deref(),
            expected_target: self.target.as_deref(),
            eol: self.eol,
            bom: self.bom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Loading,
    Ready,
    Saving,
}

/// Emitted once when the file cannot be opened; the tab is closed then.
pub struct OpenFailed(pub SharedString);

impl gpui_kit::EventEmitter<OpenFailed> for EditorTab {}

pub struct EditorTab {
    file: FileRef,
    name: String,
    /// The environment's name while it exists: the banner needs it once it is deleted.
    environment_name: Option<String>,
    editor: Entity<EditorState>,
    focus: FocusHandle,
    pub phase: Phase,
    writable: bool,
    /// Token of the file content the buffer was read from or last saved as.
    version: Option<String>,
    eol: Eol,
    mixed: bool,
    bom: bool,
    target: Option<String>,
    /// Text of the last read or save; the buffer is modified when it differs.
    saved_text: String,
    dirty: bool,
    language: Language,
    large: bool,
    wrap: bool,
    saved_at: Option<SharedString>,
    error: Option<SharedString>,
    /// The save conflict being asked about.
    pub conflict: Option<ChoiceKind>,
    reconnecting: bool,
    task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EditorTab {
    pub fn new(file: FileRef, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| EditorState::new(window, cx).soft_wrap(false));
        let subscriptions = vec![
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh_dirty(cx);
                }
            }),
            cx.observe(&AppModel::global(cx), |tab, _, cx| {
                tab.remember_environment(cx);
                cx.notify();
            }),
        ];
        let mut tab = Self {
            name: file.name(),
            environment_name: None,
            file,
            editor,
            focus: cx.focus_handle(),
            phase: Phase::Loading,
            writable: false,
            version: None,
            eol: Eol::Lf,
            mixed: false,
            bom: false,
            target: None,
            saved_text: String::new(),
            dirty: false,
            language: Language::Plain,
            large: false,
            wrap: false,
            saved_at: None,
            error: None,
            conflict: None,
            reconnecting: false,
            task: Task::ready(()),
            _subscriptions: subscriptions,
        };
        if let Some(c) = Connections::global(cx) {
            tab._subscriptions
                .push(cx.observe(&c, |_, _, cx| cx.notify()));
        }
        tab.remember_environment(cx);
        tab.load(window, cx);
        tab
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    #[cfg(test)]
    pub fn is_writable(&self) -> bool {
        self.writable
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    #[cfg(test)]
    pub fn language(&self) -> &Language {
        &self.language
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// Replaces the buffer's text as if typed.
    #[cfg(test)]
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |e, cx| e.set_value(text.to_owned(), window, cx));
        self.refresh_dirty(cx);
    }

    /// The host's name, "the host" when it is gone, or "Computer" for a local file.
    pub fn host_name(&self, cx: &App) -> String {
        match self.file.host_id() {
            Some(id) => AppModel::global(cx)
                .read(cx)
                .host(id)
                .map(|h| h.name.clone())
                .unwrap_or_else(|| t("editor.docs.theHost", "the host").to_string()),
            None => t("files.pane.computer", "Computer").to_string(),
        }
    }

    fn refresh_dirty(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        self.dirty = self.phase != Phase::Loading
            && (editor.text().len() != self.saved_text.len()
                || editor.value().as_ref() != self.saved_text);
        cx.notify();
    }

    fn apply(&mut self, file: TextFile, window: &mut Window, cx: &mut Context<Self>) {
        self.writable = file.writable;
        self.version = Some(file.version);
        self.bom = file.bom;
        self.target = file.target;
        self.mixed = file.line_ending == LineEnding::Mixed;
        // A mixed file is saved with LF; the status line says so.
        self.eol = match file.line_ending {
            LineEnding::Crlf => Eol::Crlf,
            LineEnding::Lf | LineEnding::Mixed => Eol::Lf,
        };
        self.saved_text = file.text;
        let text = self.saved_text.clone();
        self.editor
            .update(cx, |e, cx| e.set_value(text, window, cx));
        self.phase = Phase::Ready;
        self.error = None;
        self.dirty = false;
        cx.notify();
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = self.file.read(cx);
        self.task = cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(file) => {
                    this.large = file.size > HIGHLIGHT_LIMIT;
                    this.language = language::initial(this.file.path(), file.size);
                    let token = this.language.token().to_owned();
                    this.editor.update(cx, |e, cx| e.set_highlighter(token, cx));
                    this.apply(file, window, cx);
                    this.editor.update(cx, |e, cx| e.focus(window, cx));
                }
                Err(e) => {
                    let text = this.open_failure(&e, cx);
                    cx.emit(OpenFailed(text));
                }
            });
        });
    }

    fn open_failure(&self, e: &CommandError, cx: &App) -> SharedString {
        let name = self.name.as_str();
        match e.code {
            "too_large" => tf(
                "editor.docs.tooLarge",
                "{name} is too large to edit here (max 5 MiB). Download it instead.",
                &[("name", name)],
            ),
            "not_text" => tf(
                "editor.docs.notText",
                "{name} isn’t UTF-8 text. Only text files can be edited here.",
                &[("name", name)],
            ),
            "permission_denied" => tf(
                "editor.docs.permissionDenied",
                "You don’t have permission to read {name} on {host}.",
                &[("name", name), ("host", &self.host_name(cx))],
            ),
            _ => error_text(e),
        }
    }

    fn connection_state(&self, cx: &App) -> Option<(ConnState, Option<EndReason>)> {
        let FileRef::Remote { connection_id, .. } = &self.file else {
            return None;
        };
        let entry = Connections::global(cx)?;
        let registry = &entry.read(cx).registry;
        Some(
            registry
                .get(connection_id)
                .map_or((ConnState::Idle, None), |e| (e.state, e.end)),
        )
    }

    fn connected(&self, cx: &App) -> bool {
        self.connection_state(cx)
            .is_none_or(|(state, _)| state == ConnState::Connected)
    }

    /// The name the tab's environment has now; `None` without one, or once it is deleted.
    fn current_environment_name(&self, cx: &App) -> Option<String> {
        let FileRef::Remote {
            host_id,
            environment_id: Some(env),
            ..
        } = &self.file
        else {
            return None;
        };
        let model = AppModel::global(cx).read(cx);
        let project_id = model.host(host_id)?.project_id.as_deref()?;
        Some(model.project(project_id)?.environment(env)?.name.clone())
    }

    fn remember_environment(&mut self, cx: &App) {
        if let Some(name) = self.current_environment_name(cx) {
            self.environment_name = Some(name);
        }
    }

    /// The tab's environment was deleted: saving or reconnecting would write through another
    /// target than the one the buffer was read from.
    fn environment_deleted(&self, cx: &App) -> bool {
        matches!(
            self.file,
            FileRef::Remote {
                environment_id: Some(_),
                ..
            }
        ) && self.current_environment_name(cx).is_none()
    }

    async fn ensure_connected(this: &WeakEntity<Self>, cx: &mut AsyncWindowContext) -> bool {
        let Ok(Some((host, env, ready))) = this.update(cx, |tab, cx| match &tab.file {
            FileRef::Local { .. } => None,
            FileRef::Remote {
                host_id,
                environment_id,
                ..
            } => Some((
                host_id.clone(),
                environment_id.clone(),
                tab.connected(cx) && !tab.environment_deleted(cx),
            )),
        }) else {
            return true;
        };
        if ready {
            return true;
        }
        let blocked = this
            .update(cx, |tab, cx| {
                let blocked = tab.environment_deleted(cx);
                tab.reconnecting = !blocked;
                cx.notify();
                blocked
            })
            .unwrap_or(true);
        if blocked {
            return false;
        }
        let Ok(connect) = cx.update(|window, cx| crate::connect::connect(host, env, window, cx))
        else {
            return false;
        };
        let ok = connect.await.is_ok();
        let _ = this.update(cx, |tab, cx| {
            tab.reconnecting = false;
            cx.notify();
        });
        ok
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_then(window, cx).detach();
    }

    /// Saves the buffer; resolves `true` once it is saved, or was already clean.
    pub fn save_then(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        if self.phase != Phase::Ready || !self.writable {
            return Task::ready(false);
        }
        if !self.dirty {
            return Task::ready(true);
        }
        let expected = self.version.clone();
        cx.spawn_in(window, async move |this, cx| {
            if !Self::ensure_connected(&this, cx).await {
                return false;
            }
            Self::write(this.clone(), expected, cx).await;
            this.read_with(cx, |tab, _| !tab.dirty && tab.error.is_none())
                .unwrap_or(false)
        })
    }

    /// Writes the buffer; `expected: None` overwrites whatever the file holds now.
    async fn write(this: WeakEntity<Self>, expected: Option<String>, cx: &mut AsyncWindowContext) {
        let Ok((snapshot_text, write)) = this.update(cx, |tab, cx| {
            let snapshot = Snapshot {
                text: tab.text(cx),
                expected,
                target: tab.target.clone(),
                eol: tab.eol,
                bom: tab.bom,
            };
            tab.phase = Phase::Saving;
            tab.error = None;
            cx.notify();
            (snapshot.text.clone(), tab.file.write(snapshot, cx))
        }) else {
            return;
        };
        let result = write.await;
        let conflict = this
            .update(cx, |tab, cx| tab.saved(result, snapshot_text, cx))
            .ok()
            .flatten();
        if let Some(kind) = conflict {
            Self::ask_conflict(this, kind, cx).await;
        }
    }

    /// The outcome of a write; a conflict is returned for the caller to ask about.
    fn saved(
        &mut self,
        result: Result<Saved, CommandError>,
        text: String,
        cx: &mut Context<Self>,
    ) -> Option<ChoiceKind> {
        self.phase = Phase::Ready;
        cx.notify();
        match result {
            Ok(saved) => {
                self.version = Some(saved.version);
                self.saved_text = text;
                self.saved_at = Some(chrono::Local::now().format("%H:%M").to_string().into());
                self.conflict = None;
                self.refresh_dirty(cx);
                None
            }
            Err(e) if e.code == "conflict" => {
                let kind = match e.key {
                    Some("errors.files.deleted") => ChoiceKind::Deleted,
                    Some("errors.files.retargeted") => ChoiceKind::Retargeted,
                    _ => ChoiceKind::Changed,
                };
                self.conflict = Some(kind);
                Some(kind)
            }
            Err(e) => {
                self.error = Some(tf(
                    "editor.docs.notSaved",
                    "Not saved: {reason}",
                    &[("reason", &error_text(&e))],
                ));
                None
            }
        }
    }

    async fn ask_conflict(this: WeakEntity<Self>, kind: ChoiceKind, cx: &mut AsyncWindowContext) {
        let Ok(answer) = this.update_in(cx, |tab, window, cx| {
            choice::ask(kind, &tab.name, &tab.host_name(cx), window, cx)
        }) else {
            return;
        };
        let choice = answer.await.unwrap_or_default();
        let _ = this.update_in(cx, |tab, window, cx| tab.resolve(choice, window, cx));
    }

    /// The answer to a save conflict.
    pub fn resolve(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.conflict.take();
        cx.notify();
        match (choice, kind) {
            (Choice::Overwrite, Some(ChoiceKind::Changed))
            | (Choice::SaveAnyway, Some(ChoiceKind::Deleted)) => {
                self.task = cx.spawn_in(window, async move |this, cx| {
                    Self::write(this, None, cx).await;
                });
            }
            (Choice::Reload, Some(_)) => self.fetch(window, cx),
            _ => {}
        }
    }

    /// Reads the file again into the buffer.
    fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.phase = Phase::Loading;
        cx.notify();
        let read = self.file.read(cx);
        self.task = cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |tab, window, cx| match result {
                Ok(file) => tab.apply(file, window, cx),
                Err(e) => {
                    tab.phase = Phase::Ready;
                    cx.notify();
                    window.push_notification(
                        notice::error(error_text(&e))
                            .title(t("editor.docs.notReloaded", "File not reloaded")),
                        cx,
                    );
                }
            });
        });
    }

    /// Reload from the server; asks first when the buffer has changes.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Ready {
            return;
        }
        if !self.dirty {
            self.reload_connected(window, cx);
            return;
        }
        let this = cx.entity().downgrade();
        let content = tf(
            "editor.docs.reloadContent",
            "Discard your changes to {name} and reload it from {host}?",
            &[("name", &self.name), ("host", &self.host_name(cx))],
        );
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(t("editor.docs.reloadTitle", "Reload from server?"))
                .description(content.clone())
                .answers(
                    t("common.cancel", "Cancel"),
                    t("editor.docs.reloadYes", "Reload"),
                    ButtonVariant::Danger,
                    move |window, cx| {
                        let _ = this.update(cx, |tab, cx| tab.reload_connected(window, cx));
                        true
                    },
                )
        });
    }

    fn reload_connected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = cx.spawn_in(window, async move |this, cx| {
            if Self::ensure_connected(&this, cx).await {
                let _ = this.update_in(cx, |tab, window, cx| tab.fetch(window, cx));
            }
        });
    }

    pub fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = cx.spawn_in(window, async move |this, cx| {
            Self::ensure_connected(&this, cx).await;
        });
    }

    pub fn set_language(&mut self, language: Language, cx: &mut Context<Self>) {
        let token = language.token().to_owned();
        self.language = language;
        self.editor.update(cx, |e, cx| e.set_highlighter(token, cx));
        cx.notify();
    }

    pub fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        let wrap = self.wrap;
        self.editor
            .update(cx, |e, cx| e.set_soft_wrap(wrap, window, cx));
        cx.notify();
    }

    fn on_save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        self.save(window, cx);
    }

    fn on_wrap(&mut self, _: &ToggleWrap, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_wrap(window, cx);
    }

    fn location(&self, cx: &App) -> String {
        match &self.file {
            FileRef::Remote { path, .. } => format!("{}:{path}", self.host_name(cx)),
            FileRef::Local { path } => path.clone(),
        }
    }

    /// What to say of a session that ended, and whether reconnecting is offered.
    pub(super) fn session_banner(&self, cx: &App) -> Option<(SharedString, bool)> {
        let FileRef::Remote {
            host_id,
            environment_id,
            ..
        } = &self.file
        else {
            return None;
        };
        if self.environment_deleted(cx) {
            let text = match &self.environment_name {
                Some(name) => tf(
                    "editor.panel.environmentDeleted",
                    "Session ended: environment “{name}” was deleted. Your changes cannot be saved here; you can still copy them.",
                    &[("name", name)],
                ),
                None => t(
                    "editor.panel.environmentDeletedUnnamed",
                    "Session ended: its environment was deleted. Your changes cannot be saved here; you can still copy them.",
                ),
            };
            return Some((text, false));
        }
        let (state, end) = self.connection_state(cx)?;
        if state == ConnState::Connected {
            return None;
        }
        // A new attempt clears the reason but keeps the jump host, as in the Files tab.
        let jump = match end {
            Some(EndReason::Jump) | None => {
                crate::connect::last_end(host_id, environment_id.as_deref(), cx).jump
            }
            _ => None,
        };
        let text = if let Some(jump) = jump {
            let what = crate::connect::jump_ended_text(&jump);
            let kept = t(
                "editor.panel.keptHint",
                "Your changes are kept; reconnect to save.",
            );
            format!("{what} {kept}").into()
        } else if matches!(end, Some(EndReason::Lost | EndReason::Jump)) {
            t(
                "editor.panel.lost",
                "Connection lost. Your changes are kept; reconnect to save.",
            )
        } else {
            t(
                "editor.panel.ended",
                "Disconnected. Your changes are kept; reconnect to save.",
            )
        };
        Some((text, true))
    }

    fn banner(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        if self.phase == Phase::Loading {
            return None;
        }
        let (text, reconnect) = self.session_banner(cx)?;
        if !reconnect {
            return Some(Alert::warning("editor-env-deleted", text).into_any_element());
        }
        Some(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .child(Alert::warning("editor-disconnected", text)),
                )
                .child(
                    Button::new("editor-reconnect")
                        .small()
                        .label(t("editor.panel.reconnect", "Reconnect"))
                        .loading(self.reconnecting)
                        .on_click(cx.listener(|tab, _, window, cx| tab.reconnect(window, cx))),
                )
                .into_any_element(),
        )
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ready = self.phase == Phase::Ready;
        let saving = self.phase == Phase::Saving;
        let language_hint = if self.large && self.language == Language::Plain {
            t(
                "editor.panel.highlightOff",
                "Highlighting off for files over 1 MiB",
            )
        } else {
            t("editor.panel.language", "Language")
        };
        let current = self.language.clone();
        let this = cx.entity().downgrade();
        h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.location(cx)),
            )
            .when(!self.writable && ready, |row| {
                row.child(
                    Tag::secondary()
                        .small()
                        .child(t("editor.panel.readOnly", "Read-only")),
                )
            })
            .when_some(self.target.clone(), |row, target| {
                row.child(Tag::secondary().small().child(tf(
                    "editor.panel.link",
                    "Link to {target}",
                    &[("target", &target)],
                )))
            })
            .child(
                Button::new("editor-language")
                    .ghost()
                    .small()
                    .label(self.language.label())
                    .tooltip(language_hint)
                    .disabled(!ready)
                    .dropdown_menu(move |mut menu, _, _| {
                        for language in language::PICKER {
                            let this = this.clone();
                            let picked = language.clone();
                            menu = menu.item(
                                PopupMenuItem::new(language.label())
                                    .checked(language == current)
                                    .on_click(move |_, _, cx| {
                                        let _ = this.update(cx, |tab, cx| {
                                            tab.set_language(picked.clone(), cx)
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                Button::new("editor-wrap")
                    .ghost()
                    .small()
                    .label(t("editor.panel.wrap", "Wrap"))
                    .tooltip(t("editor.panel.wrapHint", "Wrap lines (Alt+Z)"))
                    .selected(self.wrap)
                    .on_click(cx.listener(|tab, _, window, cx| tab.toggle_wrap(window, cx))),
            )
            .child(
                Button::new("editor-reload")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .tooltip(t("editor.panel.reload", "Reload from server"))
                    .disabled(!ready)
                    .on_click(cx.listener(|tab, _, window, cx| tab.reload(window, cx))),
            )
            .child(
                Button::new("editor-save")
                    .primary()
                    .small()
                    .label(t("common.save", "Save"))
                    .loading(saving)
                    .disabled(!ready || !self.writable || !self.dirty)
                    .on_click(cx.listener(|tab, _, window, cx| tab.save(window, cx))),
            )
    }

    fn status_line(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let editor = self.editor.read(cx);
        let position = editor.cursor_position();
        let selected = editor.selected_range().len();
        let text = editor.text();
        let lines = text.lines_len();
        let bytes = text.len()
            + if self.eol == Eol::Crlf {
                lines.saturating_sub(1)
            } else {
                0
            }
            + if self.bom { 3 } else { 0 };
        let line = (position.line + 1).to_string();
        let col = (position.character + 1).to_string();
        let eol = if self.eol == Eol::Crlf { "CRLF" } else { "LF" };
        let state = if self.dirty {
            Some(t("editor.panel.modified", "Modified"))
        } else {
            self.saved_at
                .as_ref()
                .map(|time| tf("editor.panel.saved", "Saved {time}", &[("time", time)]))
        };
        h_flex()
            .gap_4()
            .px_2()
            .py_1()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(tf(
                "editor.panel.position",
                "{selected, plural, =0 {Ln {line}, Col {col}} other {Ln {line}, Col {col}, # selected}}",
                &[
                    ("selected", &selected.to_string()),
                    ("line", &line),
                    ("col", &col),
                ],
            ))
            .child(format_size(bytes as u64))
            .child(if self.mixed {
                tf(
                    "editor.panel.mixedEndings",
                    "Mixed line endings; saved as {eol}",
                    &[("eol", eol)],
                )
            } else {
                eol.into()
            })
            .child(div().flex_1())
            .children(state)
    }
}

impl Focusable for EditorTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TabItem for EditorTab {
    fn tab_info(&self, cx: &App) -> TabInfo {
        let status = match (&self.file, self.phase) {
            (_, Phase::Loading | Phase::Saving) => DotStatus::Connecting,
            (FileRef::Local { .. }, _) => DotStatus::Idle,
            (FileRef::Remote { .. }, _) => match self.connection_state(cx) {
                None | Some((ConnState::Connected, _)) => DotStatus::Connected,
                Some((_, Some(EndReason::Lost | EndReason::Jump))) => DotStatus::Lost,
                Some(_) => DotStatus::Idle,
            },
        };
        let title = if self.dirty {
            format!("{} •", self.name)
        } else {
            self.name.clone()
        };
        TabInfo {
            title: title.into(),
            status: status.into(),
            host_id: self.file.host_id().map(str::to_owned),
        }
    }
}

impl Render for EditorTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font_size = crate::settings::try_get(cx)
            .and_then(|s| s.terminal_font_size)
            .unwrap_or(carapace_core::config::DEFAULT_FONT_SIZE);
        let banner = self.banner(cx);
        let toolbar = self.toolbar(cx);
        let status = self.status_line(cx);
        let read_only = !self.writable || self.phase != Phase::Ready;
        v_flex()
            .id("editor-tab")
            .key_context(super::CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::on_save))
            .on_action(cx.listener(Self::on_wrap))
            .size_full()
            .child(toolbar)
            .when_some(banner, |col, banner| col.child(div().p_2().child(banner)))
            .when_some(self.error.clone(), |col, error| {
                col.child(div().p_2().child(Alert::error("editor-save-error", error)))
            })
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.editor)
                        .bordered(false)
                        .readonly(read_only)
                        .h_full()
                        .text_size(px(f32::from(font_size)))
                        .aria_label(tf(
                            "editor.docs.contents",
                            "Contents of {name}",
                            &[("name", &self.name)],
                        )),
                ),
            )
            .child(status)
    }
}
