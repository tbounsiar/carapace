//! SSH tunnels: saved local forwards of a host, run on the connection of its active environment.
//! [`Running`] mirrors the core's tunnel list for the views and adds what only the app knows (a
//! start under way, a start that failed). Edits go through [`edit`], which rewrites the host's
//! whole list from the saved one.

mod form;
pub mod state;
mod tab;

use std::collections::{HashMap, HashSet};

use carapace_core::config::{ConfigError, TunnelInput};
use carapace_core::error::CommandError;
use carapace_core::ssh::{ConnectionInfo, connection_id};
use carapace_core::tunnel::{self, State, Status};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, Task, Window};

use crate::backend::BackendExt;
use crate::i18n::{error_text, t, tf};
use crate::model::AppModel;
pub use form::{open_add, open_duplicate, open_edit};
use state::{Pending, Row};
pub use tab::open;

type Key = (String, String);

pub struct Running {
    statuses: Vec<Status>,
    pending: HashMap<Key, Pending>,
    /// Start flows under way, numbered; replaced by the next start of the same row, dropped by a
    /// stop, removed by themselves when done.
    starts: HashMap<Key, (u64, Task<()>)>,
    /// When the user last stopped each row: a connect that began before that does not start
    /// the row at connect.
    stopped_at: HashMap<Key, std::time::Instant>,
    /// The last number given to a start flow. Batches use it in their key too, so a later batch
    /// never drops an earlier one's task.
    tasks: u64,
    #[cfg(test)]
    at_connect_runs: usize,
    _watch: Task<()>,
}

struct GlobalRunning(Entity<Running>);

impl Global for GlobalRunning {}

pub fn init(cx: &mut App) {
    let running = cx.new(|cx| {
        let mut running = Running::empty();
        running.follow(cx);
        running
    });
    cx.set_global(GlobalRunning(running));
    cx.on_app_quit(|cx| {
        let tunnels = cx.backend().tunnels.clone();
        let done = cx.backend().spawn(async move { tunnels.shutdown().await });
        async move {
            done.await;
        }
    })
    .detach();
}

impl Running {
    fn empty() -> Self {
        Self {
            statuses: Vec::new(),
            pending: HashMap::new(),
            starts: HashMap::new(),
            stopped_at: HashMap::new(),
            tasks: 0,
            #[cfg(test)]
            at_connect_runs: 0,
            _watch: Task::ready(()),
        }
    }

    pub fn global(cx: &App) -> Option<Entity<Running>> {
        cx.try_global::<GlobalRunning>().map(|g| g.0.clone())
    }

    /// Re-reads the core's list whenever it changes (not on byte counts: see [`Self::refresh`]).
    fn follow(&mut self, cx: &mut Context<Self>) {
        let mut changes = cx.backend().tunnels.subscribe();
        self.refresh(cx);
        self._watch = cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this.update(cx, |r, cx| r.refresh(cx)).is_err() {
                    break;
                }
            }
        });
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let statuses = cx.backend().tunnels.list();
        if statuses != self.statuses {
            self.statuses = statuses;
            cx.notify();
        }
    }

    pub fn row(&self, connection_id: &str, tunnel_id: &str) -> Row {
        let status = self
            .statuses
            .iter()
            .find(|s| s.connection_id == connection_id && s.tunnel_id == tunnel_id);
        let pending = self
            .pending
            .get(&(connection_id.to_owned(), tunnel_id.to_owned()));
        Row::of(status, pending)
    }

    /// The tunnels listening on a connection.
    pub fn listening_on(&self, connection_id: &str) -> usize {
        self.statuses
            .iter()
            .filter(|s| s.connection_id == connection_id && s.state == State::Listening)
            .count()
    }

    fn listens(&self, connection_id: &str, tunnel_id: &str) -> bool {
        self.statuses.iter().any(|s| {
            s.connection_id == connection_id
                && s.tunnel_id == tunnel_id
                && s.state == State::Listening
        })
    }

    /// Listening tunnels of `host_id` on connections other than `except`: (connection id, count),
    /// sorted by connection id.
    pub fn elsewhere(&self, host_id: &str, except: &str) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for s in &self.statuses {
            if s.host_id != host_id || s.connection_id == except || s.state != State::Listening {
                continue;
            }
            match out.iter_mut().find(|(c, _)| *c == s.connection_id) {
                Some((_, n)) => *n += 1,
                None => out.push((s.connection_id.clone(), 1)),
            }
        }
        out.sort();
        out
    }

    /// Listening tunnels of any of these hosts, every connection.
    pub fn listening_of(&self, hosts: &HashSet<String>) -> usize {
        self.statuses
            .iter()
            .filter(|s| hosts.contains(&s.host_id) && s.state == State::Listening)
            .count()
    }

    /// The connections holding an instance of the tunnel, listening or ended.
    pub fn instances(&self, host_id: &str, tunnel_id: &str) -> Vec<String> {
        self.statuses
            .iter()
            .filter(|s| s.host_id == host_id && s.tunnel_id == tunnel_id)
            .map(|s| s.connection_id.clone())
            .collect()
    }

    fn set_pending(&mut self, key: Key, pending: Option<Pending>, cx: &mut Context<Self>) {
        match pending {
            Some(p) => self.pending.insert(key, p),
            None => self.pending.remove(&key),
        };
        cx.notify();
    }

    fn starting(&self, key: &Key) -> bool {
        self.pending.get(key) == Some(&Pending::Starting)
    }

    fn next_task(&mut self) -> u64 {
        self.tasks += 1;
        self.tasks
    }

    /// Forgets start flow `n` under `key` once it is done, unless a newer flow replaced it.
    fn finished(&mut self, key: &Key, n: u64) {
        if self.starts.get(key).is_some_and(|(m, _)| *m == n) {
            self.starts.remove(key);
        }
    }
}

/// Whether the user stopped a row after a connect that began at `began`.
fn stopped_during(stopped: Option<&std::time::Instant>, began: std::time::Instant) -> bool {
    stopped.is_some_and(|at| *at >= began)
}

/// The text a failed start leaves on its row.
fn start_failure(err: &CommandError) -> SharedString {
    match crate::connect::prompts::missing_names(err) {
        Some(names) => tf(
            "projectTree.hostDialog.missing",
            "Missing: {names}",
            &[("names", &names.join(", "))],
        ),
        None => error_text(err),
    }
}

fn not_connected(host_id: &str, cx: &App) -> SharedString {
    let name = AppModel::global(cx)
        .read(cx)
        .host(host_id)
        .map(|h| h.name.clone())
        .unwrap_or_default();
    tf(
        "tunnels.notConnected",
        "Not started: {host} is not connected.",
        &[("host", &name)],
    )
}

/// Resolves and starts one tunnel on the core runtime. `Ok(())` also for a start cancelled by a
/// stop that ran meanwhile: the row then shows Stopped.
fn run_start(
    host_id: String,
    environment_id: Option<String>,
    tunnel_id: String,
    since: Option<u64>,
    cx: &App,
) -> impl std::future::Future<Output = Result<(), CommandError>> + use<> {
    let backend = cx.backend();
    let (store, ssh, tunnels) = (
        backend.store.clone(),
        backend.ssh.clone(),
        backend.tunnels.clone(),
    );
    let run = backend.spawn(async move {
        match tunnels
            .start_saved(
                &store,
                &ssh,
                &host_id,
                environment_id.as_deref(),
                &tunnel_id,
                since,
            )
            .await
        {
            Err(err) if err.code != "cancelled" => Err(err),
            _ => Ok(()),
        }
    });
    async move {
        run.await
            .unwrap_or_else(|| Err(CommandError::new("cancelled", "the app is quitting")))
    }
}

/// Starts a tunnel under the host's active environment, connecting first through the usual
/// connect flow (prompts, notifications) when needed.
pub fn start(host_id: String, tunnel_id: String, window: &mut Window, cx: &mut App) {
    let Some(running) = Running::global(cx) else {
        return;
    };
    let environment = AppModel::global(cx).read(cx).active_environment(&host_id);
    let key = (
        connection_id(&host_id, environment.as_deref()),
        tunnel_id.clone(),
    );
    if running.read(cx).starting(&key) {
        return;
    }
    // Taken now: a Stop clicked after this, even if its task runs first, cancels the start.
    let since = Some(cx.backend().tunnels.epoch(&key.0, &key.1));
    running.update(cx, |r, cx| {
        r.set_pending(key.clone(), Some(Pending::Starting), cx)
    });
    // Returns at once when connected.
    let connecting = crate::connect::connect(host_id.clone(), environment.clone(), window, cx);
    let task_key = key.clone();
    running.update(cx, |r, cx| {
        let n = r.next_task();
        let task = cx.spawn(async move |this, cx| {
            let outcome = match connecting.await {
                Ok(_) => {
                    let run = cx
                        .update(|cx| run_start(host_id.clone(), environment, tunnel_id, since, cx));
                    run.await.map_err(|e| start_failure(&e))
                }
                // The connect flow has told the user why.
                Err(_) => Err(cx.update(|cx| not_connected(&host_id, cx))),
            };
            let _ = this.update(cx, |r, cx| {
                r.set_pending(key.clone(), outcome.err().map(Pending::Failed), cx);
                r.refresh(cx);
                r.finished(&key, n);
            });
        });
        r.starts.insert(task_key, (n, task));
    });
}

/// Stops one running tunnel; also clears a failure shown on its row.
pub fn stop(connection_id: String, tunnel_id: String, cx: &mut App) {
    if let Some(running) = Running::global(cx) {
        running.update(cx, |r, cx| {
            let key = (connection_id.clone(), tunnel_id.clone());
            r.starts.remove(&key);
            r.stopped_at.insert(key.clone(), std::time::Instant::now());
            r.set_pending(key, None, cx);
        });
    }
    // Called here, not in the task: the call itself cancels starts asked before it.
    let stopping = cx.backend().tunnels.stop(&connection_id, &tunnel_id);
    drop(cx.backend().spawn(stopping));
}

/// Stops every tunnel of `host_id` running on `connection`.
pub fn stop_on(host_id: String, connection: String, cx: &mut App) {
    let tunnels = cx.backend().tunnels.clone();
    drop(cx.backend().spawn(async move {
        tunnels
            .stop_where(move |c, h, _| c == connection && h == host_id)
            .await
    }));
}

/// The host's "start at connect" tunnels listening on `connection`.
pub fn at_connect_listening(connection: &str, host_id: &str, cx: &App) -> usize {
    let Some(running) = Running::global(cx) else {
        return 0;
    };
    let model = AppModel::global(cx);
    let Some(host) = model.read(cx).host(host_id) else {
        return 0;
    };
    let running = running.read(cx);
    host.tunnels
        .iter()
        .filter(|t| t.start_at_connect && running.listens(connection, &t.id))
        .count()
}

/// After a connection the user opened: starts the host's "start at connect" tunnels on it.
/// Failures show on their rows and in one notification; successes stay silent.
pub fn start_at_connect(info: &ConnectionInfo, began: std::time::Instant, cx: &mut App) {
    let Some(running) = Running::global(cx) else {
        return;
    };
    #[cfg(test)]
    running.update(cx, |r, _| r.at_connect_runs += 1);
    let model = AppModel::global(cx);
    let Some(host) = model.read(cx).host(&info.host_id).cloned() else {
        return;
    };
    let ids: Vec<String> = host
        .tunnels
        .iter()
        .filter(|t| t.start_at_connect)
        .map(|t| t.id.clone())
        .filter(|id| {
            let r = running.read(cx);
            let key = (info.connection_id.clone(), id.clone());
            // A manual Start that opened this connection is already starting the row, and a
            // row the user stopped while this connect ran stays stopped.
            !r.row(&info.connection_id, id).running()
                && !r.starting(&key)
                && !stopped_during(r.stopped_at.get(&key), began)
        })
        .collect();
    if ids.is_empty() {
        return;
    }
    let mut runs = Vec::new();
    for id in &ids {
        let key = (info.connection_id.clone(), id.clone());
        running.update(cx, |r, cx| r.set_pending(key, Some(Pending::Starting), cx));
        let since = Some(cx.backend().tunnels.epoch(&info.connection_id, id));
        runs.push(run_start(
            info.host_id.clone(),
            info.environment_id.clone(),
            id.clone(),
            since,
            cx,
        ));
    }
    let connection = info.connection_id.clone();
    running.update(cx, |r, cx| {
        let n = r.next_task();
        let task_key = (connection.clone(), format!("#batch-{n}"));
        let done_key = task_key.clone();
        let task = cx.spawn(async move |this, cx| {
            let results = futures::future::join_all(runs).await;
            let failed = results.iter().filter(|r| r.is_err()).count();
            let _ = this.update(cx, |r, cx| {
                for (id, result) in ids.into_iter().zip(results) {
                    let pending = result.err().map(|e| Pending::Failed(start_failure(&e)));
                    r.set_pending((connection.clone(), id), pending, cx);
                }
                r.refresh(cx);
            });
            if failed > 0 {
                cx.update(|cx| {
                    let note = Notification::warning(tf(
                        "tunnels.notStarted.text",
                        "{count, plural, one {# tunnel of {host} did not start.} other {# tunnels of {host} did not start.}} See its Tunnels tab.",
                        &[("count", &failed.to_string()), ("host", &host.name)],
                    ))
                    .title(t("tunnels.notStarted.title", "Tunnels not started"));
                    push(note, cx);
                });
            }
            // Last: removing the entry drops this task's own handle.
            let _ = this.update(cx, |r, _| r.finished(&done_key, n));
        });
        r.starts.insert(task_key, (n, task));
    });
}

fn push(note: Notification, cx: &mut App) {
    if let Some(window) = cx
        .active_window()
        .or_else(|| cx.windows().into_iter().next())
    {
        let _ = window.update(cx, |_, window, cx| window.push_notification(note, cx));
    }
}

/// Rewrites the saved tunnels of `host_id` with `change` applied to the list as saved, read and
/// written under the store's lock, then reloads the model.
pub fn edit(
    host_id: String,
    change: impl FnOnce(&mut Vec<TunnelInput>) -> Result<(), ConfigError> + Send + 'static,
    then: impl FnOnce(Result<(), CommandError>, &mut App) + 'static,
    cx: &mut App,
) {
    let store = cx.backend().store.clone();
    crate::manage::call(
        async move {
            store.edit_tunnels(&host_id, change)?;
            Ok(())
        },
        then,
        cx,
    );
}

/// Turns "Start at connect" on or off.
pub fn set_at_connect(host_id: String, tunnel_id: String, on: bool, cx: &mut App) {
    edit(
        host_id,
        move |list| {
            if let Some(t) = list
                .iter_mut()
                .find(|t| t.id.as_deref() == Some(&tunnel_id))
            {
                t.start_at_connect = on;
            }
            Ok(())
        },
        |result, cx| {
            if let Err(e) = result {
                crate::manage::notify_error(t("tunnels.notSaved", "Tunnel not saved"), &e, cx);
            }
        },
        cx,
    );
}

/// Asks, then stops the tunnel's running instances and deletes it.
pub fn delete(host_id: String, tunnel_id: String, window: &mut Window, cx: &mut App) {
    let model = AppModel::global(cx);
    let Some(saved) = model
        .read(cx)
        .host(&host_id)
        .and_then(|h| h.tunnels.iter().find(|t| t.id == tunnel_id))
        .cloned()
    else {
        return;
    };
    let running = Running::global(cx)
        .map(|r| {
            r.read(cx)
                .instances(&host_id, &tunnel_id)
                .iter()
                .any(|c| r.read(cx).row(c, &tunnel_id).running())
        })
        .unwrap_or(false);
    let title = tf(
        "tunnels.deleteTitle",
        "Delete tunnel {name}?",
        &[("name", &tunnel::display_name(&saved))],
    );
    let note = running.then(|| {
        t(
            "tunnels.deleteRunning",
            "It is stopped first and its open connections close.",
        )
    });
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (host_id, tunnel_id) = (host_id.clone(), tunnel_id.clone());
        let alert = alert
            .title(title.clone())
            .show_cancel(true)
            .cancel_text(t("common.cancel", "Cancel"))
            .ok_text(t("common.delete", "Delete"))
            .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
            .button_props(
                gpui_kit::component::dialog::DialogButtonProps::default().on_ok(move |_, _, cx| {
                    remove(host_id.clone(), tunnel_id.clone(), cx);
                    true
                }),
            );
        match &note {
            Some(note) => alert.description(note.clone()),
            None => alert,
        }
    });
}

fn remove(host_id: String, tunnel_id: String, cx: &mut App) {
    if let Some(running) = Running::global(cx) {
        running.update(cx, |r, cx| {
            r.pending.retain(|(_, id), _| *id != tunnel_id);
            r.starts.retain(|(_, id), _| *id != tunnel_id);
            cx.notify();
        });
    }
    let backend = cx.backend();
    let (store, tunnels) = (backend.store.clone(), backend.tunnels.clone());
    crate::manage::call(
        async move {
            store.edit_tunnels(&host_id, |list| {
                list.retain(|t| t.id.as_deref() != Some(&tunnel_id));
                Ok(())
            })?;
            // Every instance, listening, ended or still starting, under any environment.
            tunnels.retain_saved(&store.snapshot()?).await;
            Ok(())
        },
        |result, cx| {
            if let Err(e) = result {
                crate::manage::notify_error(t("tunnels.notDeleted", "Tunnel not deleted"), &e, cx);
            }
        },
        cx,
    );
}

/// "· 2 tunnels" for the dashboard card while tunnels of the active environment listen.
pub fn card_details(host_id: &str, cx: &App) -> Option<SharedString> {
    let environment = AppModel::global(cx).read(cx).active_environment(host_id);
    let n = Running::global(cx)?
        .read(cx)
        .listening_on(&connection_id(host_id, environment.as_deref()));
    (n > 0).then(|| {
        tf(
            "tunnels.count",
            "{count, plural, one {# tunnel} other {# tunnels}}",
            &[("count", &n.to_string())],
        )
    })
}

/// The line the host delete confirmation adds when tunnels of these hosts run.
pub fn delete_line(hosts: &HashSet<String>, cx: &App) -> String {
    let n = Running::global(cx).map_or(0, |r| r.read(cx).listening_of(hosts));
    if n == 0 {
        return String::new();
    }
    format!(
        " {}",
        tf(
            "tunnels.hostDeleteLine",
            "{count, plural, one {# running tunnel will stop.} other {# running tunnels will stop.}}",
            &[("count", &n.to_string())],
        )
    )
}

#[cfg(test)]
pub(crate) fn init_for_tests(cx: &mut App) -> Entity<Running> {
    let running = cx.new(|cx| {
        let mut running = Running::empty();
        running.follow(cx);
        running
    });
    cx.set_global(GlobalRunning(running.clone()));
    running
}

#[cfg(test)]
impl Running {
    pub(crate) fn set_statuses_for_tests(&mut self, statuses: Vec<Status>) {
        self.statuses = statuses;
    }

    pub(crate) fn start_flows_for_tests(&self) -> usize {
        self.starts.len()
    }

    pub(crate) fn at_connect_runs_for_tests(&self) -> usize {
        self.at_connect_runs
    }
}

#[cfg(test)]
mod tests;
