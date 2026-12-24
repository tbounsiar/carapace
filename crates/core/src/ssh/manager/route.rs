//! Connections carried by another connection. A host with a jump host is reached over a
//! `direct-tcpip` channel of the previous hop: the SSH session runs end to end from this computer,
//! so the jump host sees an address and encrypted bytes, never a credential.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use russh::ChannelOpenFailure;
use tokio::sync::{oneshot, watch};
use tokio::time::timeout;

use super::super::cut::{Cutter, Wire};
use super::{
    ConnectGuard, ConnectionInfo, EndSignal, Session, SessionEnd, SshError, SshManager, Target,
    hang_up, set_ended,
};

/// The real local address is not the jump host's business; RFC 4254 leaves it to the client.
const ORIGINATOR: (&str, u32) = ("127.0.0.1", 0);

/// How long a lost connection waits for its carrier to be found gone too, to name the hop that
/// caused it. Both are noticed within the same few milliseconds, in either order.
const CARRIER_GRACE: Duration = Duration::from_millis(500);

/// A jump host on the way to a target, resolved.
#[derive(Debug, Clone)]
pub struct Hop {
    pub host_id: String,
    pub connection_id: String,
    /// The saved host's name, for errors.
    pub name: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
}

/// The name is left out: renaming a jump host does not make a target stale.
impl PartialEq for Hop {
    fn eq(&self, other: &Self) -> bool {
        (
            &self.host_id,
            &self.connection_id,
            &self.hostname,
            self.port,
            &self.username,
        ) == (
            &other.host_id,
            &other.connection_id,
            &other.hostname,
            other.port,
            &other.username,
        )
    }
}

impl Eq for Hop {}

impl Hop {
    fn endpoint(&self) -> String {
        super::endpoint(&self.hostname, self.port, &self.username)
    }
}

impl super::Connection {
    /// Whether it was made to `endpoint` through the jump hosts of `route`.
    fn is_at(&self, endpoint: &str, route: &[Hop]) -> bool {
        self.identity.endpoint == endpoint
            && self.path.iter().eq(route.iter().map(|h| &h.connection_id))
    }
}

/// The last connection of `route`, when every one of it is open, to the address its host has now
/// and through the hops before it.
fn last_of(
    sessions: &HashMap<String, super::Connection>,
    route: &[Hop],
) -> Result<Option<Carrier>, SshError> {
    let mut last = None;
    for (i, hop) in route.iter().enumerate() {
        let conn = sessions
            .get(&hop.connection_id)
            .filter(|c| c.is_live())
            .ok_or_else(|| ended(hop))?;
        if !conn.is_at(&hop.endpoint(), &route[..i]) {
            return Err(SshError::JumpChanged {
                jump: hop.name.clone(),
            });
        }
        last = Some(Carrier::of(&hop.connection_id, conn));
    }
    Ok(last)
}

/// The live connection that carries another one.
#[derive(Clone)]
pub(super) struct Carrier {
    pub handle: Session,
    pub ended: watch::Receiver<Option<SessionEnd>>,
    /// The connections on the way, this one last.
    pub path: Vec<String>,
    /// Counts as a use of the connection while held.
    _user: Arc<()>,
}

impl Carrier {
    fn of(connection_id: &str, conn: &super::Connection) -> Self {
        let mut path = conn.path.clone();
        path.push(connection_id.to_owned());
        Self {
            handle: conn.handle.clone(),
            ended: conn.ended.subscribe(),
            path,
            _user: conn.users.clone(),
        }
    }

    fn is_live(&self) -> bool {
        !self.handle.is_closed() && self.ended.borrow().is_none()
    }

    /// Resolves once it ended, to the error of a connect to `target` through it.
    pub(super) async fn gone(&self, target: &Target) -> SshError {
        self.link().ended().await;
        target.route.last().map_or(SshError::Network, ended)
    }

    /// Why a connect to `target` through it failed on the network.
    pub(super) async fn blame(&self, target: &Target) -> SshError {
        timeout(CARRIER_GRACE, self.gone(target))
            .await
            .unwrap_or(SshError::Network)
    }

    /// What the end of a connection it carries is caused by.
    pub(super) fn link(&self) -> Link {
        Link {
            ended: self.ended.clone(),
            position: self.path.len() - 1,
        }
    }
}

/// How a carried connection follows its carrier, without keeping it in use.
#[derive(Clone)]
pub(super) struct Link {
    ended: watch::Receiver<Option<SessionEnd>>,
    /// The carrier's place on the path of the connection it carries.
    position: usize,
}

impl Link {
    /// `None` while the carrier is up.
    pub(super) fn end(&self) -> Option<SessionEnd> {
        let end = *self.ended.borrow();
        end.map(|end| self.derive(end))
    }

    fn derive(&self, end: SessionEnd) -> SessionEnd {
        match end {
            // A path is its carrier's path and the carrier: the position means the same host.
            SessionEnd::Jump(position) => SessionEnd::Jump(position),
            _ => SessionEnd::Jump(self.position),
        }
    }

    /// Resolves once the carrier ended.
    pub(super) async fn ended(mut self) -> SessionEnd {
        let end = self.ended.wait_for(|e| e.is_some()).await.map(|e| *e);
        self.derive(end.ok().flatten().unwrap_or(SessionEnd::Lost))
    }
}

/// Marks a carried connection found lost: caused by its carrier when that one ends too.
pub(super) fn mark_lost(signal: &EndSignal, link: &Link) {
    if let Some(end) = link.end() {
        set_ended(signal, end);
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        set_ended(signal, SessionEnd::Lost);
        return;
    };
    let (signal, link) = (signal.clone(), link.clone());
    runtime.spawn(async move {
        let end = timeout(CARRIER_GRACE, link.ended()).await;
        set_ended(&signal, end.unwrap_or(SessionEnd::Lost));
    });
}

/// Ends the carried connection with its carrier.
pub(super) fn follow_carrier(link: Link, signal: EndSignal, handle: Weak<super::RawSession>) {
    let mut own = signal.subscribe();
    tokio::spawn(async move {
        let end = tokio::select! {
            end = link.ended() => end,
            _ = own.wait_for(|e| e.is_some()) => return,
        };
        set_ended(&signal, end);
        if let Some(handle) = handle.upgrade() {
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await;
        }
    });
}

/// A connection opened for a test and closed with it.
struct TestHop {
    carrier: Carrier,
    /// `None` for an open connection of the app, which the test only borrows.
    own: Option<(Cutter, ConnectGuard)>,
}

/// The hops a test has reached so far. Dropping it closes the ones the test opened, the farthest
/// first.
#[derive(Default)]
pub(super) struct TestRoute(Vec<TestHop>);

impl Drop for TestRoute {
    fn drop(&mut self) {
        while self.0.pop().is_some() {}
    }
}

impl TestRoute {
    pub(super) fn carrier_of(&self, target: &Target) -> Result<Option<Carrier>, SshError> {
        let Some(hop) = target.route.last() else {
            return Ok(None);
        };
        self.0
            .last()
            .map(|h| &h.carrier)
            .filter(|c| c.path.last() == Some(&hop.connection_id) && c.is_live())
            .cloned()
            .map(Some)
            .ok_or_else(|| ended(hop))
    }

    pub(super) fn borrow(&mut self, carrier: Carrier) {
        self.0.push(TestHop { carrier, own: None });
    }

    pub(super) fn own(&mut self, target: &Target, path: Vec<String>, opened: super::Opened) {
        let super::Opened {
            handle,
            ended,
            guard,
            cutter,
            ..
        } = opened;
        let mut path = path;
        path.push(target.connection_id.clone());
        self.0.push(TestHop {
            carrier: Carrier {
                handle: Arc::new(handle),
                ended: ended.subscribe(),
                path,
                _user: Arc::default(),
            },
            own: Some((cutter, guard)),
        });
    }

    /// Closes what the test opened with a proper SSH disconnect.
    pub(super) async fn close(&mut self) {
        while let Some(hop) = self.0.pop() {
            if let Some((cutter, _guard)) = hop.own {
                hang_up(&hop.carrier.handle, cutter).await;
            }
        }
    }
}

fn ended(hop: &Hop) -> SshError {
    SshError::JumpEnded {
        jump: hop.name.clone(),
    }
}

impl SshManager {
    /// The open connection of the last jump host of `target`; `None` for a direct target only. A
    /// jump host that is not connected is an error, never a direct connection, and so is one
    /// edited since it connected: it is not the route the user sees and saved the password for.
    pub(super) async fn carrier_of(&self, target: &Target) -> Result<Option<Carrier>, SshError> {
        last_of(&*self.sessions.lock().await, &target.route)
    }

    /// A stream to `target` through `carrier`: the jump host resolves the name and connects.
    pub(super) async fn through(
        &self,
        carrier: &Carrier,
        target: &Target,
    ) -> Result<impl Wire + use<>, SshError> {
        let hop = target.route.last().ok_or(SshError::Network)?;
        // The open runs in its own task: one abandoned half-way would leave a late confirmation
        // with no owner, and the channel open on the server.
        let (tx, rx) = oneshot::channel();
        let handle = carrier.handle.clone();
        let (hostname, port) = (target.hostname.clone(), u32::from(target.port));
        tokio::spawn(async move {
            let opened = handle
                .channel_open_direct_tcpip(hostname, port, ORIGINATOR.0, ORIGINATOR.1)
                .await;
            // As a stream, which closes the channel wherever it is dropped.
            let _ = tx.send(opened.map(|channel| channel.into_stream()));
        });
        match timeout(self.timeouts.connect, rx).await {
            Ok(Ok(Ok(stream))) => Ok(stream),
            Ok(Ok(Err(russh::Error::ChannelOpenFailure(reason)))) => {
                // The reason code only: the description is text sent by the server.
                log::warn!(
                    "connection {}: the jump host refused a forwarding channel (reason code {})",
                    target.connection_id,
                    reason.code()
                );
                let jump = hop.name.clone();
                Err(match reason {
                    ChannelOpenFailure::AdministrativelyProhibited
                    | ChannelOpenFailure::UnknownChannelType => SshError::JumpProhibited { jump },
                    _ => SshError::JumpUnreachable {
                        jump,
                        address: format!("{}:{}", target.hostname, target.port),
                    },
                })
            }
            _ if !carrier.is_live() => Err(ended(hop)),
            Ok(_) => Err(SshError::Network),
            Err(_) => Err(SshError::Timeout),
        }
    }

    /// The live connections made through `connection_id`, the farthest first.
    pub async fn behind(&self, connection_id: &str) -> Vec<ConnectionInfo> {
        let sessions = self.sessions.lock().await;
        let mut out: Vec<_> = sessions
            .values()
            .filter(|c| c.is_live() && c.path.iter().any(|id| id == connection_id))
            .collect();
        out.sort_by(|a, b| {
            (b.path.len(), &a.info.connection_id).cmp(&(a.path.len(), &b.info.connection_id))
        });
        out.into_iter().map(|c| c.info.clone()).collect()
    }

    /// The open connection of a test's jump host, unless that host or one before it was edited
    /// since: a test is about the route as it is now.
    pub(super) async fn carrier_as(&self, target: &Target) -> Option<Carrier> {
        let sessions = self.sessions.lock().await;
        last_of(&sessions, &target.route).ok()?;
        let id = &target.connection_id;
        let conn = sessions.get(id).filter(|c| c.is_live())?;
        conn.is_at(&target.endpoint(), &target.route)
            .then(|| Carrier::of(id, conn))
    }

    /// Whether `connection_id` is open; a caller that finds it so has nothing to connect.
    pub async fn is_connected(&self, connection_id: &str) -> bool {
        let sessions = self.sessions.lock().await;
        sessions.get(connection_id).is_some_and(|c| c.is_live())
    }

    /// Disconnects `connection_id` if nothing uses it: no terminal, file, tunnel or request, no
    /// connection made or being made through it. `ignoring` users are not counted. Returns
    /// whether it was closed.
    pub async fn disconnect_if_unused(&self, connection_id: &str, ignoring: usize) -> bool {
        let mut sessions = self.sessions.lock().await;
        let unused = sessions.get(connection_id).is_some_and(|c| {
            Arc::strong_count(&c.users) <= 1 + ignoring
                && !c.extras.iter().any(|x| x.strong_count() > 0)
        }) && !sessions
            .values()
            .any(|c| c.is_live() && c.path.iter().any(|id| id == connection_id));
        let conn = if unused {
            sessions.remove(connection_id)
        } else {
            None
        };
        drop(sessions);
        match conn {
            Some(conn) => {
                super::close(conn).await;
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests;
