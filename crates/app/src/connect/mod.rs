//! Opening a host's SSH connection from the UI: resolves the host, runs the core connect and
//! answers its prompts (unknown host key, changed host key, missing or refused secret). A host
//! with jump hosts is reached through them, connected first ([`route`]). One connection per (host, environment), shared by every terminal and files tab of that host.
//!
//! Screens call [`connect`], [`disconnect`] and [`status`], and observe [`Connections`].
//! [`connect`] tells the user about a failure itself; callers only use the result.

mod dialogs;
pub mod prompts;
mod registry;
mod route;

use std::pin::pin;
use std::sync::{Arc, OnceLock};

use carapace_core::error::CommandError;
use carapace_core::keychain::check_secret;
use carapace_core::resolve;
use carapace_core::ssh::{
    ConnectEvent, ConnectionInfo, Credential, Emit, Hop, SshError, SshManager, Target,
    connection_id,
};
use futures::channel::mpsc;
use futures::future::LocalBoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AsyncWindowContext, Entity, SharedString, Task, Window};

use crate::backend::BackendExt;
use crate::i18n::t;
use crate::model::AppModel;
use crate::ui::DotStatus;
use dialogs::{ChangedKey, CloseOnDrop, SecretAsk};
use prompts::{HopContext, Next};
use route::{Failure, LegResult};

pub use dialogs::{HostKeyQuestion, ask_test_host_key, ask_test_secret};
pub use registry::{ConnState, ConnectionStatus, Connections, init, jump_ended_text};
pub use route::name_list;

/// Connects `host_id` under `environment_id` (none: no environment), or returns the open
/// connection. Prompts the user when the core asks. A prompt the user closes ends with
/// `cancelled`. A connect already under way for the same connection is joined, not repeated.
/// The flow stops once every caller dropped its task, or on [`cancel`].
pub fn connect(
    host_id: String,
    environment_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<ConnectionInfo, CommandError>> {
    let connections = Connections::global(cx);
    let id = connection_id(&host_id, environment_id.as_deref());
    if let Some(c) = &connections {
        c.update(cx, |c, _| c.asked_for(&id));
    }
    if let Some(flow) = connections.as_ref().and_then(|c| c.read(cx).running(&id)) {
        return cx.spawn(async move |_| flow.await);
    }
    route::start(host_id, environment_id, connections, window, cx)
}

/// Stops the connect of `host_id` under way: its prompts close, and so do the jump hosts it
/// opened that nothing else needs. Nothing is notified, the user asked for it.
pub fn cancel(host_id: &str, environment_id: Option<&str>, cx: &mut App) {
    let id = connection_id(host_id, environment_id);
    if let Some(c) = Connections::global(cx) {
        c.update(cx, |c, _| c.cancel(&id));
    }
}

/// Closes the connection of `host_id` under `environment_id`, with its terminals and panes.
pub fn disconnect(
    host_id: &str,
    environment_id: Option<&str>,
    cx: &mut App,
) -> Task<Result<(), CommandError>> {
    let id = connection_id(host_id, environment_id);
    let ssh = cx.backend().ssh.clone();
    let run = cx.backend().spawn(async move { ssh.disconnect(&id).await });
    // The registry follows the core's own end event. A server slow to close can outlast a
    // reconnect, which must not be marked as ended here.
    cx.spawn(async move |_| {
        run.await
            .unwrap_or(Err(SshError::Cancelled))
            .map_err(CommandError::from)
    })
}

/// [`disconnect`], telling the user when it fails. Asks first when other hosts are connected
/// through this one.
pub fn disconnect_notifying(
    host_id: &str,
    environment_id: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    let host_id = host_id.to_owned();
    let environment_id = environment_id.map(str::to_owned);
    let id = connection_id(&host_id, environment_id.as_deref());
    let ssh = cx.backend().ssh.clone();
    let behind = cx.backend().spawn(async move { ssh.behind(&id).await });
    window
        .spawn(cx, async move |cx| {
            let behind = behind.await.unwrap_or_default();
            if !behind.is_empty() {
                let asked = cx.update(|window, cx| {
                    let model = AppModel::global(cx);
                    let model = model.read(cx);
                    let name = |id: &str| model.host(id).map(|h| h.name.clone());
                    let jump = name(&host_id).unwrap_or_default();
                    let names = behind.iter().filter_map(|c| name(&c.host_id)).collect();
                    dialogs::confirm_disconnect(jump, names, window, cx)
                });
                let Ok(pending) = asked else { return };
                if pending.answer.await != Ok(true) {
                    return;
                }
            }
            let Ok(task) = cx.update(|_, cx| disconnect(&host_id, environment_id.as_deref(), cx))
            else {
                return;
            };
            if let Err(err) = task.await {
                let _ = cx.update(|window, cx| {
                    notify_error(
                        &err,
                        t("hostConnection.disconnectFailed", "Disconnect failed"),
                        window,
                        cx,
                    )
                });
            }
        })
        .detach();
}

/// The connection of `host_id` under its active environment, as screens show it.
pub fn connection_status(host_id: &str, cx: &App) -> ConnectionStatus {
    let environment = AppModel::global(cx).read(cx).active_environment(host_id);
    match Connections::global(cx) {
        Some(c) => c.read(cx).registry.status(host_id, environment.as_deref()),
        None => registry::status_of(ConnState::Idle, None),
    }
}

/// "Connecting to bastion (1 of 3)" while the route of `host_id` is being connected; `None` for a
/// host without jump hosts.
pub fn progress(host_id: &str, environment_id: Option<&str>, cx: &App) -> Option<SharedString> {
    let connections = Connections::global(cx)?.read(cx);
    connections.registry.progress(host_id, environment_id)
}

/// What is known of the past ends of a connection.
#[derive(Debug, Default, PartialEq)]
pub struct LastEnd {
    /// How many times it ended. An end is not told when a new attempt replaces the connection
    /// before it is.
    pub ends: u64,
    /// How many attempts started.
    pub starts: u64,
    /// The name of the jump host that took it with it the last time.
    pub jump: Option<String>,
}

pub fn last_end(host_id: &str, environment_id: Option<&str>, cx: &App) -> LastEnd {
    let id = connection_id(host_id, environment_id);
    let entry = Connections::global(cx).and_then(|c| c.read(cx).registry.get(&id).cloned());
    entry.map_or_else(LastEnd::default, |e| LastEnd {
        ends: e.ends,
        starts: e.starts,
        jump: e.jump.and_then(|jump| registry::host_name(&jump, cx)),
    })
}

/// The Cancel button of a screen waiting for the connection of `host_id`.
pub fn cancel_button(host_id: &str, environment_id: Option<&str>) -> Button {
    let (host_id, environment_id) = (host_id.to_owned(), environment_id.map(str::to_owned));
    Button::new("connect-cancel")
        .small()
        .label(t("jumpHost.cancel", "Cancel"))
        .on_click(move |_, _, cx| cancel(&host_id, environment_id.as_deref(), cx))
}

/// The state shown for a host's connection (the dot in the sidebar and on its tabs).
#[allow(dead_code, reason = "called by the terminal and files tabs")]
pub fn status(host_id: &str, cx: &App) -> DotStatus {
    connection_status(host_id, cx).dot
}

fn cancelled() -> CommandError {
    CommandError::from(SshError::Cancelled)
}

fn notify_error(err: &CommandError, title: SharedString, window: &mut Window, cx: &mut App) {
    window.push_notification(
        Notification::error(prompts::error_text(err)).title(title),
        cx,
    );
}

/// The connect of one host, with its jump hosts already up.
struct Flow {
    host_id: String,
    environment_id: Option<String>,
    connection_id: String,
    connections: Option<Entity<Connections>>,
    /// Its place in the route it is connected for; `None` for a direct connection.
    hop: Option<HopContext>,
    /// The jump hosts connected for it. A host edited since to take another route is refused.
    route: Option<Vec<Hop>>,
}

/// One connect call: what it returned and, when it failed on a changed host key, that key.
struct Attempt {
    /// The connection, and whether this attempt opened it.
    result: Result<(ConnectionInfo, bool), CommandError>,
    changed: Option<ChangedKey>,
    /// What it connected to, once resolved.
    target: Option<Target>,
}

/// A connection the core opened, on its way to the screen that asked for it. Dropped before it
/// gets there (cancelled at that moment), it is closed: no screen would show it.
struct Undelivered {
    ssh: Option<Arc<SshManager>>,
    connection_id: String,
    runtime: tokio::runtime::Handle,
}

impl Undelivered {
    /// Called on the core runtime.
    fn new(ssh: Arc<SshManager>, info: &ConnectionInfo) -> Self {
        Self {
            ssh: Some(ssh),
            connection_id: info.connection_id.clone(),
            runtime: tokio::runtime::Handle::current(),
        }
    }

    fn delivered(mut self) {
        self.ssh = None;
    }
}

impl Drop for Undelivered {
    fn drop(&mut self) {
        if let Some(ssh) = self.ssh.take() {
            let id = std::mem::take(&mut self.connection_id);
            self.runtime
                .spawn(async move { ssh.disconnect_if_unused(&id, 0).await });
        }
    }
}

fn changed_key(event: ConnectEvent) -> Option<ChangedKey> {
    match event {
        ConnectEvent::HostKeyChanged {
            hostname,
            port,
            algorithm,
            fingerprint,
            known_fingerprints,
        } => Some(ChangedKey {
            hostname,
            port,
            algorithm,
            fingerprint,
            known: known_fingerprints,
        }),
        _ => None,
    }
}

impl Flow {
    fn set_state(&self, state: ConnState, cx: &mut AsyncWindowContext) {
        if let Some(c) = &self.connections {
            c.update(cx, |c, cx| {
                c.update_registry(cx, |r| r.set_state(&self.connection_id, state))
            });
        }
    }

    async fn run(&self, cx: &mut AsyncWindowContext) -> LegResult {
        let mut asking: Option<SecretAsk> = None;
        let result = self.run_asking(&mut asking, cx).await;
        if let Some(ask) = asking {
            let _ = cx.update(|window, cx| ask.close(window, cx));
        }
        result
    }

    /// The connect loop. A credential prompt stays open in `asking` while its secret is tried,
    /// so a refusal shows in the same dialog.
    async fn run_asking(
        &self,
        asking: &mut Option<SecretAsk>,
        cx: &mut AsyncWindowContext,
    ) -> LegResult {
        let mut credential: Option<Credential> = None;
        // What the prompts of this connect show: an answer never goes to a host edited since.
        let mut shown: Option<Target> = None;
        loop {
            let Attempt {
                result,
                changed,
                target,
            } = self.attempt(credential.take(), shown.clone(), cx).await?;
            shown = shown.or(target);
            let err = match result {
                Ok(info) => return Ok(info),
                Err(err) => err,
            };
            let auth = cx
                .update(|_, cx| {
                    AppModel::global(cx)
                        .read(cx)
                        .host(&self.host_id)
                        .map(|h| h.auth.clone())
                })
                .map_err(|_| cancelled())?;
            let next = prompts::after_failure(auth.as_ref(), err.code, changed.is_some());
            let reuse = match (&next, asking.as_ref()) {
                (Next::Ask(prompt), Some(ask)) => ask.kind() == prompt.kind,
                _ => false,
            };
            if !reuse && let Some(ask) = asking.take() {
                let _ = cx.update(|window, cx| ask.close(window, cx));
            }
            match next {
                Next::ConfirmReplace => {
                    let Some(changed) = changed else {
                        return Err(err.into());
                    };
                    self.set_state(ConnState::AwaitingHostKey, cx);
                    if !self.replace_key(changed, cx).await? {
                        return Err(Failure::declined(err));
                    }
                    self.set_state(ConnState::Connecting, cx);
                }
                Next::Ask(prompt) => {
                    let ask = match asking {
                        Some(ask) => {
                            cx.update(|window, cx| ask.refused(window, cx))
                                .map_err(|_| cancelled())?;
                            ask
                        }
                        None => {
                            let Some(target) = &shown else {
                                return Err(err.into());
                            };
                            let subject = prompts::subject(prompt.kind, target);
                            let opened = cx
                                .update(|window, cx| {
                                    dialogs::ask_secret(
                                        prompt,
                                        subject,
                                        self.hop.as_ref(),
                                        window,
                                        cx,
                                    )
                                })
                                .map_err(|_| cancelled())?;
                            asking.insert(opened)
                        }
                    };
                    match ask.next().await {
                        Some(typed) => {
                            self.set_state(ConnState::Connecting, cx);
                            credential = Some(typed);
                        }
                        None => return Err(cancelled().into()),
                    }
                }
                // Rejected in its prompt.
                Next::Notify if err.code == SshError::HostKeyRejected.code() => {
                    return Err(Failure {
                        quiet: false,
                        ..Failure::declined(err)
                    });
                }
                Next::Notify => return Err(err.into()),
            }
        }
    }

    /// Runs one core connect, answering its host key prompts while it waits. Refused when the
    /// host is no longer the one `shown`.
    async fn attempt(
        &self,
        credential: Option<Credential>,
        shown: Option<Target>,
        cx: &mut AsyncWindowContext,
    ) -> Result<Attempt, CommandError> {
        let (tx, mut events) = mpsc::unbounded::<ConnectEvent>();
        let emit: Emit = Arc::new(move |event| {
            let _ = tx.unbounded_send(event);
        });
        let host_id = self.host_id.clone();
        let environment_id = self.environment_id.clone();
        let route = self.route.clone();
        let resolved = Arc::new(OnceLock::new());
        let found = resolved.clone();
        // Dropped with this attempt (cancelled, or nobody waits any more): the core stops too.
        let (_connecting, cancel) = tokio::sync::oneshot::channel();
        let (run, ssh) = cx
            .update(|_, cx| {
                let backend = cx.backend();
                let store = backend.store.clone();
                let ssh = backend.ssh.clone();
                let core = ssh.clone();
                let run = backend.spawn(async move {
                    if let Some(c) = &credential {
                        check_secret(&c.secret)?;
                    }
                    let env = environment_id.as_deref();
                    let target = resolve::target(&store, &host_id, env)?;
                    if route.is_some_and(|r| r != target.route)
                        || shown.is_some_and(|s| s != target)
                    {
                        return Err(SshError::HostChanged.into());
                    }
                    let _ = found.set(target.clone());
                    let current =
                        || resolve::target(&store, &host_id, env).is_ok_and(|now| now == target);
                    let connected = core
                        .connect_timed(&target, credential, &current, cancel, emit)
                        .await?;
                    let fresh = connected
                        .opened
                        .is_some()
                        .then(|| Undelivered::new(core, &connected.info));
                    Ok::<_, CommandError>((connected.info, fresh))
                });
                (cx.spawn(async move |_| run.await), ssh)
            })
            .map_err(|_| cancelled())?;

        let mut run = pin!(run.fuse());
        let mut answers: FuturesUnordered<LocalBoxFuture<'static, (String, bool)>> =
            FuturesUnordered::new();
        // Closed with the attempt: a prompt the core stopped waiting for has nothing to answer.
        let mut open: Vec<CloseOnDrop> = Vec::new();
        let mut changed = None;
        let result = loop {
            futures::select_biased! {
                (request_id, accept) = answers.select_next_some() => {
                    // A request already gone (timed out) fails the connect by itself.
                    let _ = ssh.answer_host_key(&request_id, accept);
                    if accept {
                        self.set_state(ConnState::Authenticating, cx);
                    }
                }
                event = events.select_next_some() => match event {
                    ConnectEvent::Status { state } => self.set_state(state.into(), cx),
                    ConnectEvent::HostKeyPrompt { request_id, hostname, port, algorithm, fingerprint, .. } => {
                        self.set_state(ConnState::AwaitingHostKey, cx);
                        let question = HostKeyQuestion { hostname, port, algorithm, fingerprint };
                        match cx.update(|window, cx| dialogs::ask_host_key(question, self.hop.as_ref(), window, cx)) {
                            Ok(pending) => {
                                open.push(pending.close);
                                answers.push(
                                    async move { (request_id, pending.answer.await == Ok(true)) }
                                        .boxed_local(),
                                );
                            }
                            Err(_) => {
                                let _ = ssh.answer_host_key(&request_id, false);
                            }
                        }
                    }
                    other => changed = changed_key(other).or(changed),
                },
                result = run => break result.unwrap_or_else(|| Err(cancelled())),
            }
        };
        while let Ok(event) = events.try_recv() {
            changed = changed_key(event).or(changed);
        }
        let result = result.map(|(info, fresh)| {
            let opened = fresh.is_some();
            fresh.into_iter().for_each(Undelivered::delivered);
            (info, opened)
        });
        Ok(Attempt {
            result,
            changed,
            target: resolved.get().cloned(),
        })
    }

    /// Shows the changed key; `true` once the user replaced it.
    async fn replace_key(
        &self,
        changed: ChangedKey,
        cx: &mut AsyncWindowContext,
    ) -> Result<bool, CommandError> {
        let fingerprint = changed.fingerprint.clone();
        let pending = cx
            .update(|window, cx| dialogs::confirm_replace(changed, self.hop.as_ref(), window, cx))
            .map_err(|_| cancelled())?;
        if pending.answer.await != Ok(true) {
            return Ok(false);
        }
        let replaced = cx
            .update(|_, cx| {
                cx.backend()
                    .ssh
                    .replace_host_key(&self.connection_id, &fingerprint)
            })
            .map_err(|_| cancelled())?;
        match replaced {
            Ok(()) => Ok(true),
            Err(e) => {
                let err = CommandError::from(e);
                let _ = cx.update(|window, cx| {
                    notify_error(
                        &err,
                        t("hostConnection.keyNotReplaced", "Host key not replaced"),
                        window,
                        cx,
                    )
                });
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod route_tests;
#[cfg(test)]
mod tests;
