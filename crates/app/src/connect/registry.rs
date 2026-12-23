//! The state of every connection the app has seen, keyed by connection id (host, environment).
//! [`Registry`] is the plain bookkeeping; [`Connections`] is the global entity views observe.

use std::collections::HashMap;
use std::sync::Arc;

use carapace_core::error::CommandError;
use carapace_core::ssh::{
    ConnectState, ConnectionEvent, ConnectionInfo, EndReason, connection_id, split_connection_id,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::future::{LocalBoxFuture, Shared, WeakShared};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, Task};

use crate::backend::BackendExt;
use crate::i18n::t;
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
            }
        })
    }

    pub fn start(&mut self, host_id: &str, environment_id: Option<&str>) {
        let entry = self.entry(&connection_id(host_id, environment_id));
        entry.state = ConnState::Connecting;
        entry.end = None;
    }

    pub fn set_state(&mut self, connection_id: &str, state: ConnState) {
        self.entry(connection_id).state = state;
    }

    pub fn ended(&mut self, connection_id: &str, reason: EndReason) {
        let entry = self.entry(connection_id);
        entry.state = ConnState::Idle;
        entry.end = Some(reason);
    }

    /// An end known from before the subscription; ignored once the connection is open again.
    pub fn ended_earlier(&mut self, connection_id: &str, reason: EndReason) {
        if self.get(connection_id).map(|e| e.state) != Some(ConnState::Connected) {
            self.ended(connection_id, reason);
        }
    }

    pub fn get(&self, connection_id: &str) -> Option<&Entry> {
        self.entries.get(connection_id)
    }

    pub fn status(&self, host_id: &str, environment_id: Option<&str>) -> ConnectionStatus {
        match self.get(&connection_id(host_id, environment_id)) {
            Some(entry) => status_of(entry.state, entry.end),
            None => status_of(ConnState::Idle, None),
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
        ConnState::Idle if end == Some(EndReason::Lost) => (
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

struct Running {
    token: u64,
    flow: WeakShared<LocalBoxFuture<'static, Result<ConnectionInfo, CommandError>>>,
}

/// The app-wide connection registry. Updated by connect, disconnect and the core's
/// connection-ended events; views observe it.
pub struct Connections {
    pub registry: Registry,
    /// The connect flows under way, by connection id. Weak: a flow lives as long as a caller
    /// waits on it.
    running: HashMap<String, Running>,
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

    /// Marks a new connect as started; its token ends it with [`Self::finish`].
    pub(super) fn begin(
        &mut self,
        host_id: &str,
        environment_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.last_token += 1;
        self.update_registry(cx, |r| r.start(host_id, environment_id));
        self.last_token
    }

    pub(super) fn track(&mut self, connection_id: String, token: u64, flow: &SharedFlow) {
        if let Some(flow) = flow.downgrade() {
            self.running.insert(connection_id, Running { token, flow });
        }
    }

    /// Ends the connect `token` in `state`, unless a newer connect of the same connection
    /// took over.
    pub(super) fn finish(
        &mut self,
        connection_id: &str,
        token: u64,
        state: ConnState,
        cx: &mut Context<Self>,
    ) {
        if self
            .running
            .get(connection_id)
            .is_some_and(|r| r.token != token)
        {
            return;
        }
        self.running.remove(connection_id);
        self.update_registry(cx, |r| r.set_state(connection_id, state));
    }

    /// Takes the core's connection-ended stream; the core keeps a single subscriber.
    fn follow_ends(&mut self, cx: &mut Context<Self>) {
        let (tx, mut rx) = mpsc::unbounded::<ConnectionEvent>();
        let earlier = cx
            .backend()
            .ssh
            .subscribe_ends(Arc::new(move |event| tx.unbounded_send(event).is_ok()));
        for end in earlier {
            self.registry.ended_earlier(&end.connection_id, end.reason);
        }
        self._ends = cx.spawn(async move |this, cx| {
            while let Some(ConnectionEvent::ConnectionEnded {
                connection_id,
                reason,
            }) = rx.next().await
            {
                let updated = this.update(cx, |this, cx| {
                    this.update_registry(cx, |r| r.ended(&connection_id, reason));
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        cx.notify();
    }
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
        r.ended("h1", EndReason::Lost);
        let status = r.status("h1", None);
        assert_eq!(status.dot, DotStatus::Lost);
        assert_eq!(status.word, "Connection lost");
        r.start("h1", None);
        assert_eq!(r.get("h1").and_then(|e| e.end), None);
        r.ended("h1", EndReason::User);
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
        r.ended_earlier("h1", EndReason::Lost);
        assert_eq!(r.state("h1", None), ConnState::Connected);
        r.ended_earlier("h2:e1", EndReason::Lost);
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
