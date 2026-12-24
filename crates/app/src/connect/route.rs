//! The connect a caller waits on: the host's jump hosts in order, then the host. Each connection
//! of the route is a [`leg`] of its own, shared by every route that needs it, so two hosts
//! reached through one closed jump host ask for its password once.

use std::pin::pin;
use std::time::{Duration, Instant};

use carapace_core::error::CommandError;
use carapace_core::resolve::{self, Leg, Place, RouteFailure};
use carapace_core::ssh::{ConnectionInfo, Hop, connection_id};
use futures::channel::oneshot;
use futures::{Future, FutureExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AsyncApp, AsyncWindowContext, Entity, Task, Window};

use super::prompts::{self, HopContext};
use super::registry::{Progress, SharedFlow, SharedLeg};
use super::{ConnState, Connections, Flow, cancelled, notify_error};
use crate::backend::BackendExt;
use crate::i18n::{t, tf};
use crate::model::AppModel;

/// Why a connect failed, and whether the user already knows (a prompt they answered).
#[derive(Debug, Clone)]
pub(super) struct Failure {
    pub error: CommandError,
    pub quiet: bool,
    /// The user refused to go on: like a cancel, the jump hosts it opened are closed.
    pub declined: bool,
}

impl Failure {
    pub(super) fn quiet(error: CommandError) -> Self {
        Self {
            error,
            quiet: true,
            declined: false,
        }
    }

    pub(super) fn declined(error: CommandError) -> Self {
        Self {
            declined: true,
            ..Self::quiet(error)
        }
    }

    pub(super) fn loud(error: CommandError) -> Self {
        Self {
            error,
            quiet: false,
            declined: false,
        }
    }

    fn is_cancel(&self) -> bool {
        self.error.code == cancelled().code
    }

    /// Names the hop the connect stopped at, when there are several.
    fn at(mut self, place: &Place) -> Self {
        if place.total > 1 && !self.is_cancel() {
            let text = prompts::stopped_at(place, &self.error);
            self.error = CommandError::new(self.error.code, text);
        }
        self
    }
}

impl From<CommandError> for Failure {
    fn from(error: CommandError) -> Self {
        Self::loud(error)
    }
}

/// What a leg returns: the connection, and whether it was opened now.
pub(super) type LegResult = Result<(ConnectionInfo, bool), Failure>;

/// Resolves once the user cancelled; never when nobody can any more.
async fn stopped(stop: oneshot::Receiver<()>) {
    if stop.await.is_err() {
        futures::future::pending::<()>().await;
    }
}

/// `run`, unless the user cancels first: `run` is then dropped with everything it opened.
async fn until_stopped<T>(
    stop: oneshot::Receiver<()>,
    run: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    let mut stop = pin!(stopped(stop).fuse());
    let mut run = pin!(run.fuse());
    futures::select_biased! {
        _ = stop => Err(Failure::quiet(cancelled())),
        result = run => result,
    }
}

/// The state a connect leaves: idle when the user cancelled it.
pub(super) fn final_state<T>(result: &Result<T, Failure>) -> ConnState {
    match result {
        Ok(_) => ConnState::Connected,
        Err(e) if e.is_cancel() => ConnState::Idle,
        Err(_) => ConnState::Failed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Route,
    Leg,
}

/// A connect that has not ended yet. Dropped unended (every caller dropped its task while a
/// prompt was open), it puts the connection back to idle so no screen keeps showing it busy.
pub(super) struct Unfinished {
    pub connect: Option<(Entity<Connections>, String, u64)>,
    pub kind: Kind,
    pub cx: AsyncApp,
}

impl Unfinished {
    fn end(&mut self, state: ConnState, cx: &mut AsyncWindowContext) {
        if let Some((connections, id, token)) = self.connect.take() {
            connections.update(cx, |c, cx| c.finish(self.kind, &id, token, state, cx));
        }
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        // The drop may run inside an update of the app: the reset waits for the next turn.
        if let Some((connections, id, token)) = self.connect.take() {
            let kind = self.kind;
            self.cx
                .spawn(async move |cx| {
                    connections.update(cx, |c, cx| c.finish(kind, &id, token, ConnState::Idle, cx));
                })
                .detach();
        }
    }
}

/// How long a jump host opened by a cancelled connect may stay in use by what is being cancelled.
const CLOSE_TRIES: u32 = 40;
const CLOSE_WAIT: Duration = Duration::from_millis(50);

/// The same once that did not suffice: a host test can borrow the jump host for minutes.
const CLOSE_WAIT_LONG: Duration = Duration::from_secs(1);

/// The jump hosts a connect opened. Dropped unless kept (cancelled, or nobody waits any more), it
/// closes the ones nothing else needs, the farthest first.
struct Opened {
    /// (connection id, host id), in connect order.
    hops: Vec<(String, String)>,
    /// The leg waited for: it may end just as the connect is cancelled.
    pending: Option<SharedLeg>,
    kept: bool,
    /// The connect's own claim on its route, not counted as a need.
    token: Option<u64>,
    connections: Option<Entity<Connections>>,
    cx: AsyncApp,
}

impl Opened {
    fn keep(&mut self) {
        self.kept = true;
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        let mut hops = std::mem::take(&mut self.hops);
        if let Some(Some(Ok((info, true)))) = self.pending.take().map(|leg| leg.now_or_never()) {
            hops.push((info.connection_id, info.host_id));
        }
        let Some(connections) = self.connections.take() else {
            return;
        };
        let (token, kept) = (self.token, self.kept);
        // The drop may run inside an update of the app.
        self.cx
            .spawn(async move |cx| {
                let left = connections.update(cx, |c, _| c.take_handed_over(token));
                if kept {
                    return;
                }
                for (id, host_id) in left.into_iter().chain(hops).rev() {
                    close_unused(&connections, token, &id, &host_id, cx).await;
                }
            })
            .detach();
    }
}

async fn close_unused(
    connections: &Entity<Connections>,
    token: Option<u64>,
    id: &str,
    host_id: &str,
    cx: &mut AsyncApp,
) {
    for tries in 0u32.. {
        let closing = cx.update(|cx| {
            // Another connect goes through it: closing it is now up to that one.
            if connections.update(cx, |c, _| c.hand_over(id, host_id, token)) {
                return None;
            }
            // The jump host's own start-at-connect tunnels came with it, nobody asked for them.
            let own = crate::tunnels::at_connect_listening(id, host_id, cx);
            let ssh = cx.backend().ssh.clone();
            let id = id.to_owned();
            Some(cx.backend().spawn(async move {
                !ssh.is_connected(&id).await
                    || ssh.disconnect_if_unused(&id, own).await
                    // Hosts connected through it keep it, as after any connect.
                    || !ssh.behind(&id).await.is_empty()
            }))
        });
        let Some(closing) = closing else { return };
        if closing.await != Some(false) {
            return;
        }
        let wait = if tries < CLOSE_TRIES {
            CLOSE_WAIT
        } else {
            CLOSE_WAIT_LONG
        };
        cx.background_executor().timer(wait).await;
    }
}

/// Starts the connect of a host nobody is connecting yet.
pub(super) fn start(
    host_id: String,
    environment_id: Option<String>,
    connections: Option<Entity<Connections>>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<ConnectionInfo, CommandError>> {
    let id = connection_id(&host_id, environment_id.as_deref());
    let started = connections.clone().map(|c| {
        let token = c.update(cx, |c, cx| {
            c.begin(Kind::Route, &host_id, environment_id.as_deref(), cx)
        });
        (c, token)
    });
    let token = started.as_ref().map(|(_, token)| *token);
    let mut unfinished = Unfinished {
        connect: started.clone().map(|(c, token)| (c, id.clone(), token)),
        kind: Kind::Route,
        cx: cx.to_async(),
    };
    let mut opened = Opened {
        hops: Vec::new(),
        pending: None,
        kept: false,
        token,
        connections: connections.clone(),
        cx: cx.to_async(),
    };
    let (stop, stop_rx) = oneshot::channel();
    let route = Route {
        host_id,
        environment_id,
        connection_id: id.clone(),
        connections,
        token,
        // Rows the user stops after this point are not started at connect.
        began: Instant::now(),
    };
    let task = window.spawn(cx, async move |cx| {
        let result = until_stopped(stop_rx, route.run(&mut opened, cx)).await;
        unfinished.end(final_state(&result), cx);
        match result {
            Ok(info) => {
                opened.keep();
                Ok(info)
            }
            Err(failure) => {
                // Jump hosts that connected stay open after a failure, so a retry does not ask
                // for their passwords again.
                if !failure.is_cancel() && !failure.declined {
                    opened.keep();
                }
                if !failure.quiet && !failure.is_cancel() {
                    let _ = cx.update(|window, cx| route.notify(&failure.error, window, cx));
                }
                Err(failure.error)
            }
        }
    });
    let flow: SharedFlow = task.boxed_local().shared();
    if let Some((c, token)) = started {
        c.update(cx, |c, _| c.track(id, token, &flow, stop));
    }
    cx.spawn(async move |_| flow.await)
}

struct Route {
    host_id: String,
    environment_id: Option<String>,
    connection_id: String,
    connections: Option<Entity<Connections>>,
    token: Option<u64>,
    began: Instant,
}

/// The route of a host, and how many of its jump hosts are already up.
struct Planned {
    legs: Vec<Leg>,
    up: usize,
}

impl Route {
    async fn run(
        &self,
        opened: &mut Opened,
        cx: &mut AsyncWindowContext,
    ) -> Result<ConnectionInfo, Failure> {
        let Some(Planned { legs, up }) = self.plan(cx).await? else {
            let leg = self.leg(self.host_id.clone(), None, None, cx)?;
            opened.pending = Some(leg.clone());
            let result = leg.await;
            opened.pending = None;
            return Ok(result?.0);
        };
        let total = legs.len();
        self.update(cx, |c, _| {
            let hops = legs[..total - 1]
                .iter()
                .map(|l| l.target.connection_id.clone());
            c.set_hops(&self.connection_id, self.token, hops.collect());
        });
        let target = legs[total - 1].name.clone();
        for (i, leg) in legs.iter().enumerate().skip(up) {
            let place = Place {
                name: leg.name.clone(),
                n: i + 1,
                total,
            };
            let hop = (total > 1).then(|| HopContext {
                place: place.clone(),
                target: target.clone(),
                previous: i.checked_sub(1).map(|p| legs[p].name.clone()),
            });
            if hop.is_some() {
                let progress = Progress {
                    connection_id: leg.target.connection_id.clone(),
                    place: place.clone(),
                };
                self.update(cx, |c, cx| {
                    c.update_registry(cx, |r| r.set_progress(&self.connection_id, progress))
                });
            }
            let leg = self.leg(
                leg.target.host_id.clone(),
                hop,
                Some(leg.target.route.clone()),
                cx,
            )?;
            opened.pending = Some(leg.clone());
            let result = leg.await;
            opened.pending = None;
            let (info, fresh) = result.map_err(|e| e.at(&place))?;
            if i + 1 == total {
                return Ok(info);
            }
            if fresh {
                opened
                    .hops
                    .push((info.connection_id.clone(), info.host_id.clone()));
            }
        }
        Err(Failure::quiet(cancelled()))
    }

    fn update(
        &self,
        cx: &mut AsyncWindowContext,
        change: impl FnOnce(&mut Connections, &mut gpui_kit::Context<Connections>),
    ) {
        if let Some(c) = &self.connections {
            c.update(cx, change);
        }
    }

    /// Every hop resolved before anything connects. `None`: the host itself is already connected.
    async fn plan(&self, cx: &mut AsyncWindowContext) -> Result<Option<Planned>, Failure> {
        let host_id = self.host_id.clone();
        let environment_id = self.environment_id.clone();
        let id = self.connection_id.clone();
        let read = cx
            .update(|_, cx| {
                let store = cx.backend().store.clone();
                let ssh = cx.backend().ssh.clone();
                let read = cx.backend().spawn(async move {
                    if ssh.is_connected(&id).await {
                        return Ok(None);
                    }
                    let legs = tokio::task::spawn_blocking(move || {
                        resolve::route(&store, &host_id, environment_id.as_deref())
                    })
                    .await
                    .map_err(|_| RouteFailure::from(cancelled()))??;
                    let mut up = 0;
                    for (i, leg) in legs[..legs.len() - 1].iter().enumerate().rev() {
                        if ssh.is_connected(&leg.target.connection_id).await {
                            up = i + 1;
                            break;
                        }
                    }
                    Ok(Some(Planned { legs, up }))
                });
                cx.spawn(async move |_| read.await)
            })
            .map_err(|_| cancelled())?;
        match read.await {
            Some(Ok(planned)) => Ok(planned),
            Some(Err(e)) => Err(route_failure(e)),
            None => Err(Failure::quiet(cancelled())),
        }
    }

    fn leg(
        &self,
        host_id: String,
        hop: Option<HopContext>,
        route: Option<Vec<Hop>>,
        cx: &mut AsyncWindowContext,
    ) -> Result<SharedLeg, Failure> {
        let flow = Flow {
            connection_id: connection_id(&host_id, self.environment_id.as_deref()),
            host_id,
            environment_id: self.environment_id.clone(),
            connections: self.connections.clone(),
            hop,
            route,
        };
        let began = self.began;
        cx.update(|window, cx| leg(flow, began, window, cx))
            .map_err(|_| Failure::quiet(cancelled()))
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

fn route_failure(e: RouteFailure) -> Failure {
    let RouteFailure { hop, error } = e;
    Failure::loud(match hop {
        Some(place) => CommandError::new(error.code, prompts::unresolved(&place, &error)),
        None => error,
    })
}

/// The connect of one connection of a route, joined when it is already under way.
fn leg(flow: Flow, began: Instant, window: &mut Window, cx: &mut App) -> SharedLeg {
    let id = flow.connection_id.clone();
    let connections = flow.connections.clone();
    if let Some(running) = connections
        .as_ref()
        .and_then(|c| c.read(cx).running_leg(&id))
    {
        return running;
    }
    let started = connections.map(|c| {
        let token = c.update(cx, |c, cx| {
            c.begin(Kind::Leg, &flow.host_id, flow.environment_id.as_deref(), cx)
        });
        (c, token)
    });
    let mut unfinished = Unfinished {
        connect: started.clone().map(|(c, token)| (c, id.clone(), token)),
        kind: Kind::Leg,
        cx: cx.to_async(),
    };
    let (stop, stop_rx) = oneshot::channel();
    let task = window.spawn(cx, async move |cx| {
        let result = until_stopped(stop_rx, flow.run(cx)).await;
        unfinished.end(final_state(&result), cx);
        if let Ok((info, fresh)) = &result {
            let _ = cx.update(|_, cx| connected(info, *fresh, began, cx));
        }
        result
    });
    let flow: SharedLeg = task.boxed_local().shared();
    if let Some((c, token)) = started {
        c.update(cx, |c, _| c.track_leg(id, token, &flow, stop));
    }
    flow
}

/// Only a connection opened now starts its tunnels: one already open has them.
fn connected(info: &ConnectionInfo, fresh: bool, began: Instant, cx: &mut App) {
    // Changes saved while the host was unreachable go up now.
    let conn = info.connection_id.clone();
    let edits = cx.backend().edits.clone();
    drop(
        cx.backend()
            .spawn(async move { edits.connection_up(&conn).await }),
    );
    if fresh {
        crate::tunnels::start_at_connect(info, began, cx);
    }
}

/// Names of saved hosts for a message: the first five, then how many more.
pub fn name_list(names: &[String]) -> String {
    const SHOWN: usize = 5;
    if names.len() <= SHOWN {
        return names.join(", ");
    }
    tf(
        "jumpHost.names",
        "{names} and {count} more",
        &[
            ("names", &names[..SHOWN].join(", ")),
            ("count", &(names.len() - SHOWN).to_string()),
        ],
    )
    .to_string()
}
