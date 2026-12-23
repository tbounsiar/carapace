//! Opening a host's SSH connection from the UI: resolves the host, runs the core connect and
//! answers its prompts (unknown host key, changed host key, missing or refused secret). One
//! connection per (host, environment), shared by every terminal and files tab of that host.
//!
//! Screens call [`connect`], [`disconnect`] and [`status`], and observe [`Connections`].
//! [`connect`] tells the user about a failure itself; callers only use the result.

mod dialogs;
pub mod prompts;
mod registry;

use std::pin::pin;
use std::sync::Arc;

use carapace_core::error::CommandError;
use carapace_core::keychain::check_secret;
use carapace_core::resolve;
use carapace_core::ssh::{
    ConnectEvent, ConnectionInfo, Credential, Emit, EndReason, SshError, connection_id,
};
use futures::channel::mpsc;
use futures::future::LocalBoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AsyncApp, AsyncWindowContext, Entity, SharedString, Task, Window};

use crate::backend::BackendExt;
use crate::i18n::t;
use crate::model::AppModel;
use crate::ui::DotStatus;
use dialogs::{ChangedKey, SecretAsk};
use prompts::Next;
use registry::SharedFlow;

pub use dialogs::{HostKeyQuestion, ask_test_host_key, ask_test_secret};
pub use registry::{ConnState, ConnectionStatus, Connections, init};

/// Connects `host_id` under `environment_id` (none: no environment), or returns the open
/// connection. Prompts the user when the core asks. A prompt the user closes ends with
/// `cancelled`. A connect already under way for the same connection is joined, not repeated.
/// The flow stops once every caller dropped its task.
pub fn connect(
    host_id: String,
    environment_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<ConnectionInfo, CommandError>> {
    let connections = Connections::global(cx);
    let id = connection_id(&host_id, environment_id.as_deref());
    if let Some(flow) = connections.as_ref().and_then(|c| c.read(cx).running(&id)) {
        return cx.spawn(async move |_| flow.await);
    }
    // Rows the user stops after this point are not started at connect.
    let began = std::time::Instant::now();
    let started = connections.clone().map(|c| {
        let token = c.update(cx, |c, cx| c.begin(&host_id, environment_id.as_deref(), cx));
        (c, token)
    });
    let mut unfinished = Unfinished {
        connect: started.clone().map(|(c, token)| (c, id.clone(), token)),
        cx: cx.to_async(),
    };
    let tracked = id.clone();
    let task = window.spawn(cx, async move |cx| {
        let flow = Flow {
            host_id,
            environment_id,
            connection_id: id,
            connections,
        };
        let result = flow.run(cx).await;
        // Only a connection this flow opened starts its tunnels: one already open has them.
        // Callers that join a running flow share its result and never start them again.
        let fresh = matches!(result, Ok((_, true)));
        let result = result.map(|(info, _)| info);
        unfinished.end(final_state(&result), cx);
        if let Ok(info) = &result {
            // Changes saved while the host was unreachable go up now.
            let conn = info.connection_id.clone();
            let _ = cx.update(|_, cx| {
                let edits = cx.backend().edits.clone();
                drop(
                    cx.backend()
                        .spawn(async move { edits.connection_up(&conn).await }),
                );
            });
            if fresh {
                let info = info.clone();
                let _ = cx.update(|_, cx| crate::tunnels::start_at_connect(&info, began, cx));
            }
        }
        result
    });
    let flow: SharedFlow = task.boxed_local().shared();
    if let Some((c, token)) = started {
        c.update(cx, |c, _| c.track(tracked, token, &flow));
    }
    cx.spawn(async move |_| flow.await)
}

/// The state a connect leaves: idle when the user closed one of its prompts.
fn final_state(result: &Result<ConnectionInfo, CommandError>) -> ConnState {
    match result {
        Ok(_) => ConnState::Connected,
        Err(err) if err.code == cancelled().code => ConnState::Idle,
        Err(_) => ConnState::Failed,
    }
}

/// A connect that has not ended yet. Dropped unended (every caller dropped its task while a
/// prompt was open), it puts the connection back to idle so no screen keeps showing it busy.
struct Unfinished {
    connect: Option<(Entity<Connections>, String, u64)>,
    cx: AsyncApp,
}

impl Unfinished {
    fn end(&mut self, state: ConnState, cx: &mut AsyncWindowContext) {
        if let Some((connections, id, token)) = self.connect.take() {
            connections.update(cx, |c, cx| c.finish(&id, token, state, cx));
        }
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        // The drop may run inside an update of the app: the reset waits for the next turn.
        if let Some((connections, id, token)) = self.connect.take() {
            self.cx
                .spawn(async move |cx| {
                    connections.update(cx, |c, cx| c.finish(&id, token, ConnState::Idle, cx));
                })
                .detach();
        }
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
    let closing = id.clone();
    let run = cx
        .backend()
        .spawn(async move { ssh.disconnect(&closing).await });
    let connections = Connections::global(cx);
    cx.spawn(async move |cx| {
        let result = run
            .await
            .unwrap_or(Err(SshError::Cancelled))
            .map_err(CommandError::from);
        if result.is_ok()
            && let Some(c) = connections
        {
            c.update(cx, |c, cx| {
                c.update_registry(cx, |r| r.ended(&id, EndReason::User))
            });
        }
        result
    })
}

/// [`disconnect`], telling the user when it fails.
pub fn disconnect_notifying(
    host_id: &str,
    environment_id: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    let task = disconnect(host_id, environment_id, cx);
    window
        .spawn(cx, async move |cx| {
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

struct Flow {
    host_id: String,
    environment_id: Option<String>,
    connection_id: String,
    connections: Option<Entity<Connections>>,
}

/// One connect call: what it returned and, when it failed on a changed host key, that key.
struct Attempt {
    /// The connection, and whether this attempt opened it.
    result: Result<(ConnectionInfo, bool), CommandError>,
    changed: Option<ChangedKey>,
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

    async fn run(
        &self,
        cx: &mut AsyncWindowContext,
    ) -> Result<(ConnectionInfo, bool), CommandError> {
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
    ) -> Result<(ConnectionInfo, bool), CommandError> {
        let mut credential: Option<Credential> = None;
        loop {
            let Attempt { result, changed } = self.attempt(credential.take(), cx).await?;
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
                        return Err(err);
                    };
                    self.set_state(ConnState::AwaitingHostKey, cx);
                    if !self.replace_key(changed, cx).await? {
                        return Err(err);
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
                            let subject = self.subject(prompt.kind, cx).await?;
                            let opened = cx
                                .update(|window, cx| {
                                    dialogs::ask_secret(prompt, subject, window, cx)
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
                        None => return Err(cancelled()),
                    }
                }
                Next::Notify => {
                    let _ = cx.update(|window, cx| self.notify(&err, window, cx));
                    return Err(err);
                }
            }
        }
    }

    /// Runs one core connect, answering its host key prompts while it waits.
    async fn attempt(
        &self,
        credential: Option<Credential>,
        cx: &mut AsyncWindowContext,
    ) -> Result<Attempt, CommandError> {
        let (tx, mut events) = mpsc::unbounded::<ConnectEvent>();
        let emit: Emit = Arc::new(move |event| {
            let _ = tx.unbounded_send(event);
        });
        let host_id = self.host_id.clone();
        let environment_id = self.environment_id.clone();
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
                    let current =
                        || resolve::target(&store, &host_id, env).is_ok_and(|now| now == target);
                    let connected = core
                        .connect_timed(&target, credential, &current, emit)
                        .await?;
                    Ok::<_, CommandError>((connected.info, connected.opened.is_some()))
                });
                (cx.spawn(async move |_| run.await), ssh)
            })
            .map_err(|_| cancelled())?;

        let mut run = pin!(run.fuse());
        let mut answers: FuturesUnordered<LocalBoxFuture<'static, (String, bool)>> =
            FuturesUnordered::new();
        let mut open = Vec::new();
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
                        match cx.update(|window, cx| dialogs::ask_host_key(question, window, cx)) {
                            Ok(pending) => {
                                open.push(pending.dialog);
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
        // A prompt the core stopped waiting for has nothing left to answer.
        let _ = cx.update(|window, cx| {
            for id in open {
                window.close_dialog_by_id(id, cx);
            }
        });
        while let Ok(event) = events.try_recv() {
            changed = changed_key(event).or(changed);
        }
        Ok(Attempt { result, changed })
    }

    /// Shows the changed key; `true` once the user replaced it.
    async fn replace_key(
        &self,
        changed: ChangedKey,
        cx: &mut AsyncWindowContext,
    ) -> Result<bool, CommandError> {
        let fingerprint = changed.fingerprint.clone();
        let pending = cx
            .update(|window, cx| dialogs::confirm_replace(changed, window, cx))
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

    /// What the secret unlocks, resolved; the host's templates when that fails.
    async fn subject(
        &self,
        kind: prompts::SecretKind,
        cx: &mut AsyncWindowContext,
    ) -> Result<String, CommandError> {
        let host_id = self.host_id.clone();
        let environment_id = self.environment_id.clone();
        let read = cx
            .update(|_, cx| {
                let store = cx.backend().store.clone();
                let read = cx.backend().blocking(move || {
                    resolve::view(&store, &host_id, environment_id.as_deref()).ok()
                });
                cx.spawn(async move |_| read.await)
            })
            .map_err(|_| cancelled())?;
        let resolved = read.await.flatten();
        cx.update(|_, cx| {
            let model = AppModel::global(cx);
            let model = model.read(cx);
            match model.host(&self.host_id) {
                Some(host) => prompts::subject(kind, resolved.as_ref(), host),
                None => String::new(),
            }
        })
        .map_err(|_| cancelled())
    }

    fn notify(&self, err: &CommandError, window: &mut Window, cx: &mut App) {
        if let Some(names) = prompts::missing_names(err) {
            let model = AppModel::global(cx);
            let model = model.read(cx);
            let environment = self.environment_id.as_deref().and_then(|env| {
                let project = model.host(&self.host_id)?.project_id.as_deref()?;
                Some(model.project(project)?.environment(env)?.name.clone())
            });
            let (title, body) = prompts::missing_text(&names, environment.as_deref());
            window.push_notification(Notification::error(body).title(title).autohide(false), cx);
            return;
        }
        let title = if err.code == "missing_variables" {
            t("hostConnection.missingVariables", "Missing variables")
        } else {
            t("hostConnection.connectionFailed", "Connection failed")
        };
        notify_error(err, title, window, cx);
    }
}

#[cfg(test)]
mod tests;
