//! The app-wide state views read: the configuration snapshot and the current scope (Home or a
//! project). Views observe the [`AppModel`] entity and re-render when it notifies.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use carapace_core::config::model::AuthMethod;
use carapace_core::config::{ConfigFile, Host, Node, Project};
use carapace_core::error::CommandError;
use carapace_core::vars::{Layers, resolve_host};
use gpui_kit::{App, AppContext, Context, Entity, EventEmitter, Global, Task};

use crate::backend::BackendExt;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Home,
    Project(String),
}

impl Scope {
    pub fn project_id(&self) -> Option<&str> {
        match self {
            Scope::Home => None,
            Scope::Project(id) => Some(id),
        }
    }
}

pub enum ModelEvent {
    ConfigChanged,
    ScopeChanged,
}

pub struct AppModel {
    pub config: Option<ConfigFile>,
    pub load_error: Option<CommandError>,
    pub scope: Scope,
    load: Task<()>,
    /// The number of the latest scope save, and the lock saves write under. A save writes only
    /// while it is still the latest, so saves that finish out of order never leave an older
    /// project behind; the UI thread only bumps the number and never waits on a write.
    scope_saves: Arc<(AtomicU64, Mutex<()>)>,
}

impl EventEmitter<ModelEvent> for AppModel {}

struct GlobalModel(Entity<AppModel>);

impl Global for GlobalModel {}

pub fn init(cx: &mut App) {
    let model = cx.new(|cx| {
        let mut model = AppModel {
            config: None,
            load_error: None,
            scope: Scope::Home,
            load: Task::ready(()),
            scope_saves: Arc::default(),
        };
        model.reload(cx);
        model
    });
    cx.set_global(GlobalModel(model));
}

impl AppModel {
    pub fn global(cx: &App) -> Entity<AppModel> {
        cx.global::<GlobalModel>().0.clone()
    }

    /// The name of a host's jump host: `None` for a direct connection, `Some(None)` when it is
    /// missing from the host's scope.
    pub fn jump_of(&self, host: &Host) -> Option<Option<String>> {
        let id = host.jump_host_id.as_deref()?;
        Some(
            self.host(id)
                .filter(|j| j.project_id == host.project_id)
                .map(|j| j.name.clone()),
        )
    }

    /// `None` before the model exists, as in tests of single views.
    pub fn try_global(cx: &App) -> Option<Entity<AppModel>> {
        cx.try_global::<GlobalModel>().map(|g| g.0.clone())
    }

    /// Reads the configuration file again, off the UI thread.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let store = cx.backend().store.clone();
        let read = cx.backend().blocking(move || store.snapshot());
        self.load = cx.spawn(async move |this, cx| {
            let Some(result) = read.await else {
                return;
            };
            let _ = this.update(cx, |model, cx| {
                let first = model.config.is_none();
                match result {
                    Ok(config) => {
                        // Tunnels deleted by any edit, import or undo stop with their config.
                        let tunnels = cx.backend().tunnels.clone();
                        if !tunnels.is_idle() {
                            let saved = config.clone();
                            drop(
                                cx.backend()
                                    .spawn(async move { tunnels.retain_saved(&saved).await }),
                            );
                        }
                        model.config = Some(config);
                        model.load_error = None;
                    }
                    Err(e) => model.load_error = Some(CommandError::from(e)),
                }
                if first {
                    model.reopen_last_project(cx);
                }
                if let Scope::Project(id) = &model.scope
                    && model.project(id).is_none()
                {
                    model.scope = Scope::Home;
                    cx.emit(ModelEvent::ScopeChanged);
                }
                cx.emit(ModelEvent::ConfigChanged);
                cx.notify();
            });
        });
    }

    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            cx.emit(ModelEvent::ScopeChanged);
            cx.notify();
            self.save_scope(cx);
        }
    }

    /// Saves the scope so the next launch opens on it.
    fn save_scope(&self, cx: &mut Context<Self>) {
        let project = match &self.scope {
            Scope::Home => None,
            Scope::Project(id) => Some(id.clone()),
        };
        let latest = self.scope_saves.clone();
        let number = latest.0.fetch_add(1, Ordering::SeqCst) + 1;
        let store = cx.backend().store.clone();
        let save = cx.backend().blocking(move || {
            let _writing = latest.1.lock().unwrap_or_else(PoisonError::into_inner);
            (latest.0.load(Ordering::SeqCst) == number).then(|| store.set_last_project(project))
        });
        let latest = self.scope_saves.clone();
        cx.spawn(async move |_, cx| {
            if let Some(Some(Ok(settings))) = save.await
                && latest.0.load(Ordering::SeqCst) == number
            {
                cx.update(|cx| crate::settings::remember(settings, cx));
            }
        })
        .detach();
    }

    /// Opens the project of the last session, when it still exists and nothing else was opened
    /// while the configuration loaded.
    fn reopen_last_project(&mut self, cx: &mut Context<Self>) {
        let Some(id) = crate::settings::try_get(cx).and_then(|s| s.last_project.clone()) else {
            return;
        };
        if self.scope != Scope::Home || self.project(&id).is_none() {
            return;
        }
        self.scope = Scope::Project(id.clone());
        cx.emit(ModelEvent::ScopeChanged);
        cx.defer(move |cx| {
            let workspace = crate::shell::workspace::Workspace::global(cx);
            workspace.update(cx, |w, cx| {
                if w.route == crate::shell::workspace::Route::Home && w.active.is_none() {
                    w.navigate(crate::shell::workspace::Route::Project(id), cx);
                }
            });
        });
    }

    pub fn project(&self, id: &str) -> Option<&Project> {
        self.config.as_ref()?.projects.iter().find(|p| p.id == id)
    }

    pub fn projects(&self) -> &[Project] {
        self.config.as_ref().map_or(&[], |c| &c.projects)
    }

    /// The nodes directly under `parent_id` (`None`: the scope's top level), in file order.
    pub fn children<'a>(
        &'a self,
        project_id: Option<&'a str>,
        parent_id: Option<&'a str>,
    ) -> impl Iterator<Item = &'a Node> + 'a {
        self.config
            .iter()
            .flat_map(|c| c.nodes.iter())
            .filter(move |n| n.project_id() == project_id && n.parent_id() == parent_id)
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.config.as_ref()?.nodes.iter().find(|n| n.id() == id)
    }

    pub fn host(&self, id: &str) -> Option<&Host> {
        self.config.as_ref()?.host(id)
    }

    /// The environment a host connects under unless a screen picks one: its project's active
    /// environment; none for a Home host or an unknown one.
    pub fn active_environment(&self, host_id: &str) -> Option<String> {
        let project_id = self.host(host_id)?.project_id.as_deref()?;
        self.project(project_id)?.active_environment_id.clone()
    }

    /// The address fields of `host` resolved with its scope's variables and its project's active
    /// environment, as `user@host:port`. Authentication is left out: a missing secret does not
    /// hide the address.
    pub fn address(&self, host: &Host) -> Address {
        let Some(config) = self.config.as_ref() else {
            return Address::Invalid;
        };
        let project = host.project_id.as_deref().and_then(|p| config.project(p));
        let environment = project.and_then(|p| p.environment(p.active_environment_id.as_deref()?));
        let host = Host {
            auth: AuthMethod::Agent,
            ..host.clone()
        };
        let r = resolve_host(&host, Layers::of(config, project, environment));
        if !r.missing.is_empty() {
            return Address::Missing(r.missing);
        }
        match (r.username, r.hostname, r.port) {
            (Some(user), Some(hostname), Some(port)) if r.errors.is_empty() => Address::Resolved {
                user,
                hostname,
                port,
            },
            _ => Address::Invalid,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    Resolved {
        user: String,
        hostname: String,
        port: u16,
    },
    /// The variables no layer defines, by name.
    Missing(Vec<String>),
    Invalid,
}

#[cfg(test)]
impl AppModel {
    pub fn for_tests(config: ConfigFile) -> Self {
        Self {
            config: Some(config),
            load_error: None,
            scope: Scope::Home,
            load: Task::ready(()),
            scope_saves: Arc::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use carapace_core::config::model::AuthMethod;
    use carapace_core::config::{ConfigFile, Host};

    use super::{Address, AppModel};

    fn model() -> AppModel {
        let config: ConfigFile = serde_json::from_value(serde_json::json!({
            "version": 1,
            "variables": [{ "name": "user", "kind": "plain", "value": "deploy" }],
            "projects": [{
                "id": "p",
                "name": "Shop",
                "variables": [{ "name": "domain", "kind": "plain", "value": "shop.test" }],
                "environments": [{
                    "id": "dev",
                    "name": "Dev",
                    "kind": "development",
                    "variables": [{ "name": "domain", "kind": "plain", "value": "dev.shop.test" }]
                }],
                "activeEnvironmentId": "dev"
            }]
        }))
        .unwrap();
        AppModel::for_tests(config)
    }

    fn host(project: Option<&str>, hostname: &str) -> Host {
        Host {
            id: "h".into(),
            name: "web".into(),
            project_id: project.map(Into::into),
            parent_id: None,
            hostname: hostname.into(),
            port: "2222".into(),
            username: "${user}".into(),
            auth: AuthMethod::Password {
                password: Some("${missing_secret}".into()),
            },
            jump_host_id: None,
            tunnels: Vec::new(),
        }
    }

    #[test]
    fn an_address_uses_the_active_environment_and_ignores_authentication() {
        let model = model();
        assert_eq!(
            model.address(&host(Some("p"), "web.${domain}")),
            Address::Resolved {
                user: "deploy".into(),
                hostname: "web.dev.shop.test".into(),
                port: 2222,
            }
        );
        assert_eq!(
            model.address(&host(None, "web.${domain}")),
            Address::Missing(vec!["domain".into()])
        );
    }
}
