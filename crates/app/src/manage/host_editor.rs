//! The host editor, in a workspace tab: name, address, user, authentication and the collection
//! it sits in. Password and passphrase fields only take a secret variable reference (or nothing,
//! to be asked when connecting); the values themselves live in the keychain.
//!
//! The key path can be picked from the registered keys or a file picker, and "Test connection"
//! runs the form as typed (see `host_test`) without saving it.

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::channel::oneshot;

use carapace_core::config::model::AuthMethod;
use carapace_core::config::{Host, HostInput, Node};
use carapace_core::edit;
use carapace_core::error::CommandError;
use carapace_core::host_test::Draft;
use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::form::{Field, field, v_form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{Select, SelectEvent};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::component::{Icon, Sizable as _, WindowExt as _};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};

use super::host_test::{self, TestState, TestView};
use super::jump_field;
use super::location;
use super::{name_taken, not_saved, notify_error, validate};
use crate::backend::BackendExt;
use crate::i18n::{error_text, t, tf};
use crate::keys::KeyStore;
use crate::model::{Address, AppModel};
use crate::shell::workspace::{TabInfo, TabItem, Workspace};
use crate::ui::DotStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthKind {
    #[default]
    Password,
    Key,
    Agent,
}

const AUTH_KINDS: [AuthKind; 3] = [AuthKind::Password, AuthKind::Key, AuthKind::Agent];

/// The form's values as typed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostDraft {
    pub name: String,
    pub hostname: String,
    pub port: String,
    pub username: String,
    pub auth: AuthKind,
    pub key_path: String,
    pub password: String,
    pub passphrase: String,
    pub jump_host_id: Option<String>,
}

/// One message per invalid field.
#[derive(Debug, Default, PartialEq)]
pub struct DraftErrors {
    pub name: Option<SharedString>,
    pub hostname: Option<SharedString>,
    pub port: Option<SharedString>,
    pub username: Option<SharedString>,
    pub key_path: Option<SharedString>,
    pub password: Option<SharedString>,
    pub passphrase: Option<SharedString>,
}

impl DraftErrors {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

fn reference(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

impl HostDraft {
    pub fn check(&self) -> DraftErrors {
        let key = self.auth == AuthKind::Key;
        let password = self.auth == AuthKind::Password;
        DraftErrors {
            name: validate::name(&t("projectTree.hostDialog.fields.name", "Name"), &self.name)
                .err(),
            hostname: validate::hostname(&self.hostname).err(),
            port: validate::port(&self.port).err(),
            username: validate::username(&self.username).err(),
            key_path: key
                .then(|| validate::key_path(&self.key_path).err())
                .flatten(),
            password: password
                .then(|| {
                    validate::secret_reference(
                        &t("projectTree.hostDialog.fields.password", "Password"),
                        &self.password,
                    )
                    .err()
                })
                .flatten(),
            passphrase: key
                .then(|| {
                    validate::secret_reference(
                        &t("projectTree.hostDialog.fields.passphrase", "Passphrase"),
                        &self.passphrase,
                    )
                    .err()
                })
                .flatten(),
        }
    }

    pub fn to_input(&self) -> HostInput {
        let auth = match self.auth {
            AuthKind::Password => AuthMethod::Password {
                password: reference(&self.password),
            },
            AuthKind::Key => AuthMethod::Key {
                key_path: self.key_path.trim().to_owned(),
                passphrase: reference(&self.passphrase),
            },
            AuthKind::Agent => AuthMethod::Agent,
        };
        HostInput {
            name: self.name.trim().to_owned(),
            hostname: self.hostname.trim().to_owned(),
            port: self.port.trim().to_owned(),
            username: self.username.trim().to_owned(),
            auth,
            jump_host_id: self.jump_host_id.clone(),
        }
    }
}

pub struct HostEditor {
    /// `None` until the host exists.
    host_id: Option<String>,
    tab: SharedString,
    project_id: Option<String>,
    /// The collection the host is in when the editor opened.
    parent_id: Option<String>,
    /// The form as it opened, to tell unsaved changes.
    initial: HostDraft,
    name: Entity<InputState>,
    hostname: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    key_path: Entity<InputState>,
    password: Entity<InputState>,
    passphrase: Entity<InputState>,
    auth: AuthKind,
    jump_host_id: Option<String>,
    jump: jump_field::Picker,
    /// Follows the choice and the configuration: it reads every host, so not at each render.
    jump_state: jump_field::State,
    location: location::Picker,
    title: SharedString,
    /// Field errors show once a save was tried.
    tried: bool,
    conflict: bool,
    error: Option<SharedString>,
    saving: bool,
    save_task: Task<()>,
    /// Told the save's outcome, for [`HostEditor::save_then`].
    save_waiters: Vec<oneshot::Sender<bool>>,
    test: Option<TestView>,
    /// The running test; dropping it cancels the test.
    test_task: Task<()>,
    /// A path picked with the file picker that may need registering; cleared by any other edit.
    browsed: Option<String>,
    keys: Entity<KeyStore>,
    _watch: Vec<Subscription>,
}

fn text_input(
    value: String,
    placeholder: Option<SharedString>,
    window: &mut Window,
    cx: &mut Context<HostEditor>,
) -> Entity<InputState> {
    cx.new(|cx| {
        let state = InputState::new(window, cx).default_value(value);
        match placeholder {
            Some(p) => state.placeholder(p),
            None => state,
        }
    })
}

impl HostEditor {
    fn new(
        tab: SharedString,
        host_id: Option<String>,
        project_id: Option<String>,
        parent_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let model = AppModel::global(cx);
        let host = host_id
            .as_deref()
            .and_then(|id| model.read(cx).node(id))
            .and_then(Node::as_host)
            .cloned();
        let mut draft = HostDraft {
            port: "22".into(),
            ..HostDraft::default()
        };
        if let Some(h) = &host {
            draft.name = h.name.clone();
            draft.hostname = h.hostname.clone();
            draft.port = h.port.clone();
            draft.username = h.username.clone();
            draft.jump_host_id = h.jump_host_id.clone();
            match &h.auth {
                AuthMethod::Password { password } => {
                    draft.password = password.clone().unwrap_or_default();
                }
                AuthMethod::Key {
                    key_path,
                    passphrase,
                } => {
                    draft.auth = AuthKind::Key;
                    draft.key_path = key_path.clone();
                    draft.passphrase = passphrase.clone().unwrap_or_default();
                }
                AuthMethod::Agent => draft.auth = AuthKind::Agent,
            }
        }
        let ask = || Some(t("projectTree.hostDialog.ask", "Ask when connecting"));
        let initial = draft.clone();
        let name = text_input(draft.name, None, window, cx);
        name.update(cx, |input, cx| input.focus(window, cx));
        let hostname = text_input(draft.hostname, None, window, cx);
        let port = text_input(draft.port, None, window, cx);
        let username = text_input(draft.username, None, window, cx);
        let key_path = text_input(draft.key_path, None, window, cx);
        let password = text_input(draft.password, ask(), window, cx);
        let passphrase = text_input(draft.passphrase, ask(), window, cx);
        let (project_id, parent_id) = match &host {
            Some(h) => (h.project_id.clone(), h.parent_id.clone()),
            None => (project_id, parent_id),
        };
        let location = location::picker(project_id.as_deref(), parent_id.as_deref(), window, cx);
        let watch = [
            &name,
            &hostname,
            &port,
            &username,
            &key_path,
            &password,
            &passphrase,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe(input, |this: &mut Self, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    this.conflict = false;
                    this.reset_test();
                    cx.notify();
                }
            })
        })
        .collect::<Vec<_>>();
        let mut watch = watch;
        watch.push(cx.subscribe(
            &key_path,
            |this: &mut Self, input, event: &InputEvent, cx| {
                if let InputEvent::Change = event
                    && this.browsed.as_deref() != Some(&input.read(cx).value())
                {
                    this.browsed = None;
                }
            },
        ));
        let own_id = host_id.clone().unwrap_or_default();
        let jump = jump_field::picker(
            project_id.as_deref(),
            &own_id,
            draft.jump_host_id.as_deref(),
            window,
            cx,
        );
        watch.push(cx.subscribe(&jump, |this: &mut Self, _, event, cx| {
            let SelectEvent::Confirm(picked) = event;
            let picked = picked.clone().filter(|id| !id.is_empty());
            if this.jump_host_id != picked {
                this.jump_host_id = picked;
                this.jump_state = this.jump_state(cx);
                this.reset_test();
                cx.notify();
            }
        }));
        // Hosts added, deleted or edited elsewhere change what can be chosen.
        watch.push(
            cx.observe_in(&model, window, |this: &mut Self, _, window, cx| {
                jump_field::refresh(
                    &this.jump,
                    this.project_id.as_deref(),
                    this.host_id.as_deref().unwrap_or_default(),
                    this.jump_host_id.as_deref(),
                    window,
                    cx,
                );
                this.jump_state = this.jump_state(cx);
                cx.notify();
            }),
        );
        let jump_state = jump_field::State::of(
            model.read(cx),
            project_id.as_deref(),
            &own_id,
            draft.jump_host_id.as_deref(),
        );
        let keys = KeyStore::global(cx);
        watch.push(cx.observe(&keys, |_, _, cx| cx.notify()));
        Self {
            title: host.as_ref().map_or_else(
                || t("projectTree.actions.newHost", "New host"),
                |h| h.name.clone().into(),
            ),
            host_id,
            tab,
            project_id,
            parent_id,
            initial,
            name,
            hostname,
            port,
            username,
            key_path,
            password,
            passphrase,
            auth: draft.auth,
            jump_host_id: draft.jump_host_id,
            jump,
            jump_state,
            location,
            tried: false,
            conflict: false,
            error: None,
            saving: false,
            save_task: Task::ready(()),
            save_waiters: Vec::new(),
            test: None,
            test_task: Task::ready(()),
            browsed: None,
            keys,
            _watch: watch,
        }
    }

    fn reset_test(&mut self) {
        self.test_task = Task::ready(());
        self.test = None;
    }

    fn testing(&self) -> bool {
        self.test
            .as_ref()
            .is_some_and(|v| v.state == TestState::Testing)
    }

    /// Why the form cannot be tested yet; `None` when it can.
    fn test_blocker(&self, cx: &App) -> Option<SharedString> {
        self.project_gone(cx)
            .or_else(|| self.jump_state.missing.then(jump_field::missing_help))
            .or_else(|| {
                let e = self.draft(cx).check();
                (e.hostname.is_some()
                    || e.port.is_some()
                    || e.username.is_some()
                    || e.key_path.is_some())
                .then(|| {
                    t(
                        "projectTree.hostDialog.blocker.invalid",
                        "Fix the highlighted fields to test the connection.",
                    )
                })
            })
    }

    fn jump_state(&self, cx: &App) -> jump_field::State {
        jump_field::State::of(
            AppModel::global(cx).read(cx),
            self.project_id.as_deref(),
            self.host_id.as_deref().unwrap_or_default(),
            self.jump_host_id.as_deref(),
        )
    }

    fn project_gone(&self, cx: &App) -> Option<SharedString> {
        if let Some(p) = &self.project_id
            && AppModel::global(cx).read(cx).project(p).is_none()
        {
            return Some(t(
                "projectTree.hostDialog.blocker.projectGone",
                "This project no longer exists.",
            ));
        }
        None
    }

    /// Whether the form differs from what it opened with, location included.
    pub fn is_dirty(&self, cx: &App) -> bool {
        self.draft(cx) != self.initial || location::picked(&self.location, cx) != self.parent_id
    }

    /// The host's name as typed, or the editor's title while it is empty.
    pub fn name(&self, cx: &App) -> String {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.title.to_string()
        } else {
            name
        }
    }

    /// Types a valid host named `name` into the form.
    #[cfg(test)]
    pub fn fill_for_tests(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        for (input, value) in [
            (&self.name, name.to_owned()),
            (&self.hostname, format!("{name}.example.test")),
            (&self.username, "deploy".to_owned()),
        ] {
            input.update(cx, |i, cx| i.set_value(value, window, cx));
        }
        self.auth = AuthKind::Agent;
    }

    /// Saves like the Save button; the task tells whether the host was saved. The tab closes
    /// on success.
    pub fn save_then(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        self.save(window, cx);
        if !self.saving {
            return Task::ready(false);
        }
        let (tx, rx) = oneshot::channel();
        self.save_waiters.push(tx);
        cx.background_spawn(async move { rx.await.unwrap_or(false) })
    }

    fn toggle_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.testing() {
            self.test_task = Task::ready(());
            self.test = Some(host_test::cancelled_view());
            cx.notify();
            return;
        }
        if self.test_blocker(cx).is_some() {
            self.tried = true;
            cx.notify();
            return;
        }
        let mut input = self.draft(cx).to_input();
        if input.name.is_empty() {
            // The name is not part of a connection; the core still requires one.
            input.name = "test".into();
        }
        let model = AppModel::global(cx);
        let environment = self
            .project_id
            .as_deref()
            .and_then(|p| model.read(cx).project(p))
            .and_then(|p| {
                let id = p.active_environment_id.clone()?;
                let name = p.environment(&id)?.name.clone();
                Some((id, name))
            });
        let draft = Draft {
            host: input,
            project_id: self.project_id.clone(),
            host_id: self.host_id.clone(),
            environment_id: environment.as_ref().map(|e| e.0.clone()),
        };
        let env_name = environment.map(|e| e.1);
        self.test = Some(host_test::testing_view(""));
        cx.notify();
        self.test_task = cx.spawn_in(window, async move |this, cx| {
            let shown = this.clone();
            let progress = move |view, cx: &mut gpui_kit::AsyncWindowContext| {
                let _ = shown.update(cx, |e, cx| {
                    e.test = Some(view);
                    cx.notify();
                });
            };
            let view = host_test::run(draft, env_name, progress, cx).await;
            let _ = this.update(cx, |e, cx| {
                e.test = Some(view);
                cx.notify();
            });
        });
    }

    /// Asks first when the field holds a template; `then` runs once the path is set.
    fn set_key_path(
        &mut self,
        path: String,
        browsed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.key_path.read(cx).value().to_string();
        let refs = template_refs(&current);
        let this = cx.entity().downgrade();
        let apply = move |window: &mut Window, cx: &mut App| {
            let path = path.clone();
            let _ = this.update(cx, |e, cx| {
                e.key_path
                    .update(cx, |i, cx| i.set_value(path.clone(), window, cx));
                e.browsed = browsed.then_some(path);
                e.reset_test();
                cx.notify();
            });
        };
        if refs.is_empty() {
            apply(window, cx);
            return;
        }
        let content: SharedString = tf(
            "projectTree.hostDialog.replace.content",
            "Key path uses {refs}. Replace it with this file? The host will no longer follow the variable.",
            &[("refs", &refs.join(", "))],
        );
        let apply = std::rc::Rc::new(apply);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let apply = apply.clone();
            alert
                .title(t(
                    "projectTree.hostDialog.replace.label",
                    "Replace the template?",
                ))
                .description(content.clone())
                .show_cancel(true)
                .cancel_text(t("projectTree.hostDialog.replace.no", "Keep template"))
                .ok_text(t("projectTree.hostDialog.replace.yes", "Replace"))
                .ok_variant(ButtonVariant::Primary)
                .button_props(DialogButtonProps::default().on_ok(move |_, window, cx| {
                    apply(window, cx);
                    true
                }))
        });
    }

    fn browse_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pick = crate::keys::picker::pick(false, cx);
        cx.spawn_in(window, async move |this, cx| {
            let picked = pick.await;
            let _ = this.update_in(cx, |e, window, cx| match picked {
                Ok(Some(path)) => e.set_key_path(path, true, window, cx),
                Ok(None) => {}
                Err(err) => notify_error(
                    t(
                        "projectTree.hostDialog.pickerFailed",
                        "File picker not opened",
                    ),
                    &err,
                    cx,
                ),
            });
        })
        .detach();
    }

    /// The picked file, when it is not a registered key yet.
    fn unregistered(&self, cx: &App) -> Option<String> {
        let path = self.browsed.clone()?;
        let store = self.keys.read(cx);
        let known = store
            .keys
            .iter()
            .any(|k| crate::keys::same_path(&k.key.path, &path));
        (store.loaded && !known && self.key_path.read(cx).value() == path).then_some(path)
    }

    fn register_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.browsed.clone() else {
            return;
        };
        let this = cx.entity().downgrade();
        crate::keys::import::open(
            t("projectTree.hostDialog.importKey", "Import key"),
            Some(path),
            Some(Box::new(move |key, cx| {
                let _ = this.update(cx, |e, cx| {
                    e.browsed = None;
                    cx.notify();
                });
                if let Some(window) = cx.active_window() {
                    let note = Notification::success(key.key.name.clone())
                        .title(t("projectTree.hostDialog.keyRegistered", "Key registered"));
                    let _ = window.update(cx, |_, window, cx| window.push_notification(note, cx));
                }
            })),
            window,
            cx,
        );
    }

    fn draft(&self, cx: &App) -> HostDraft {
        let v = |i: &Entity<InputState>| i.read(cx).value().to_string();
        HostDraft {
            name: v(&self.name),
            hostname: v(&self.hostname),
            port: v(&self.port),
            username: v(&self.username),
            auth: self.auth,
            key_path: v(&self.key_path),
            password: v(&self.password),
            passphrase: v(&self.passphrase),
            jump_host_id: self.jump_host_id.clone(),
        }
    }

    /// "Resolves to …" or the missing variables, under the address fields; nothing while the
    /// hostname is empty or a field is invalid (the field shows why).
    fn address_preview(&self, cx: &App) -> Option<(SharedString, bool)> {
        let draft = self.draft(cx);
        if draft.hostname.trim().is_empty() {
            return None;
        }
        let input = draft.to_input();
        let host = Host {
            id: String::new(),
            name: input.name,
            project_id: self.project_id.clone(),
            parent_id: None,
            hostname: input.hostname,
            port: input.port,
            username: input.username,
            auth: AuthMethod::Agent,
            jump_host_id: None,
            tunnels: Vec::new(),
        };
        match AppModel::global(cx).read(cx).address(&host) {
            Address::Resolved {
                user,
                hostname,
                port,
            } => Some((
                tf(
                    "projectTree.hostDialog.resolves",
                    "Resolves to {address}",
                    &[("address", &format!("{user}@{hostname}:{port}"))],
                ),
                false,
            )),
            Address::Missing(names) => Some((
                tf(
                    "projectTree.hostDialog.missing",
                    "Missing: {names}",
                    &[("names", &names.join(", "))],
                ),
                true,
            )),
            Address::Invalid => None,
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tried = true;
        let draft = self.draft(cx);
        if self.saving || !draft.check().is_empty() {
            cx.notify();
            return;
        }
        let input = draft.to_input();
        let parent = location::picked(&self.location, cx);
        let backend = cx.backend();
        let (store, secrets, ssh, analytics) = (
            backend.store.clone(),
            backend.secrets.clone(),
            backend.ssh.clone(),
            backend.analytics.clone(),
        );
        let (host_id, project_id, moved) = (
            self.host_id.clone(),
            self.project_id.clone(),
            parent != self.parent_id,
        );
        let save = backend.spawn(async move {
            match host_id {
                None => edit::create_host_in(
                    &store,
                    Some(&analytics),
                    project_id.as_deref(),
                    parent.as_deref(),
                    &input,
                )
                .map(|_| ()),
                Some(id) => {
                    edit::update_host(&store, &secrets, &id, &input)?;
                    if moved {
                        edit::move_node(
                            &store,
                            &secrets,
                            &ssh,
                            &id,
                            project_id.as_deref(),
                            parent.as_deref(),
                        )
                        .await?;
                    }
                    Ok(())
                }
            }
        });
        self.saving = true;
        self.error = None;
        cx.notify();
        self.save_task = cx.spawn_in(window, async move |this, cx| {
            let result = save.await.unwrap_or_else(|| {
                Err(CommandError::new(
                    "unknown",
                    "the save stopped before it finished",
                ))
            });
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                let saved = result.is_ok();
                match result {
                    Ok(()) => {
                        AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
                        close_tab(&this.tab, cx);
                    }
                    Err(e) if matches!(e.code, "conflict" | "already_exists") => {
                        this.conflict = true;
                    }
                    Err(e) => this.error = Some(error_text(&e)),
                }
                for waiter in this.save_waiters.drain(..) {
                    let _ = waiter.send(saved);
                }
                cx.notify();
            });
        });
    }
}

impl TabItem for HostEditor {
    fn tab_info(&self, _: &App) -> TabInfo {
        // The strip already prefixes the host's name: "web-1 · Edit host", not "web-1 · web-1".
        let title = if self.host_id.is_some() {
            t("projectTree.actions.editHost", "Edit host")
        } else {
            self.title.clone()
        };
        TabInfo {
            title,
            status: DotStatus::Idle.into(),
            host_id: self.host_id.clone(),
        }
    }
}

fn labelled(
    label: SharedString,
    input: &Entity<InputState>,
    error: Option<SharedString>,
    show: bool,
) -> Field {
    let f = field()
        .label(label.clone())
        .child(Input::new(input).aria_label(label));
    match error {
        Some(e) if show => f.error(e),
        _ => f,
    }
}

impl Render for HostEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger, warning) = (theme.muted_foreground, theme.danger, theme.warning);
        let errors = self.draft(cx).check();
        let preview = self.address_preview(cx);
        let show = self.tried;
        let this = cx.entity().downgrade();
        let (save, cancel) = (this.clone(), this.clone());
        let name_error = if self.conflict {
            Some(name_taken("host"))
        } else {
            errors.name
        };
        let auth_index = AUTH_KINDS.iter().position(|a| *a == self.auth);
        let mut form = v_form()
            .child(labelled(
                t("projectTree.hostDialog.fields.name", "Name"),
                &self.name,
                name_error,
                show || self.conflict,
            ))
            .child(labelled(
                t("projectTree.hostDialog.fields.hostname", "Hostname"),
                &self.hostname,
                errors.hostname,
                show,
            ))
            .child(labelled(
                t("projectTree.hostDialog.fields.port", "Port"),
                &self.port,
                errors.port,
                show,
            ))
            .child(
                labelled(
                    t("projectTree.hostDialog.fields.username", "Username"),
                    &self.username,
                    errors.username,
                    show,
                )
                .when_some(preview, |f, (text, missing)| {
                    f.child(
                        div()
                            .id("host-address-preview")
                            .text_sm()
                            .text_color(if missing { warning } else { muted })
                            .child(text),
                    )
                }),
            )
            .child(jump_field::field(
                &self.jump,
                self.jump_state.clone(),
                self.name.read(cx).value().trim(),
            ))
            .child(
                field()
                    .label(t("projectTree.hostDialog.authentication", "Authentication"))
                    .child(
                        RadioGroup::horizontal("host-auth")
                            .child(
                                Radio::new("auth-password")
                                    .label(t("common.auth.password", "Password")),
                            )
                            .child(
                                Radio::new("auth-key")
                                    .label(t("common.auth.key", "Private key file")),
                            )
                            .child(
                                Radio::new("auth-agent").label(t("common.auth.agent", "SSH agent")),
                            )
                            .selected_index(auth_index)
                            .on_change(move |ix, _, cx| {
                                let _ = this.update(cx, |e, cx| {
                                    e.auth = AUTH_KINDS[*ix];
                                    cx.notify();
                                });
                            }),
                    ),
            );
        form = match self.auth {
            AuthKind::Password => form.child(
                labelled(
                    t("projectTree.hostDialog.fields.password", "Password"),
                    &self.password,
                    errors.password,
                    show,
                )
                .description(t(
                    "projectTree.hostDialog.passwordHint",
                    "Pick a secret variable (defined in Project variables or Global variables) or be asked when connecting.",
                )),
            ),
            AuthKind::Key => form
                .child(self.key_path_field(errors.key_path, show, cx))
                .child(
                    labelled(
                        t("projectTree.hostDialog.fields.passphrase", "Passphrase"),
                        &self.passphrase,
                        errors.passphrase,
                        show,
                    )
                    .description(t(
                        "projectTree.hostDialog.passphraseHint",
                        "Only for an encrypted key. Pick a secret variable (defined in Project variables or Global variables) or be asked when needed.",
                    )),
                ),
            AuthKind::Agent => form,
        };
        form = form.child(
            field()
                .label(t("manage.hostEditor.location", "Location"))
                .child(Select::new(&self.location)),
        );
        let test = self.test_section(cx);
        div()
            .id("host-editor")
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_6()
                    .gap_4()
                    .max_w(gpui_kit::rems(40.))
                    .child(div().text_xl().font_semibold().child(self.title.clone()))
                    .child(div().text_sm().text_color(muted).child(tf(
                        "projectTree.hostDialog.note",
                        "Fields accept variables such as {example}; write {escape} for a literal {dollar}.",
                        &[("example", "${host}"), ("escape", "$$"), ("dollar", "$")],
                    )))
                    .child(form)
                    .child(test)
                    .when_some(self.error.clone(), |d, e| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(danger)
                                .child(format!("{}: {e}", not_saved("host"))),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("host-save")
                                    .primary()
                                    .label(t("common.save", "Save"))
                                    .loading(self.saving)
                                    .on_click(move |_, window, cx| {
                                        let _ = save.update(cx, |e, cx| e.save(window, cx));
                                    }),
                            )
                            .child(
                                Button::new("host-cancel")
                                    .label(t("common.cancel", "Cancel"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(e) = cancel.upgrade() {
                                            let tab = e.read(cx).tab.clone();
                                            close_guarded(&tab, window, cx);
                                        }
                                    }),
                            ),
                    ),
            )
    }
}

/// The `${name}` references in a template, as typed.
fn template_refs(value: &str) -> Vec<String> {
    let mut refs = Vec::new();
    let mut rest = value;
    while let Some(at) = rest.find("${") {
        if rest[..at].ends_with('$') {
            rest = &rest[at + 2..];
            continue;
        }
        let Some(end) = rest[at..].find('}') else {
            break;
        };
        refs.push(rest[at..at + end + 1].to_owned());
        rest = &rest[at + end + 1..];
    }
    refs
}

impl HostEditor {
    fn key_path_field(
        &self,
        error: Option<SharedString>,
        show: bool,
        cx: &mut Context<Self>,
    ) -> Field {
        let this = cx.entity().downgrade();
        let keys: Vec<(String, String)> = self
            .keys
            .read(cx)
            .keys
            .iter()
            .map(|k| (k.key.name.clone(), k.key.path.clone()))
            .collect();
        let pick_hint = if keys.is_empty() {
            t("projectTree.hostDialog.noKeys", "No registered keys yet")
        } else {
            t("projectTree.hostDialog.pickKey", "Pick a registered key")
        };
        let (menu_this, browse_this, register_this) = (this.clone(), this.clone(), this);
        let picker = Button::new("host-key-pick")
            .ghost()
            .xsmall()
            .icon(IconName::KeyRound)
            .tooltip(pick_hint)
            .dropdown_menu(move |mut menu, _, _| {
                if keys.is_empty() {
                    menu = menu.item(
                        PopupMenuItem::new(t(
                            "projectTree.hostDialog.noKeysList",
                            "No registered keys. Add one in SSH keys.",
                        ))
                        .disabled(true),
                    );
                }
                for (name, path) in &keys {
                    let (path, this) = (path.clone(), menu_this.clone());
                    menu = menu.item(
                        PopupMenuItem::new(format!("{name}  ·  {path}"))
                            .icon(IconName::KeyRound)
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |e, cx| {
                                    e.set_key_path(path.clone(), false, window, cx)
                                });
                            }),
                    );
                }
                menu
            });
        let browse = Button::new("host-key-browse")
            .ghost()
            .xsmall()
            .icon(IconName::FolderOpen)
            .tooltip(t("projectTree.hostDialog.browseKey", "Choose a key file"))
            .on_click(move |_, window, cx| {
                let _ = browse_this.update(cx, |e, cx| e.browse_key(window, cx));
            });
        let mut f = field()
            .label(t("projectTree.hostDialog.fields.keyPath", "Key path"))
            .child(
                Input::new(&self.key_path)
                    .aria_label(t("projectTree.hostDialog.fields.keyPath", "Key path"))
                    .suffix(h_flex().gap_1().child(picker).child(browse)),
            );
        if self.unregistered(cx).is_some() {
            f = f.description_fn(move |_, _| {
                let this = register_this.clone();
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(t(
                        "projectTree.hostDialog.notRegistered",
                        "Not in SSH keys. Register it to remember its passphrase and deploy it.",
                    ))
                    .child(
                        Button::new("host-key-register")
                            .link()
                            .xsmall()
                            .label(t("projectTree.hostDialog.register", "Register this key"))
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |e, cx| e.register_key(window, cx));
                            }),
                    )
            });
        }
        match error {
            Some(e) if show => f.error(e),
            _ => f,
        }
    }

    fn test_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger, success) = (theme.muted_foreground, theme.danger, theme.success);
        let testing = self.testing();
        let missing = self.jump_state.missing;
        let blocker = self.test_blocker(cx);
        let this = cx.entity().downgrade();
        let button = Button::new("host-test")
            .small()
            .disabled(missing && !testing)
            .icon(if testing {
                IconName::X
            } else {
                IconName::PlugZap
            })
            .label(if testing {
                t("projectTree.hostDialog.cancelTest", "Cancel test")
            } else {
                t("projectTree.hostDialog.test", "Test connection")
            })
            .on_click(move |_, window, cx| {
                let _ = this.update(cx, |e, cx| e.toggle_test(window, cx));
            });
        let result = self.test.clone().map(|view| {
            let (icon, color) = match view.state {
                TestState::Testing => (IconName::Loader, muted),
                TestState::Success => (IconName::CircleCheck, success),
                TestState::Failure => (IconName::CircleX, danger),
                TestState::Cancelled => (IconName::X, muted),
            };
            let spoken = if view.detail.is_empty() {
                view.title.to_string()
            } else {
                format!("{} {}", view.title, view.detail)
            };
            h_flex()
                .id("host-test-result")
                .role(gpui_kit::Role::Status)
                .aria_label(spoken)
                .gap_2()
                .items_start()
                .child(Icon::new(icon).small().text_color(color))
                .child(
                    v_flex()
                        .gap_0p5()
                        .min_w_0()
                        .child(div().text_sm().font_semibold().child(view.title))
                        .when(!view.detail.is_empty(), |d| {
                            d.child(div().text_sm().text_color(muted).child(view.detail))
                        }),
                )
        });
        v_flex()
            .gap_2()
            .child(h_flex().gap_3().items_center().child(button).when_some(
                blocker.filter(|_| !testing && (self.tried || missing)),
                |d, b| d.child(div().text_sm().text_color(muted).child(b)),
            ))
            .children(result)
    }
}

/// Closes the editor's tab, asking first when it holds unsaved changes.
fn close_guarded(tab: &SharedString, window: &mut Window, cx: &mut App) {
    let workspace = Workspace::global(cx);
    let index = workspace.read(cx).tabs.iter().position(|t| &t.key == tab);
    if let Some(index) = index {
        crate::editor::close_tab(&workspace, index, window, cx);
    }
}

fn close_tab(tab: &SharedString, cx: &mut App) {
    Workspace::global(cx).update(cx, |w, cx| {
        if let Some(i) = w.tabs.iter().position(|t| &t.key == tab) {
            w.close(i, cx);
        }
    });
}

/// Each new-host editor gets its own tab.
static NEW_EDITORS: AtomicUsize = AtomicUsize::new(0);

pub fn open_new(
    project_id: Option<String>,
    parent_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let n = NEW_EDITORS.fetch_add(1, Ordering::Relaxed);
    let key = SharedString::from(format!("host-editor:new:{n}"));
    Workspace::global(cx).update(cx, |w, cx| {
        w.open(
            key.clone(),
            |cx| cx.new(|cx| HostEditor::new(key, None, project_id, parent_id, window, cx)),
            cx,
        )
    });
}

pub fn open_edit(host_id: String, window: &mut Window, cx: &mut App) {
    let key = SharedString::from(format!("host-editor:{host_id}"));
    Workspace::global(cx).update(cx, |w, cx| {
        w.open(
            key.clone(),
            |cx| cx.new(|cx| HostEditor::new(key, Some(host_id), None, None, window, cx)),
            cx,
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> HostDraft {
        HostDraft {
            name: " db ".into(),
            hostname: "${host}".into(),
            port: "22".into(),
            username: "admin".into(),
            ..HostDraft::default()
        }
    }

    #[test]
    fn a_valid_draft_becomes_a_trimmed_host_input() {
        let d = draft();
        assert!(d.check().is_empty());
        let input = d.to_input();
        assert_eq!(input.name, "db");
        assert_eq!(input.auth, AuthMethod::Password { password: None });
    }

    #[test]
    fn password_and_passphrase_are_references_only() {
        let mut d = draft();
        d.password = "hunter2".into();
        assert!(d.check().password.is_some());
        d.password = "${db_pw}".into();
        assert!(d.check().is_empty());
        assert_eq!(
            d.to_input().auth,
            AuthMethod::Password {
                password: Some("${db_pw}".into())
            }
        );
        d.auth = AuthKind::Key;
        assert!(d.check().key_path.is_some(), "a key needs its path");
        d.key_path = "/keys/id".into();
        d.passphrase = "plain".into();
        assert!(d.check().passphrase.is_some());
        d.passphrase = String::new();
        assert!(d.check().is_empty());
        assert_eq!(
            d.to_input().auth,
            AuthMethod::Key {
                key_path: "/keys/id".into(),
                passphrase: None
            }
        );
    }

    #[test]
    fn fields_of_other_auth_kinds_are_not_checked() {
        let mut d = draft();
        d.auth = AuthKind::Agent;
        d.key_path = "relative".into();
        d.password = "plain".into();
        assert!(d.check().is_empty());
        assert_eq!(d.to_input().auth, AuthMethod::Agent);
    }

    #[test]
    fn every_field_reports_its_own_error() {
        let d = HostDraft {
            port: "0".into(),
            username: "a b".into(),
            ..HostDraft::default()
        };
        let e = d.check();
        assert!(e.name.is_some() && e.hostname.is_some());
        assert!(e.port.is_some() && e.username.is_some());
    }

    mod ui {
        use std::time::Duration;

        use gpui_kit::{TestAppContext, VisualTestContext};

        use super::*;
        use crate::backend::Backend;

        fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
            for _ in 0..1500 {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("timed out");
        }

        #[gpui_kit::test]
        fn testing_a_closed_port_reports_it_without_saving(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let dir = tempfile::tempdir().unwrap();
            let (backend, _) = Backend::for_tests(dir.path().to_path_buf());
            cx.update(|cx| {
                gpui_kit::init(cx);
                cx.set_global(backend);
                crate::model::init(cx);
            });
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let (editor, cx) = cx.add_window_view(|window, cx| {
                HostEditor::new("tab".into(), None, None, None, window, cx)
            });
            cx.update(|window, cx| {
                editor.update(cx, |e, cx| {
                    for (input, value) in [
                        (&e.hostname, "127.0.0.1".to_owned()),
                        (&e.port, port.to_string()),
                        (&e.username, "admin".to_owned()),
                    ] {
                        input.update(cx, |i, cx| i.set_value(value, window, cx));
                    }
                    e.auth = AuthKind::Agent;
                    assert_eq!(e.test_blocker(cx), None);
                    e.toggle_test(window, cx);
                    assert!(e.testing());
                })
            });
            wait(cx, |cx| editor.read_with(cx, |e, _| !e.testing()));
            editor.read_with(cx, |e, _| {
                let view = e.test.clone().unwrap();
                assert_eq!(view.state, TestState::Failure);
                assert_eq!(view.code, Some("network"));
                assert_eq!(
                    view.title,
                    "Could not reach 127.0.0.1:".to_owned() + &port.to_string()
                );
            });
            let data = dir.path().join("data.json");
            assert!(
                !std::fs::read_to_string(data)
                    .unwrap_or_default()
                    .contains("admin")
            );
        }
    }
}
