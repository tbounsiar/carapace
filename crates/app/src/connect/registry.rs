//! The state of every connection the app has seen, keyed by connection id (host, environment).
//! [`Registry`] is the plain bookkeeping; [`Connections`] is the global entity views observe.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use carapace_core::error::CommandError;
use carapace_core::resolve::Place;
use carapace_core::ssh::{
    ConnectState, ConnectionEvent, ConnectionInfo, EndReason, connection_id, split_connection_id,
};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::future::{LocalBoxFuture, Shared, WeakShared};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, Task};

use super::route::{Kind, LegResult};
use crate::backend::BackendExt;
use crate::i18n::{t, tf};
use crate::model::AppModel;
use crate::ui::DotStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnState {
    #[default]
    Idle,
    Connecting,
    AwaitingHostKey,
    Authenticating,
    Connected,
    /// The last attempt failed or its prompt was cancelled.
    Failed,
}

impl From<ConnectState> for ConnState {
    fn from(state: ConnectState) -> Self {
        match state {
            ConnectState::Connecting => Self::Connecting,
            ConnectState::Authenticating => Self::Authenticating,
            ConnectState::Connected => Self::Connected,
        }
    }
}

/// What a screen shows for a connection: the dot and the word that goes with it (tooltip,
/// accessible name), and whether an attempt is under way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionStatus {
    pub dot: DotStatus,
    pub word: SharedString,
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub host_id: String,
    pub environment_id: Option<String>,
    pub state: ConnState,
    /// Why the connection last closed; cleared when an attempt starts.
    pub end: Option<EndReason>,
    /// How many attempts started, and how many ends were told.
    pub starts: u64,
    pub ends: u64,
    /// The connection id of the jump host that took it with it at its last end. Kept when an
    /// attempt starts: a tab closed by that end may read it later.
    pub jump: Option<String>,
    /// The hop being connected for it, while its route is.
    pub progress: Option<Progress>,
}

/// The hop a connect is at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub connection_id: String,
    pub place: Place,
}

#[derive(Debug, Default)]
pub struct Registry {
    entries: HashMap<String, Entry>,
}

impl Registry {
    fn entry(&mut self, id: &str) -> &mut Entry {
        self.entries.entry(id.to_owned()).or_insert_with(|| {
            let (host, env) = split_connection_id(id);
            Entry {
                host_id: host.to_owned(),
                environment_id: env.map(str::to_owned),
                state: ConnState::Idle,
                end: None,
                starts: 0,
                ends: 0,
                jump: None,
                progress: None,
            }
        })
    }

    pub fn start(&mut self, host_id: &str, environment_id: Option<&str>) {
        let entry = self.entry(&connection_id(host_id, environment_id));
        entry.state = ConnState::Connecting;
        entry.end = None;
        entry.starts += 1;
    }

    pub fn set_progress(&mut self, connection_id: &str, progress: Progress) {
        self.entry(connection_id).progress = Some(progress);
    }

    pub fn set_state(&mut self, connection_id: &str, state: ConnState) {
        self.entry(connection_id).state = state;
    }

    pub fn ended(&mut self, connection_id: &str, reason: EndReason, jump: Option<String>) {
        let entry = self.entry(connection_id);
        entry.state = ConnState::Idle;
        entry.end = Some(reason);
        entry.ends += 1;
        entry.jump = jump;
    }

    /// An end known from before the subscription; ignored once the connection is open again.
    pub fn ended_earlier(&mut self, connection_id: &str, reason: EndReason, jump: Option<String>) {
        if self.get(connection_id).map(|e| e.state) != Some(ConnState::Connected) {
            self.ended(connection_id, reason, jump);
        }
    }

    pub fn get(&self, connection_id: &str) -> Option<&Entry> {
        self.entries.get(connection_id)
    }

    pub fn status(&self, host_id: &str, environment_id: Option<&str>) -> ConnectionStatus {
        match self.get(&connection_id(host_id, environment_id)) {
            Some(entry) => match (&entry.progress, status_of(entry.state, entry.end)) {
                (Some(at), status) if status.busy => ConnectionStatus {
                    word: self.progress_word(at),
                    ..status
                },
                (_, status) => status,
            },
            None => status_of(ConnState::Idle, None),
        }
    }

    pub fn progress(&self, host_id: &str, environment_id: Option<&str>) -> Option<SharedString> {
        let entry = self.get(&connection_id(host_id, environment_id))?;
        let busy = status_of(entry.state, entry.end).busy;
        let at = entry.progress.as_ref().filter(|_| busy)?;
        Some(self.progress_word(at))
    }

    /// "Connecting to bastion (1 of 3)": the word follows the state of the hop itself.
    fn progress_word(&self, at: &Progress) -> SharedString {
        let (n, total) = (at.place.n.to_string(), at.place.total.to_string());
        let args = [
            ("host", at.place.name.as_str()),
            ("n", n.as_str()),
            ("total", total.as_str()),
        ];
        match self.get(&at.connection_id).map(|e| e.state) {
            Some(ConnState::Authenticating) => tf(
                "jumpHost.authenticating",
                "Authenticating on {host} ({n} of {total})",
                &args,
            ),
            Some(ConnState::AwaitingHostKey) => tf(
                "jumpHost.verifying",
                "Verify the host key of {host} ({n} of {total})",
                &args,
            ),
            _ => tf(
                "jumpHost.connecting",
                "Connecting to {host} ({n} of {total})",
                &args,
            ),
        }
    }

    /// The open connections of `host_id`, every environment, sorted by connection id.
    pub fn connected_of(&self, host_id: &str) -> Vec<&Entry> {
        let mut out: Vec<(&String, &Entry)> = self
            .entries
            .iter()
            .filter(|(_, e)| e.host_id == host_id && e.state == ConnState::Connected)
            .collect();
        out.sort_by(|a, b| a.0.cmp(b.0));
        out.into_iter().map(|(_, e)| e).collect()
    }
}

pub fn status_of(state: ConnState, end: Option<EndReason>) -> ConnectionStatus {
    let (dot, word, busy) = match state {
        ConnState::Connected => (
            DotStatus::Connected,
            t("common.connection.connected", "Connected"),
            false,
        ),
        ConnState::Connecting => (
            DotStatus::Connecting,
            t("common.connection.connecting", "Connecting"),
            true,
        ),
        ConnState::Authenticating => (
            DotStatus::Connecting,
            t("common.connection.authenticating", "Authenticating"),
            true,
        ),
        ConnState::AwaitingHostKey => (
            DotStatus::Connecting,
            t("common.connection.awaitingHostKey", "Verify host key"),
            true,
        ),
        ConnState::Failed => (
            DotStatus::Lost,
            t("common.connection.error", "Connection failed"),
            false,
        ),
        ConnState::Idle if matches!(end, Some(EndReason::Lost | EndReason::Jump)) => (
            DotStatus::Lost,
            t("workspace.status.lost", "Connection lost"),
            false,
        ),
        ConnState::Idle => (
            DotStatus::Idle,
            t("common.connection.idle", "Not connected"),
            false,
        ),
    };
    ConnectionStatus { dot, word, busy }
}

/// A connect flow, shared by every caller waiting on the same connection.
pub(super) type SharedFlow = Shared<LocalBoxFuture<'static, Result<ConnectionInfo, CommandError>>>;

/// The connect of one connection of a route, shared by every route waiting on it.
pub(super) type SharedLeg = Shared<LocalBoxFuture<'static, LegResult>>;

struct Running<T: std::future::Future> {
    token: u64,
    flow: WeakShared<T>,
    /// Sent to cancel it.
    stop: Option<oneshot::Sender<()>>,
    /// The jump hosts it goes through, by connection id.
    hops: Vec<String>,
}

type Flows<T> = HashMap<String, Running<LocalBoxFuture<'static, T>>>;

/// The app-wide connection registry. Updated by connect, disconnect and the core's
/// connection-ended events; views observe it.
pub struct Connections {
    pub registry: Registry,
    /// The connect flows under way, by connection id. Weak: a flow lives as long as a caller
    /// waits on it.
    running: Flows<Result<ConnectionInfo, CommandError>>,
    /// The same for each connection of their routes.
    legs: Flows<LegResult>,
    /// Connections the user opened themselves, not only as a jump host.
    asked: HashSet<String>,
    /// Jump hosts whose loss was already shown to the user, until they connect again.
    told: HashSet<String>,
    /// Jump hosts of cancelled connects that another connect still goes through, by its token:
    /// it closes them if it is cancelled too. (connection id, host id).
    handed_over: HashMap<u64, Vec<(String, String)>>,
    last_token: u64,
    _ends: Task<()>,
}

struct GlobalConnections(Entity<Connections>);

impl Global for GlobalConnections {}

impl Connections {
    pub fn new() -> Self {
        Self {
            registry: Registry::default(),
            running: HashMap::new(),
            legs: HashMap::new(),
            asked: HashSet::new(),
            told: HashSet::new(),
            handed_over: HashMap::new(),
            last_token: 0,
            _ends: Task::ready(()),
        }
    }

    pub fn global(cx: &App) -> Option<Entity<Connections>> {
        cx.try_global::<GlobalConnections>().map(|g| g.0.clone())
    }

    pub fn update_registry(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Registry)) {
        change(&mut self.registry);
        cx.notify();
    }

    /// The connect already under way for `connection_id`, to wait on instead of starting a
    /// second one that would prompt the user again.
    pub(super) fn running(&self, connection_id: &str) -> Option<SharedFlow> {
        self.running.get(connection_id)?.flow.upgrade()
    }

    pub(super) fn running_leg(&self, connection_id: &str) -> Option<SharedLeg> {
        self.legs.get(connection_id)?.flow.upgrade()
    }

    /// The user wants this connection for itself.
    pub(super) fn asked_for(&mut self, connection_id: &str) {
        self.asked.insert(connection_id.to_owned());
    }

    /// Whether a jump host opened by the cancelled connect `token` is not to be closed by it: the
    /// user opened it too, or another connect goes through it and takes it over.
    pub(super) fn hand_over(
        &mut self,
        connection_id: &str,
        host_id: &str,
        token: Option<u64>,
    ) -> bool {
        if self.asked.contains(connection_id) {
            return true;
        }
        let next = self
            .running
            .values()
            .filter(|r| Some(r.token) != token && r.flow.upgrade().is_some())
            .find(|r| r.hops.iter().any(|h| h == connection_id))
            .map(|r| r.token);
        if let Some(next) = next {
            let hop = (connection_id.to_owned(), host_id.to_owned());
            self.handed_over.entry(next).or_default().push(hop);
            return true;
        }
        self.running_leg(connection_id).is_some()
    }

    pub(super) fn take_handed_over(&mut self, token: Option<u64>) -> Vec<(String, String)> {
        token
            .and_then(|t| self.handed_over.remove(&t))
            .unwrap_or_default()
    }

    /// Marks a new connect as started; its token ends it with [`Self::finish`].
    pub(super) fn begin(
        &mut self,
        kind: Kind,
        host_id: &str,
        environment_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.last_token += 1;
        self.told.remove(&connection_id(host_id, environment_id));
        self.update_registry(cx, |r| {
            r.start(host_id, environment_id);
            if kind == Kind::Route {
                r.entry(&connection_id(host_id, environment_id)).progress = None;
            }
        });
        self.last_token
    }

    pub(super) fn track(
        &mut self,
        connection_id: String,
        token: u64,
        flow: &SharedFlow,
        stop: oneshot::Sender<()>,
    ) {
        track(&mut self.running, connection_id, token, flow, stop);
    }

    pub(super) fn track_leg(
        &mut self,
        connection_id: String,
        token: u64,
        flow: &SharedLeg,
        stop: oneshot::Sender<()>,
    ) {
        track(&mut self.legs, connection_id, token, flow, stop);
    }

    pub(super) fn set_hops(&mut self, connection_id: &str, token: Option<u64>, hops: Vec<String>) {
        if let Some(r) = self
            .running
            .get_mut(connection_id)
            .filter(|r| Some(r.token) == token)
        {
            r.hops = hops;
        }
    }

    /// Cancels the connect of `connection_id`; when it only connects as a jump host, the
    /// connects waiting for it are cancelled with it.
    pub(super) fn cancel(&mut self, connection_id: &str) {
        let stop = match self.running.get_mut(connection_id) {
            Some(r) => r.stop.take(),
            None => self.legs.get_mut(connection_id).and_then(|r| r.stop.take()),
        };
        if let Some(stop) = stop {
            let _ = stop.send(());
        }
    }

    /// Ends the connect `token` in `state`, unless a newer connect of the same connection
    /// took over.
    pub(super) fn finish(
        &mut self,
        kind: Kind,
        connection_id: &str,
        token: u64,
        state: ConnState,
        cx: &mut Context<Self>,
    ) {
        let done = match kind {
            Kind::Route => remove(&mut self.running, connection_id, token),
            Kind::Leg => remove(&mut self.legs, connection_id, token),
        };
        if !done {
            return;
        }
        if kind == Kind::Route && state != ConnState::Connected {
            self.asked.remove(connection_id);
        }
        // Cancelled for this caller only: another route still connects it as its jump host.
        let still = kind == Kind::Route
            && state == ConnState::Idle
            && self.running_leg(connection_id).is_some();
        self.update_registry(cx, |r| {
            if kind == Kind::Route {
                r.entry(connection_id).progress = None;
            }
            if !still {
                r.set_state(connection_id, state);
            }
        });
    }

    /// A connection ended. Losing a jump host is told once, whatever the number of hosts behind.
    pub(super) fn ended(
        &mut self,
        connection_id: &str,
        reason: EndReason,
        jump: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.asked.remove(connection_id);
        if let Some(jump) = &jump {
            tell_jump_lost(jump, cx);
        }
        self.update_registry(cx, |r| r.ended(connection_id, reason, jump));
    }

    /// Takes the core's connection-ended stream; the core keeps a single subscriber.
    pub(super) fn follow_ends(&mut self, cx: &mut Context<Self>) {
        let (tx, mut rx) = mpsc::unbounded::<ConnectionEvent>();
        let earlier = cx
            .backend()
            .ssh
            .subscribe_ends(Arc::new(move |event| tx.unbounded_send(event).is_ok()));
        for end in earlier {
            self.registry
                .ended_earlier(&end.connection_id, end.reason, end.jump);
        }
        self._ends = cx.spawn(async move |this, cx| {
            while let Some(ConnectionEvent::ConnectionEnded {
                connection_id,
                reason,
                jump,
            }) = rx.next().await
            {
                let updated = this.update(cx, |this, cx| {
                    this.ended(&connection_id, reason, jump, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        cx.notify();
    }
}

fn track<T>(
    flows: &mut Flows<T>,
    connection_id: String,
    token: u64,
    flow: &Shared<LocalBoxFuture<'static, T>>,
    stop: oneshot::Sender<()>,
) where
    T: Clone,
{
    if let Some(flow) = flow.downgrade() {
        flows.insert(
            connection_id,
            Running {
                token,
                flow,
                stop: Some(stop),
                hops: Vec::new(),
            },
        );
    }
}

/// `false` when a newer flow took over.
fn remove<T: Clone>(flows: &mut Flows<T>, connection_id: &str, token: u64) -> bool {
    if flows.get(connection_id).is_some_and(|r| r.token != token) {
        return false;
    }
    flows.remove(connection_id);
    true
}

/// The name of the saved host behind a connection id.
pub(super) fn host_name(connection_id: &str, cx: &App) -> Option<String> {
    let (host_id, _) = split_connection_id(connection_id);
    let model = AppModel::try_global(cx)?;
    Some(model.read(cx).host(host_id)?.name.clone())
}

pub fn jump_ended_text(jump: &str) -> SharedString {
    tf(
        "jumpHost.ended",
        "The connection to {jump} ended.",
        &[("jump", jump)],
    )
}

fn tell_jump_lost(jump: &str, cx: &mut Context<Connections>) {
    let Some(name) = host_name(jump, cx) else {
        return;
    };
    let (jump, connections) = (jump.to_owned(), cx.entity());
    // Deferred: the end may come inside the window's own update.
    App::defer(cx, move |cx| {
        if connections.read(cx).told.contains(&jump) {
            return;
        }
        let Some(window) = cx
            .active_window()
            .or_else(|| cx.windows().into_iter().next())
        else {
            return;
        };
        let note = Notification::error(jump_ended_text(&name))
            .title(t("workspace.status.lost", "Connection lost"));
        let shown = window.update(cx, |_, window, cx| window.push_notification(note, cx));
        if shown.is_ok() {
            connections.update(cx, |c, _| c.told.insert(jump));
        }
    });
}

pub fn init(cx: &mut App) {
    let connections = cx.new(|cx| {
        let mut connections = Connections::new();
        connections.follow_ends(cx);
        connections
    });
    cx.set_global(GlobalConnections(connections));
}

#[cfg(test)]
pub(super) fn init_for_tests(cx: &mut App) -> Entity<Connections> {
    let connections = cx.new(|_| Connections::new());
    cx.set_global(GlobalConnections(connections.clone()));
    connections
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Registry {
        fn state(&self, host_id: &str, environment_id: Option<&str>) -> ConnState {
            self.get(&connection_id(host_id, environment_id))
                .map_or(ConnState::Idle, |e| e.state)
        }
    }

    #[test]
    fn unknown_connections_are_idle() {
        let r = Registry::default();
        assert_eq!(r.state("h1", None), ConnState::Idle);
        assert_eq!(r.status("h1", Some("e1")).dot, DotStatus::Idle);
        assert_eq!(r.status("h1", None).word, "Not connected");
    }

    #[test]
    fn a_connection_goes_through_its_states() {
        let mut r = Registry::default();
        r.start("h1", Some("e1"));
        assert_eq!(r.state("h1", Some("e1")), ConnState::Connecting);
        assert!(r.status("h1", Some("e1")).busy);
        r.set_state("h1:e1", ConnState::AwaitingHostKey);
        assert_eq!(r.status("h1", Some("e1")).word, "Verify host key");
        r.set_state("h1:e1", ConnState::Connected);
        assert_eq!(r.status("h1", Some("e1")).dot, DotStatus::Connected);
        // Another environment of the same host is another connection.
        assert_eq!(r.state("h1", None), ConnState::Idle);
    }

    #[test]
    fn an_end_keeps_its_reason_until_the_next_attempt() {
        let mut r = Registry::default();
        r.start("h1", None);
        r.set_state("h1", ConnState::Connected);
        r.ended("h1", EndReason::Lost, None);
        let status = r.status("h1", None);
        assert_eq!(status.dot, DotStatus::Lost);
        assert_eq!(status.word, "Connection lost");
        r.start("h1", None);
        assert_eq!(r.get("h1").and_then(|e| e.end), None);
        r.ended("h1", EndReason::User, None);
        assert_eq!(r.status("h1", None).dot, DotStatus::Idle);
    }

    #[test]
    fn a_failed_attempt_shows_as_failed() {
        let mut r = Registry::default();
        r.start("h1", None);
        r.set_state("h1", ConnState::Failed);
        let status = r.status("h1", None);
        assert_eq!(status.dot, DotStatus::Lost);
        assert_eq!(status.word, "Connection failed");
        assert!(!status.busy);
    }

    #[test]
    fn ends_reported_before_the_subscription_skip_open_connections() {
        let mut r = Registry::default();
        r.start("h1", None);
        r.set_state("h1", ConnState::Connected);
        r.ended_earlier("h1", EndReason::Lost, None);
        assert_eq!(r.state("h1", None), ConnState::Connected);
        r.ended_earlier("h2:e1", EndReason::Lost, None);
        let entry = r.get("h2:e1").unwrap();
        assert_eq!(entry.host_id, "h2");
        assert_eq!(entry.environment_id.as_deref(), Some("e1"));
        assert_eq!(entry.end, Some(EndReason::Lost));
    }

    #[test]
    fn connected_of_lists_open_connections_of_one_host() {
        let mut r = Registry::default();
        for env in [Some("b"), Some("a"), None] {
            r.start("h1", env);
            r.set_state(&connection_id("h1", env), ConnState::Connected);
        }
        r.start("h2", None);
        r.set_state("h2", ConnState::Connected);
        r.set_state("h1:b", ConnState::Failed);
        let envs: Vec<_> = r
            .connected_of("h1")
            .iter()
            .map(|e| e.environment_id.clone())
            .collect();
        assert_eq!(envs, vec![None, Some("a".to_owned())]);
    }
}
