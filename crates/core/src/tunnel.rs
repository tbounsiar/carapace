//! Saved local port forwards. A running tunnel listens on `127.0.0.1:<local port>` and carries
//! each accepted socket over its own `direct-tcpip` channel of one SSH connection (host and
//! environment). It stops when asked, when the server refuses forwarding, or when that
//! connection ends. Payload bytes are counted, never logged.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::ChannelOpenFailure;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::config::{ConfigStore, Tunnel};
use crate::error::CommandError;
use crate::resolve::locate;
use crate::ssh::{SessionRef, SshManager, connection_id};
use crate::text::{Localized, Text};
use crate::vars::{Layers, resolve_forward};

/// Sockets one tunnel carries at once; further clients wait in the listen backlog.
pub const MAX_OPEN: usize = 64;
/// Time the server has to confirm a forwarding channel.
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
/// Same originator as HTTP via a host: the real client address is not the server's business.
const ORIGINATOR: (&str, u32) = ("127.0.0.1", 0);
const BUFFER: usize = 16 * 1024;
/// A client silent both ways this long loses its slot. Long enough for an idle database or
/// SSH-in-SSH session between keystrokes, short enough that forgotten sockets cannot hold all
/// `MAX_OPEN` slots for good.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// A tunnel resolved for one connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    pub connection_id: String,
    pub host_id: String,
    pub tunnel_id: String,
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    /// For error texts: the host's name and the tunnel's label or `localhost:<port>`.
    pub host_name: String,
    pub tunnel_name: String,
}

/// The name a tunnel is shown under when it has no label. Not `localhost`: clients may try
/// `::1` first, which the tunnel does not listen on and another program could.
pub fn display_name(t: &Tunnel) -> String {
    t.label
        .clone()
        .unwrap_or_else(|| format!("127.0.0.1:{}", t.local_port))
}

/// Resolves the saved tunnel `tunnel_id` of `host_id` under `environment_id` with the host's
/// variable layers. Fails with `missing_variables` or `invalid_input` before any network call.
pub fn resolve(
    store: &ConfigStore,
    host_id: &str,
    environment_id: Option<&str>,
    tunnel_id: &str,
) -> Result<Forward, CommandError> {
    let config = store.snapshot()?;
    let at = locate(&config, host_id, environment_id)?;
    let tunnel = at
        .host
        .tunnels
        .iter()
        .find(|t| t.id == tunnel_id)
        .ok_or_else(|| CommandError::from(crate::config::ConfigError::NotFound("tunnel")))?;
    let (remote_host, remote_port) =
        resolve_forward(tunnel, Layers::of(&config, at.project, at.environment))?;
    Ok(Forward {
        connection_id: connection_id(host_id, at.environment.map(|e| e.id.as_str())),
        host_id: host_id.to_owned(),
        tunnel_id: tunnel.id.clone(),
        local_port: tunnel.local_port,
        remote_host,
        remote_port,
        host_name: at.host.name.clone(),
        tunnel_name: display_name(tunnel),
    })
}

/// Ids of the host's tunnels flagged "start at connect", in saved order.
pub fn autostart(store: &ConfigStore, host_id: &str) -> Vec<String> {
    store
        .snapshot()
        .ok()
        .and_then(|c| {
            c.host(host_id).map(|h| {
                h.tunnels
                    .iter()
                    .filter(|t| t.start_at_connect)
                    .map(|t| t.id.clone())
                    .collect()
            })
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelError {
    NotConnected {
        host: String,
    },
    AlreadyRunning,
    /// Taken by something outside the app.
    PortInUse {
        port: u16,
    },
    /// Taken by another running tunnel of the app.
    PortUsedByTunnel {
        port: u16,
        tunnel: String,
        host: String,
    },
    /// Binding needs privileges (ports below 1024 on Linux and macOS before 10.14).
    PortPrivileged {
        port: u16,
    },
    Bind {
        port: u16,
        kind: &'static str,
    },
    /// A stop for this tunnel arrived while it was starting.
    Cancelled,
}

impl TunnelError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotConnected { .. } => "not_connected",
            Self::AlreadyRunning => "conflict",
            Self::PortInUse { .. } | Self::PortUsedByTunnel { .. } => "port_in_use",
            Self::PortPrivileged { .. } => "permission_denied",
            Self::Bind { .. } => "io",
            Self::Cancelled => "cancelled",
        }
    }
}

impl std::fmt::Display for TunnelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text().message)
    }
}

impl std::error::Error for TunnelError {}

impl Localized for TunnelError {
    fn text(&self) -> Text {
        match self {
            Self::NotConnected { host } => crate::text!(
                "errors.tunnel.notConnected",
                "not started: {host} is not connected",
                host = host.as_str()
            ),
            Self::AlreadyRunning => {
                crate::text!(
                    "errors.tunnel.alreadyRunning",
                    "this tunnel is already running"
                )
            }
            Self::PortInUse { port } => crate::text!(
                "errors.tunnel.portInUse",
                "port {port} is already in use on this computer; free it or pick another local port",
                port = *port
            ),
            Self::PortUsedByTunnel { port, tunnel, host } => crate::text!(
                "errors.tunnel.portUsedByTunnel",
                "port {port} is already used by {tunnel} on {host}",
                port = *port,
                tunnel = tunnel.as_str(),
                host = host.as_str()
            ),
            Self::PortPrivileged { port } => crate::text!(
                "errors.tunnel.portPrivileged",
                "port {port} needs administrator rights; pick a port above 1023",
                port = *port
            ),
            Self::Cancelled => crate::text!(
                "errors.tunnel.cancelled",
                "the tunnel was stopped while starting"
            ),
            Self::Bind { port, kind } => crate::text!(
                "errors.tunnel.bind",
                "could not listen on port {port} ({kind})",
                port = *port,
                kind = *kind
            ),
        }
    }
}

impl From<TunnelError> for CommandError {
    fn from(e: TunnelError) -> Self {
        CommandError::new(e.code(), e.text())
    }
}

/// Why a tunnel is not listening (any more).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Ended {
    /// The SSH connection it ran on closed or was lost.
    ConnectionClosed,
    /// The server refused a forwarding channel as prohibited (`AllowTcpForwarding no`,
    /// `PermitOpen`): every later client would be refused too.
    Refused,
}

/// The last failure of a client of a listening tunnel; cleared by the next success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Fault {
    /// The server could not reach the target, or did not answer in time.
    Unreachable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Listening,
    Ended(Ended),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub connection_id: String,
    pub host_id: String,
    pub tunnel_id: String,
    pub local_port: u16,
    /// The resolved target, `host:port`.
    pub target: String,
    pub state: State,
    pub open: usize,
    /// Bytes from the server to local clients.
    pub bytes_in: u64,
    /// Bytes from local clients to the server.
    pub bytes_out: u64,
    pub fault: Option<Fault>,
}

#[derive(Default)]
struct Stats {
    open: AtomicUsize,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
    fault: Mutex<Option<Fault>>,
    /// Channel opens still waiting for the server's answer.
    opening: AtomicUsize,
}

type Key = (String, String);

struct Entry {
    forward: Forward,
    stats: Arc<Stats>,
    /// `None` once the tunnel ended on its own; the entry stays for its status.
    running: Option<Running>,
    ended: Option<Ended>,
    /// Tells an entry apart from a later start of the same tunnel.
    serial: u64,
}

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<Key, Entry>,
    /// Starts waiting for their session: token and host id.
    pending: HashMap<Key, (u64, String)>,
    /// Bumped by every `stop` of a key, when `stop` is called (not when it runs).
    epochs: HashMap<Key, u64>,
    serial: u64,
}

/// The running tunnels of the app. Cheap to clone.
#[derive(Clone)]
pub struct Tunnels {
    inner: Arc<Mutex<Inner>>,
    changed: Arc<watch::Sender<u64>>,
}

impl Default for Tunnels {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            changed: Arc::new(watch::channel(0).0),
        }
    }
}

fn key(connection_id: &str, tunnel_id: &str) -> Key {
    (connection_id.to_owned(), tunnel_id.to_owned())
}

impl Tunnels {
    /// Bumped whenever a tunnel starts, stops or ends, or its clients or fault change; byte
    /// counts change without a bump (read them with [`Tunnels::list`]).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every listening tunnel, and every tunnel that ended on its own since its last start.
    pub fn list(&self) -> Vec<Status> {
        let inner = self.lock();
        let mut out: Vec<Status> = inner
            .entries
            .values()
            .map(|e| Status {
                connection_id: e.forward.connection_id.clone(),
                host_id: e.forward.host_id.clone(),
                tunnel_id: e.forward.tunnel_id.clone(),
                local_port: e.forward.local_port,
                target: format!("{}:{}", e.forward.remote_host, e.forward.remote_port),
                state: e.ended.map_or(State::Listening, State::Ended),
                open: e.stats.open.load(Ordering::Relaxed),
                bytes_in: e.stats.bytes_in.load(Ordering::Relaxed),
                bytes_out: e.stats.bytes_out.load(Ordering::Relaxed),
                fault: *e.stats.fault.lock().unwrap_or_else(|e| e.into_inner()),
            })
            .collect();
        out.sort_by(|a, b| (&a.connection_id, a.local_port).cmp(&(&b.connection_id, b.local_port)));
        out
    }

    /// Starts `forward` on the live connection it names. The listener is bound before this
    /// returns, so a port in use fails here.
    pub async fn start(&self, ssh: &SshManager, forward: Forward) -> Result<(), TunnelError> {
        let k = key(&forward.connection_id, &forward.tunnel_id);
        let token = self.register(&k, &forward.host_id);
        let result = self.start_pending(ssh, forward, &k, token, None).await;
        self.unregister(&k, token);
        result
    }

    /// Resolves the saved tunnel and starts it. The start is registered before the store is
    /// read, so a deletion is never missed: written before the read, the tunnel is not found;
    /// written after it, [`Tunnels::retain_saved`] cancels the start. `since` is the key's
    /// [`Tunnels::epoch`] when the user asked to start: a `stop` called after that cancels the
    /// start even when it ran first.
    pub async fn start_saved(
        &self,
        store: &ConfigStore,
        ssh: &SshManager,
        host_id: &str,
        environment_id: Option<&str>,
        tunnel_id: &str,
        since: Option<u64>,
    ) -> Result<(), CommandError> {
        let k = key(&connection_id(host_id, environment_id), tunnel_id);
        let token = self.register(&k, host_id);
        let result = match resolve(store, host_id, environment_id, tunnel_id) {
            Ok(forward) => self
                .start_pending(ssh, forward, &k, token, since)
                .await
                .map_err(CommandError::from),
            Err(e) => Err(e),
        };
        self.unregister(&k, token);
        result
    }

    /// Registered before the first await, so a stop issued while a start waits cancels it.
    fn register(&self, k: &Key, host_id: &str) -> u64 {
        let mut inner = self.lock();
        inner.serial += 1;
        let token = inner.serial;
        inner.pending.insert(k.clone(), (token, host_id.to_owned()));
        token
    }

    fn unregister(&self, k: &Key, token: u64) {
        let mut inner = self.lock();
        if inner.pending.get(k).is_some_and(|(t, _)| *t == token) {
            inner.pending.remove(k);
        }
    }

    async fn start_pending(
        &self,
        ssh: &SshManager,
        forward: Forward,
        k: &Key,
        token: u64,
        since: Option<u64>,
    ) -> Result<(), TunnelError> {
        let session = ssh
            .session(&forward.connection_id)
            .await
            .filter(|s| !ended(s))
            .ok_or_else(|| TunnelError::NotConnected {
                host: forward.host_name.clone(),
            })?;
        // Checks, bind and insert under one lock (the bind does not await), so a stop or
        // another start cannot slip in between.
        let mut inner = self.lock();
        let stopped_since = since.is_some_and(|e| inner.epochs.get(k).copied().unwrap_or(0) != e);
        if stopped_since || !inner.pending.get(k).is_some_and(|(t, _)| *t == token) {
            return Err(TunnelError::Cancelled);
        }
        if inner.entries.get(k).is_some_and(|e| e.running.is_some()) {
            return Err(TunnelError::AlreadyRunning);
        }
        if let Some(other) = inner
            .entries
            .values()
            .find(|e| e.running.is_some() && e.forward.local_port == forward.local_port)
        {
            return Err(TunnelError::PortUsedByTunnel {
                port: forward.local_port,
                tunnel: other.forward.tunnel_name.clone(),
                host: other.forward.host_name.clone(),
            });
        }
        let listener = bind(forward.local_port)?;
        let stats = Arc::new(Stats::default());
        let (stop, stop_rx) = watch::channel(false);
        let task = tokio::spawn(accept_loop(Loop {
            tunnels: self.clone(),
            key: k.clone(),
            serial: token,
            listener,
            session,
            target: (forward.remote_host.clone(), forward.remote_port),
            stats: stats.clone(),
            stop: stop_rx,
        }));
        log::info!(
            "tunnel started on connection {} (local port {})",
            forward.connection_id,
            forward.local_port
        );
        inner.entries.insert(
            k.clone(),
            Entry {
                forward,
                stats,
                running: Some(Running { stop, task }),
                ended: None,
                serial: token,
            },
        );
        drop(inner);
        self.bump();
        Ok(())
    }

    /// The key's stop count, for [`Tunnels::start_saved`].
    pub fn epoch(&self, connection_id: &str, tunnel_id: &str) -> u64 {
        let k = key(connection_id, tunnel_id);
        self.lock().epochs.get(&k).copied().unwrap_or(0)
    }

    /// Whether nothing runs, ended or is starting.
    pub fn is_idle(&self) -> bool {
        let inner = self.lock();
        inner.entries.is_empty() && inner.pending.is_empty()
    }

    /// Stops the tunnel and waits until its port is free and its clients are closed. Also
    /// forgets an ended tunnel's status. Unknown tunnels are a no-op. The key's epoch is bumped
    /// by the call itself, before the returned future runs, so a start the user asked for
    /// earlier is cancelled whichever task runs first.
    pub fn stop(
        &self,
        connection_id: &str,
        tunnel_id: &str,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let k = key(connection_id, tunnel_id);
        *self.lock().epochs.entry(k.clone()).or_default() += 1;
        let this = self.clone();
        async move {
            let removed = {
                let mut inner = this.lock();
                inner.pending.remove(&k);
                inner.entries.remove(&k)
            };
            if let Some(e) = removed {
                finish(e).await;
                this.bump();
            }
        }
    }

    /// Stops every tunnel, running or starting, matching `pick(connection id, host id, tunnel id)`.
    pub async fn stop_where(&self, pick: impl Fn(&str, &str, &str) -> bool) {
        let removed: Vec<Entry> = {
            let mut inner = self.lock();
            inner
                .pending
                .retain(|(conn, tunnel), (_, host)| !pick(conn, host, tunnel));
            let keys: Vec<Key> = inner
                .entries
                .iter()
                .filter(|(_, e)| {
                    pick(
                        &e.forward.connection_id,
                        &e.forward.host_id,
                        &e.forward.tunnel_id,
                    )
                })
                .map(|(k, _)| k.clone())
                .collect();
            keys.iter()
                .filter_map(|k| inner.entries.remove(k))
                .collect()
        };
        if removed.is_empty() {
            return;
        }
        for e in removed {
            finish(e).await;
        }
        self.bump();
    }

    /// Stops everything, at app exit.
    pub async fn shutdown(&self) {
        self.stop_where(|_, _, _| true).await;
    }

    /// Stops every tunnel, running or starting, that `config` no longer holds (deleted, or its
    /// host deleted, by an edit, an import or an undo). A tunnel that is still saved keeps
    /// running with the target it started with.
    pub async fn retain_saved(&self, config: &crate::config::ConfigFile) {
        self.stop_where(|_, host, tunnel| {
            !config
                .host(host)
                .is_some_and(|h| h.tunnels.iter().any(|t| t.id == tunnel))
        })
        .await;
    }

    /// Called by the accept loop when it ends on its own.
    fn ended(&self, key: &Key, serial: u64, why: Ended) {
        let mut inner = self.lock();
        if let Some(e) = inner.entries.get_mut(key)
            && e.serial == serial
        {
            e.running = None;
            e.ended = Some(why);
        }
        drop(inner);
        self.bump();
    }
}

async fn finish(e: Entry) {
    if let Some(r) = e.running {
        let _ = r.stop.send(true);
        let _ = r.task.await;
        log::info!(
            "tunnel stopped on connection {} (local port {})",
            e.forward.connection_id,
            e.forward.local_port
        );
    }
}

fn ended(s: &SessionRef) -> bool {
    s.handle.is_closed() || s.ended.borrow().is_some()
}

/// Binds `127.0.0.1:port` only. On Windows the socket is exclusive, so a port another program
/// already listens on (even on `0.0.0.0`) is refused instead of shared.
fn bind(port: u16) -> Result<TcpListener, TunnelError> {
    probe(port)?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )
    .map_err(|e| bind_error(port, &e))?;
    exclusive(&socket).map_err(|e| bind_error(port, &e))?;
    socket
        .bind(&addr.into())
        .and_then(|()| socket.listen(128))
        .and_then(|()| socket.set_nonblocking(true))
        .map_err(|e| bind_error(port, &e))?;
    TcpListener::from_std(socket.into()).map_err(|e| bind_error(port, &e))
}

/// Windows, and macOS once the listener sets `SO_REUSEADDR`, let a socket bind `127.0.0.1:port`
/// while another program listens on `0.0.0.0:port` (the more specific address wins), which
/// would silently take that program's local clients. So first bind `0.0.0.0:port` without
/// listening. On Windows that fails when the port is bound on any address. On macOS, with
/// `SO_REUSEADDR` (so the stopped run's connections in TIME_WAIT do not count), it fails only
/// when another socket is bound to `0.0.0.0:port` itself; one on `127.0.0.1:port` is caught by
/// the listener's own bind, which needs that exact address.
#[cfg(not(target_os = "linux"))]
fn probe(port: u16) -> Result<(), TunnelError> {
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )
    .map_err(|e| bind_error(port, &e))?;
    // Same option as the listener, so connections of a stopped run in TIME_WAIT do not count.
    #[cfg(unix)]
    socket
        .set_reuse_address(true)
        .map_err(|e| bind_error(port, &e))?;
    socket
        .bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())
        .map_err(|e| bind_error(port, &e))
}

/// Linux refuses `127.0.0.1:port` while `0.0.0.0:port` listens, even with `SO_REUSEADDR`.
#[cfg(target_os = "linux")]
fn probe(_port: u16) -> Result<(), TunnelError> {
    Ok(())
}

#[cfg(windows)]
fn exclusive(socket: &socket2::Socket) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        SO_EXCLUSIVEADDRUSE, SOCKET, SOL_SOCKET, setsockopt,
    };
    let on: i32 = 1;
    // SAFETY: a valid socket handle owned by `socket`, and a pointer to a live i32 with its size.
    let r = unsafe {
        setsockopt(
            socket.as_raw_socket() as SOCKET,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const on).cast(),
            size_of::<i32>() as i32,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `SO_REUSEADDR` lets a restart bind while the previous run's accepted connections are in
/// TIME_WAIT (the tunnel closes them first on stop, so they sit on our side). Linux and BSD
/// still refuse a second live socket on the same address and port; that takes `SO_REUSEPORT`.
#[cfg(unix)]
fn exclusive(socket: &socket2::Socket) -> io::Result<()> {
    socket.set_reuse_address(true)
}

fn bind_error(port: u16, e: &io::Error) -> TunnelError {
    match e.kind() {
        io::ErrorKind::AddrInUse => TunnelError::PortInUse { port },
        // Windows answers WSAEACCES when another socket holds the port exclusively.
        io::ErrorKind::PermissionDenied if cfg!(windows) => TunnelError::PortInUse { port },
        io::ErrorKind::PermissionDenied => TunnelError::PortPrivileged { port },
        kind => TunnelError::Bind {
            port,
            kind: kind_code(kind),
        },
    }
}

/// A stable code for an I/O error kind, for texts and the log.
fn kind_code(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::AddrNotAvailable => "address_not_available",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::OutOfMemory => "out_of_memory",
        _ => "other",
    }
}

struct Loop {
    tunnels: Tunnels,
    key: Key,
    serial: u64,
    listener: TcpListener,
    session: SessionRef,
    target: (String, u16),
    stats: Arc<Stats>,
    stop: watch::Receiver<bool>,
}

enum Exit {
    Stopped,
    Ended(Ended),
}

async fn accept_loop(mut l: Loop) {
    let limit = Arc::new(Semaphore::new(MAX_OPEN));
    let mut clients: JoinSet<Result<(), Refused>> = JoinSet::new();
    let mut session_end = l.session.ended.clone();
    // A free client slot, taken before accepting: past `MAX_OPEN` clients wait in the backlog.
    let mut slot = None;
    let exit = loop {
        if ended(&l.session) {
            break Exit::Ended(Ended::ConnectionClosed);
        }
        tokio::select! {
            _ = l.stop.changed() => break Exit::Stopped,
            changed = session_end.changed() => {
                if changed.is_err() || session_end.borrow().is_some() {
                    break Exit::Ended(Ended::ConnectionClosed);
                }
            }
            Some(done) = clients.join_next(), if !clients.is_empty() => {
                if let Ok(Err(Refused)) = done {
                    break Exit::Ended(Ended::Refused);
                }
            }
            permit = limit.clone().acquire_owned(), if slot.is_none() => match permit {
                Ok(p) => slot = Some(p),
                Err(_) => break Exit::Stopped,
            },
            accepted = l.listener.accept(), if slot.is_some() => match accepted {
                Ok((socket, _)) => {
                    let Some(permit) = slot.take() else { continue };
                    let _ = socket.set_nodelay(true);
                    let (tx, opened) = tokio::sync::oneshot::channel();
                    let permit = Arc::new(permit);
                    // In the set, so a stop aborts an open the server has not answered yet.
                    clients.spawn(open_channel(
                        l.session.clone(),
                        l.target.clone(),
                        l.stats.clone(),
                        permit.clone(),
                        tx,
                    ));
                    clients.spawn(client(Client {
                        socket,
                        opened,
                        stats: l.stats.clone(),
                        tunnels: l.tunnels.clone(),
                        connection_id: l.key.0.clone(),
                        _permit: permit,
                    }));
                }
                Err(e) => {
                    // Out of file descriptors and the like: back off, keep listening.
                    log::warn!(
                        "tunnel on connection {}: accept failed ({})",
                        l.key.0,
                        kind_code(e.kind())
                    );
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            },
        }
    };
    drop(l.listener);
    // Dropping a client's channel stream sends CHANNEL_CLOSE; aborting drops it.
    clients.shutdown().await;
    l.stats.open.store(0, Ordering::Relaxed);
    if let Exit::Ended(why) = exit {
        log::info!("tunnel on connection {} ended ({why:?})", l.key.0);
        l.tunnels.ended(&l.key, l.serial, why);
    }
}

/// The server refused forwarding as prohibited.
struct Refused;

type Opened = Result<russh::Channel<russh::client::Msg>, russh::Error>;

struct Client {
    socket: TcpStream,
    opened: tokio::sync::oneshot::Receiver<Opened>,
    stats: Arc<Stats>,
    tunnels: Tunnels,
    connection_id: String,
    /// Shared with the channel open, which may outlive the client: an open the server never
    /// answers keeps its slot, so stalled opens stay bounded by `MAX_OPEN`.
    _permit: Arc<tokio::sync::OwnedSemaphorePermit>,
}

struct Opening<'a>(&'a Stats);

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        self.0.opening.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Runs apart from the client so a confirmation arriving after the client gave up is closed,
/// not left registered with no owner (see http::via). Aborted with the tunnel: a server that
/// answers after that keeps its channel until the connection ends.
async fn open_channel(
    session: SessionRef,
    (host, port): (String, u16),
    stats: Arc<Stats>,
    _permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    tx: tokio::sync::oneshot::Sender<Opened>,
) -> Result<(), Refused> {
    stats.opening.fetch_add(1, Ordering::Relaxed);
    let _opening = Opening(&stats);
    let opened = session
        .handle
        .channel_open_direct_tcpip(host, u32::from(port), ORIGINATOR.0, ORIGINATOR.1)
        .await;
    if let Err(Ok(late)) = tx.send(opened) {
        let _ = late.close().await;
    }
    Ok(())
}

struct OpenGuard<'a>(&'a Stats, &'a Tunnels);

impl Drop for OpenGuard<'_> {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::Relaxed);
        self.1.bump();
    }
}

fn set_fault(c: &Client, fault: Option<Fault>) {
    let mut slot = c.stats.fault.lock().unwrap_or_else(|e| e.into_inner());
    if *slot != fault {
        *slot = fault;
        drop(slot);
        c.tunnels.bump();
    }
}

async fn client(mut c: Client) -> Result<(), Refused> {
    c.stats.open.fetch_add(1, Ordering::Relaxed);
    c.tunnels.bump();
    let _open = OpenGuard(&c.stats, &c.tunnels);
    let channel = match tokio::time::timeout(OPEN_TIMEOUT, &mut c.opened).await {
        Ok(Ok(Ok(channel))) => channel,
        Ok(Ok(Err(russh::Error::ChannelOpenFailure(reason)))) => {
            // The reason code only: the description is peer text.
            log::warn!(
                "tunnel on connection {}: the server refused a forwarding channel (reason code {})",
                c.connection_id,
                reason.code()
            );
            return match reason {
                ChannelOpenFailure::AdministrativelyProhibited
                | ChannelOpenFailure::UnknownChannelType => Err(Refused),
                _ => {
                    set_fault(&c, Some(Fault::Unreachable));
                    Ok(())
                }
            };
        }
        _ => {
            set_fault(&c, Some(Fault::Unreachable));
            return Ok(());
        }
    };
    set_fault(&c, None);
    if carry(c.socket, channel.into_stream(), &c.stats, IDLE_TIMEOUT).await == Carried::Idle {
        log::info!(
            "tunnel on connection {}: closed a client idle for {} s",
            c.connection_id,
            IDLE_TIMEOUT.as_secs()
        );
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Carried {
    /// Both directions ended, or one failed.
    Done,
    /// Nothing was read either way for the idle timeout.
    Idle,
}

/// Pumps both ways until both ends are done or nothing is read for `idle`.
async fn carry<L, R>(local: L, remote: R, stats: &Stats, idle: Duration) -> Carried
where
    L: AsyncRead + AsyncWrite + Unpin,
    R: AsyncRead + AsyncWrite + Unpin,
{
    let (mut local_read, mut local_write) = tokio::io::split(local);
    let (mut remote_read, mut remote_write) = tokio::io::split(remote);
    let activity = Activity::new();
    let both = async {
        tokio::try_join!(
            pump(
                &mut local_read,
                &mut remote_write,
                &stats.bytes_out,
                &activity
            ),
            pump(
                &mut remote_read,
                &mut local_write,
                &stats.bytes_in,
                &activity
            ),
        )
    };
    tokio::select! {
        _ = both => Carried::Done,
        () = activity.idle_for(idle) => Carried::Idle,
    }
}

/// Time of the last read, in either direction.
struct Activity {
    start: tokio::time::Instant,
    last_ms: AtomicU64,
}

impl Activity {
    fn new() -> Self {
        Self {
            start: tokio::time::Instant::now(),
            last_ms: AtomicU64::new(0),
        }
    }

    fn touch(&self) {
        let ms = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_ms.store(ms, Ordering::Relaxed);
    }

    /// Resolves once `idle` has passed since the last read.
    async fn idle_for(&self, idle: Duration) {
        loop {
            let last = Duration::from_millis(self.last_ms.load(Ordering::Relaxed));
            let deadline = self.start + last + idle;
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// Copies until end of file, then passes the end on; counts the bytes.
async fn pump<R, W>(
    from: &mut R,
    to: &mut W,
    count: &AtomicU64,
    activity: &Activity,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; BUFFER];
    loop {
        let n = from.read(&mut buf).await?;
        activity.touch();
        if n == 0 {
            return to.shutdown().await;
        }
        // Counted before passing on, so the other side never sees bytes the count misses.
        count.fetch_add(n as u64, Ordering::Relaxed);
        to.write_all(&buf[..n]).await?;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod e2e_tests;
