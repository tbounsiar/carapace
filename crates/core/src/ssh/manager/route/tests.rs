use tokio::sync::mpsc;

use super::super::{ConnectEvent, Credential, Emit, HostTestResult, TargetAuth, TestTicket};
use super::*;
use crate::secrets::{MemoryBackend, SavedKey, SecretStore};
use crate::ssh::known_hosts::KnownHosts;
use crate::ssh::test_server::*;
use crate::ssh::{ConnectionEvent, EndReason};

/// `n` servers, each host reached through the one before it. Connection ids are `c0`, `c1`...;
/// passwords are typed, and every host key is trusted unless a test says otherwise.
struct Chain {
    dir: tempfile::TempDir,
    manager: Arc<SshManager>,
    servers: Vec<TestServer>,
    targets: Vec<Target>,
    mem: Arc<MemoryBackend>,
    _secrets: SecretStore,
}

fn hop(target: &Target) -> Hop {
    Hop {
        host_id: target.host_id.clone(),
        connection_id: target.connection_id.clone(),
        name: target.connection_id.to_uppercase(),
        hostname: target.hostname.clone(),
        port: target.port,
        username: target.username.clone(),
    }
}

async fn chain_untrusted(seed: u8, n: u8) -> Chain {
    let dir = tempfile::tempdir().unwrap();
    let (secrets, mem) = MemoryBackend::store();
    let manager = Arc::new(isolated_manager_with(dir.path(), secrets.clone()));
    let mut servers = Vec::new();
    let mut targets: Vec<Target> = Vec::new();
    for i in 0..n {
        let server = start_server(seed + i).await;
        let auth = TargetAuth::Password { variable: None };
        let mut t = target(&format!("c{i}"), server.port, &format!("u{i}"), auth);
        t.host_id = format!("00000000-0000-4000-8000-0000000000b{i}");
        t.saved = Some(SavedKey::new(&t.host_id).unwrap());
        t.route = targets.iter().map(hop).collect();
        targets.push(t);
        servers.push(server);
    }
    Chain {
        dir,
        manager,
        servers,
        targets,
        mem,
        _secrets: secrets,
    }
}

async fn chain(seed: u8, n: u8) -> Chain {
    let c = chain_untrusted(seed, n).await;
    for i in 0..usize::from(n) {
        c.trust(i);
    }
    c
}

fn typed(secret: &str, remember: bool) -> Option<Credential> {
    Some(Credential {
        secret: secret.into(),
        remember,
    })
}

fn quiet() -> Emit {
    Arc::new(|_| {})
}

type Events = mpsc::UnboundedReceiver<ConnectEvent>;

fn recorded() -> (Emit, Events) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Arc::new(move |e| {
            let _ = tx.send(e);
        }),
        rx,
    )
}

async fn prompt(rx: &mut Events) -> (String, u16) {
    loop {
        if let ConnectEvent::HostKeyPrompt {
            request_id, port, ..
        } = rx.recv().await.expect("no prompt")
        {
            return (request_id, port);
        }
    }
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never happened: {what}");
}

impl Chain {
    fn trust(&self, i: usize) {
        let server = &self.servers[i];
        KnownHosts::new(self.dir.path().join("known_hosts"), None)
            .trust("127.0.0.1", server.port, server.key.public_key())
            .unwrap();
    }

    async fn connect_with(
        &self,
        i: usize,
        credential: Option<Credential>,
        emit: Emit,
    ) -> Result<ConnectionInfo, SshError> {
        self.manager
            .connect(&self.targets[i], credential, &|| true, emit)
            .await
    }

    async fn connect(&self, i: usize) -> Result<ConnectionInfo, SshError> {
        self.connect_with(i, typed(SERVER_PASSWORD, false), quiet())
            .await
    }

    async fn connect_all(&self) {
        for i in 0..self.targets.len() {
            self.connect(i).await.unwrap();
        }
    }

    async fn connected(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .manager
            .list()
            .await
            .into_iter()
            .map(|c| c.connection_id)
            .collect();
        ids.sort();
        ids
    }

    fn ends(&self) -> mpsc::UnboundedReceiver<(String, EndReason, Option<String>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.manager.subscribe_ends(Arc::new(move |e| {
            let ConnectionEvent::ConnectionEnded {
                connection_id,
                reason,
                jump,
            } = e;
            tx.send((connection_id, reason, jump)).is_ok()
        }));
        rx
    }

    async fn hop_probe(&self, ticket: &mut TestTicket, i: usize) -> Result<(), SshError> {
        self.manager
            .probe_jump(
                ticket,
                &self.targets[i],
                typed(SERVER_PASSWORD, true),
                quiet(),
            )
            .await
    }

    async fn last_probe(&self, ticket: &mut TestTicket) -> Result<HostTestResult, SshError> {
        let target = self.targets.last().unwrap();
        self.manager
            .probe(ticket, target, typed(SERVER_PASSWORD, true), quiet())
            .await
    }

    async fn all_closed(&self) {
        eventually("every server connection closed", || {
            self.servers.iter().all(|s| s.open_sessions() == 0)
        })
        .await;
    }
}

async fn next_ends(
    rx: &mut mpsc::UnboundedReceiver<(String, EndReason, Option<String>)>,
    n: usize,
) -> Vec<(String, EndReason, Option<String>)> {
    let mut out = Vec::new();
    for _ in 0..n {
        let next = timeout(Duration::from_secs(10), rx.recv()).await;
        out.push(next.expect("no end event").unwrap());
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[tokio::test]
async fn each_hop_is_reached_through_the_one_before_and_gets_only_its_own_secret() {
    let c = chain(150, 3).await;
    c.connect(0).await.unwrap();
    c.connect_with(1, typed("wrong-for-c1", false), quiet())
        .await
        .unwrap_err();
    c.connect(1).await.unwrap();
    c.connect_with(2, typed("wrong-for-c2", false), quiet())
        .await
        .unwrap_err();
    c.connect(2).await.unwrap();
    assert_eq!(c.connected().await, ["c0", "c1", "c2"]);

    let address = |i: usize| format!("127.0.0.1:{}", c.servers[i].port);
    assert_eq!(c.servers[0].forwards(), [address(1), address(1)]);
    assert_eq!(c.servers[1].forwards(), [address(2), address(2)]);
    assert!(c.servers[2].forwards().is_empty());
    assert_eq!(c.servers[0].passwords(), [SERVER_PASSWORD]);
    assert_eq!(c.servers[1].passwords(), ["wrong-for-c1", SERVER_PASSWORD]);
    assert_eq!(c.servers[2].passwords(), ["wrong-for-c2", SERVER_PASSWORD]);

    let (mut channel, session) = c.manager.open_channel("c2").await.unwrap();
    channel.request_shell(true).await.unwrap();
    channel.data(&b"hello"[..]).await.unwrap();
    let echoed = async {
        while let Some(msg) = channel.wait().await {
            if let russh::ChannelMsg::Data { data } = msg {
                return data.to_vec();
            }
        }
        Vec::new()
    };
    assert_eq!(echoed.await, b"hello");
    drop(session);
}

#[tokio::test]
async fn a_remembered_secret_is_saved_for_its_own_hop() {
    let c = chain(154, 2).await;
    c.connect_with(0, typed(SERVER_PASSWORD, true), quiet())
        .await
        .unwrap();
    assert!(!c.mem.accounts().is_empty());
    let saved = c.mem.accounts();
    assert!(saved.iter().all(|a| a.contains(&c.targets[0].host_id)));
    let missing = c.connect_with(1, None, quiet()).await.unwrap_err();
    assert_eq!(missing.code(), "secret_required");
    assert_eq!(c.servers[1].accepted(), 0);
}

#[tokio::test]
async fn a_jump_host_that_is_not_connected_is_never_replaced_by_a_direct_connection() {
    let c = chain(156, 3).await;
    let err = c.connect(2).await.unwrap_err();
    assert_eq!(err.code(), "jump_ended");
    assert_eq!(err.to_string(), "The connection to C0 ended.");
    let mut ticket = c.manager.start_test("t").unwrap();
    assert_eq!(
        c.last_probe(&mut ticket).await.unwrap_err().code(),
        "jump_ended"
    );
    // The nearest jump host only: the one before the host is still missing.
    c.connect(0).await.unwrap();
    let err = c.connect(2).await.unwrap_err();
    assert_eq!(err.to_string(), "The connection to C1 ended.");
    assert_eq!(c.servers[1].accepted() + c.servers[2].accepted(), 0);
    assert!(c.servers[0].forwards().is_empty());
}

#[tokio::test]
async fn every_hop_is_checked_against_known_hosts() {
    let c = chain_untrusted(160, 3).await;
    c.trust(0);
    c.connect(0).await.unwrap();
    let (emit, mut rx) = recorded();
    let ((), refused) = tokio::join!(
        async {
            let (id, port) = prompt(&mut rx).await;
            assert_eq!(port, c.servers[1].port);
            c.manager.answer_host_key(&id, false).unwrap();
        },
        c.connect_with(1, typed(SERVER_PASSWORD, false), emit)
    );
    assert_eq!(refused.unwrap_err().code(), "host_key_rejected");
    assert!(c.servers[1].passwords().is_empty());
    assert_eq!(c.servers[2].accepted(), 0);
    eventually("the refused hop closed", || {
        c.servers[1].open_sessions() == 0
    })
    .await;
    assert_eq!(c.connected().await, ["c0"]);

    c.trust(1);
    c.connect(1).await.unwrap();
    KnownHosts::new(c.dir.path().join("known_hosts"), None)
        .trust("127.0.0.1", c.servers[2].port, ed25519(1).public_key())
        .unwrap();
    let (emit, mut rx) = recorded();
    let changed = c
        .connect_with(2, typed(SERVER_PASSWORD, false), emit)
        .await
        .unwrap_err();
    assert_eq!(changed.code(), "host_key_changed");
    let mut fingerprint = None;
    while let Ok(e) = rx.try_recv() {
        match e {
            ConnectEvent::HostKeyChanged {
                port,
                fingerprint: f,
                ..
            } => {
                assert_eq!(port, c.servers[2].port);
                fingerprint = Some(f);
            }
            ConnectEvent::HostKeyPrompt { .. } => panic!("a changed key is not a prompt"),
            ConnectEvent::Status { .. } => {}
        }
    }
    assert!(c.servers[2].passwords().is_empty());
    c.manager
        .replace_host_key("c2", &fingerprint.unwrap())
        .unwrap();
    c.connect(2).await.unwrap();
}

#[tokio::test]
async fn a_jump_host_that_cannot_forward_is_named() {
    let c = chain(164, 2).await;
    c.connect(0).await.unwrap();
    let first = &c.servers[0];
    for reason in [
        ChannelOpenFailure::AdministrativelyProhibited,
        ChannelOpenFailure::UnknownChannelType,
    ] {
        first.refuse_forwarding(Some(reason));
        let err = c.connect(1).await.unwrap_err();
        assert_eq!(err.code(), "jump_prohibited");
        assert_eq!(
            err.to_string(),
            "C0 does not allow port forwarding, which a jump host needs."
        );
    }
    first.refuse_forwarding(Some(ChannelOpenFailure::ConnectFailed));
    let err = c.connect(1).await.unwrap_err();
    assert_eq!(err.code(), "jump_unreachable");
    assert_eq!(
        err.to_string(),
        format!("C0 could not reach 127.0.0.1:{}.", c.servers[1].port)
    );
    first.refuse_forwarding(None);
    c.connect(1).await.unwrap();
}

#[tokio::test]
async fn cancelling_closes_what_the_connect_opened_and_keeps_the_jump_host() {
    let c = chain_untrusted(166, 2).await;
    c.trust(0);
    c.connect(0).await.unwrap();

    // While the user is asked about the key.
    let (emit, mut rx) = recorded();
    let (cancel, cancelled) = oneshot::channel();
    let connect = c.manager.connect_timed(
        &c.targets[1],
        typed(SERVER_PASSWORD, true),
        &|| true,
        cancelled,
        emit,
    );
    let (id, result) = tokio::join!(
        async {
            let (id, _) = prompt(&mut rx).await;
            cancel.send(()).unwrap();
            id
        },
        connect
    );
    assert_eq!(result.err().unwrap().code(), "cancelled");
    eventually("the cancelled hop closed", || {
        c.servers[1].open_sessions() == 0
    })
    .await;
    // The question went away with the connect: a late answer trusts nothing.
    let _ = c.manager.answer_host_key(&id, true);
    assert!(c.manager.pending.lock().unwrap().is_empty());

    // While the jump host is still connecting to the target; the sender dropped this time.
    c.trust(1);
    c.servers[0].delay_forwarding(Duration::from_millis(300));
    let (cancel, cancelled) = oneshot::channel();
    let connect = c.manager.connect_timed(
        &c.targets[1],
        typed(SERVER_PASSWORD, true),
        &|| true,
        cancelled,
        quiet(),
    );
    let forwards = c.servers[0].forwards().len();
    let ((), result) = tokio::join!(
        async {
            eventually("the channel asked for", || {
                c.servers[0].forwards().len() > forwards
            })
            .await;
            drop(cancel);
        },
        connect
    );
    assert_eq!(result.err().unwrap().code(), "cancelled");
    let accepted = c.servers[1].accepted();
    eventually("the late channel opened and closed", || {
        c.servers[1].accepted() > accepted && c.servers[1].open_sessions() == 0
    })
    .await;
    assert!(c.servers[1].passwords().is_empty());
    assert!(c.mem.accounts().is_empty());
    assert_eq!(c.connected().await, ["c0"]);
    assert!(c.manager.disconnect_if_unused("c0", 0).await);
    c.all_closed().await;
}

#[tokio::test]
async fn losing_a_jump_host_ends_every_connection_behind_it_and_names_it() {
    let c = chain(170, 3).await;
    c.connect_all().await;
    let mut ends = c.ends();
    c.servers[0].drop_clients().await;
    let jump = Some("c0".to_owned());
    assert_eq!(
        next_ends(&mut ends, 3).await,
        [
            ("c0".into(), EndReason::Lost, None),
            ("c1".into(), EndReason::Jump, jump.clone()),
            ("c2".into(), EndReason::Jump, jump),
        ]
    );
    assert!(c.connected().await.is_empty());
    c.all_closed().await;
}

#[tokio::test]
async fn losing_a_host_leaves_its_jump_host_alone() {
    let c = chain(174, 3).await;
    c.connect_all().await;
    let mut ends = c.ends();
    c.servers[1].drop_clients().await;
    assert_eq!(
        next_ends(&mut ends, 2).await,
        [
            ("c1".into(), EndReason::Lost, None),
            ("c2".into(), EndReason::Jump, Some("c1".into())),
        ]
    );
    assert_eq!(c.connected().await, ["c0"]);
}

#[tokio::test]
async fn disconnecting_a_jump_host_closes_the_hosts_behind_it_first() {
    let c = chain(178, 3).await;
    c.connect_all().await;
    let behind: Vec<_> = c
        .manager
        .behind("c0")
        .await
        .into_iter()
        .map(|i| i.connection_id)
        .collect();
    assert_eq!(behind, ["c2", "c1"]);
    assert!(c.manager.behind("c2").await.is_empty());
    let mut ends = c.ends();
    c.manager.disconnect("c0").await.unwrap();
    assert_eq!(
        next_ends(&mut ends, 3).await,
        ["c0", "c1", "c2"].map(|id| (id.to_owned(), EndReason::User, None))
    );
    c.all_closed().await;
}

#[tokio::test]
async fn a_jump_host_is_closed_only_when_nothing_uses_it() {
    let c = chain(182, 2).await;
    c.connect_all().await;
    assert!(!c.manager.disconnect_if_unused("c0", 0).await, "carries c1");
    c.manager.disconnect("c1").await.unwrap();
    let session = c.manager.session("c0").await.unwrap();
    assert!(!c.manager.disconnect_if_unused("c0", 0).await, "in use");
    assert!(c.manager.disconnect_if_unused("c0", 1).await, "ignored use");
    drop(session);
    assert!(!c.manager.disconnect_if_unused("c0", 0).await, "gone");
    c.all_closed().await;
}

#[tokio::test]
async fn a_connect_in_progress_ends_with_its_jump_host() {
    let c = chain_untrusted(184, 2).await;
    c.trust(0);
    c.connect(0).await.unwrap();
    let (emit, mut rx) = recorded();
    let (id, result) = tokio::join!(
        async {
            let (id, _) = prompt(&mut rx).await;
            c.manager.disconnect("c0").await.unwrap();
            id
        },
        c.connect_with(1, typed(SERVER_PASSWORD, false), emit)
    );
    assert_eq!(result.unwrap_err().code(), "jump_ended");
    let _ = c.manager.answer_host_key(&id, true);
    assert!(c.connected().await.is_empty());
    assert!(c.servers[1].passwords().is_empty());
}

#[tokio::test]
async fn extra_connections_take_the_same_route() {
    let c = chain(186, 2).await;
    c.connect(0).await.unwrap();
    c.connect_with(1, typed(SERVER_PASSWORD, true), quiet())
        .await
        .unwrap();
    c.servers[1].set_max_sessions(1);
    let first = c.manager.open_channel("c1").await.unwrap();
    let second = c.manager.open_channel("c1").await.unwrap();
    assert_eq!(c.manager.extra_count("c1").await, 1);
    assert_eq!(c.servers[0].forwards().len(), 2);
    assert_eq!(c.servers[1].accepted(), 2);
    drop((first, second));
    c.manager.disconnect("c0").await.unwrap();
    c.all_closed().await;
}

#[tokio::test]
async fn a_test_opens_the_route_and_leaves_nothing_behind() {
    let c = chain(188, 3).await;
    let mut ticket = c.manager.start_test("t").unwrap();
    c.hop_probe(&mut ticket, 0).await.unwrap();
    c.hop_probe(&mut ticket, 1).await.unwrap();
    assert!(c.connected().await.is_empty(), "a test registers nothing");
    // A refused secret is tried again on the hops already open.
    let target = &c.targets[2];
    let refused = c
        .manager
        .probe(&mut ticket, target, typed("no", true), quiet())
        .await;
    assert_eq!(refused.unwrap_err().code(), "auth_failed");
    let result = c.last_probe(&mut ticket).await.unwrap();
    assert_eq!(result.address, format!("u2@127.0.0.1:{}", target.port));
    drop(ticket);
    c.all_closed().await;
    assert_eq!(
        c.servers.iter().map(|s| s.accepted()).collect::<Vec<_>>(),
        [1, 1, 2]
    );
    assert!(c.mem.accounts().is_empty());
}

#[tokio::test]
async fn a_test_borrows_open_connections_and_closes_only_its_own() {
    let c = chain(192, 3).await;
    c.connect(0).await.unwrap();
    let mut ticket = c.manager.start_test("t").unwrap();
    c.hop_probe(&mut ticket, 0).await.unwrap();
    c.hop_probe(&mut ticket, 1).await.unwrap();
    assert_eq!(c.servers[0].accepted(), 1);
    assert!(
        !c.manager.disconnect_if_unused("c0", 0).await,
        "the test uses it"
    );
    drop(ticket);
    eventually("the test's own hop closed", || {
        c.servers[1].open_sessions() == 0
    })
    .await;
    assert_eq!(c.connected().await, ["c0"]);
    assert_eq!(c.servers[0].open_sessions(), 1);
}

#[tokio::test]
async fn a_cancelled_test_closes_its_hops_and_stays_cancelled() {
    let c = chain_untrusted(196, 2).await;
    c.trust(0);
    let mut ticket = c.manager.start_test("t").unwrap();
    c.hop_probe(&mut ticket, 0).await.unwrap();
    let (emit, mut rx) = recorded();
    let ((), result) = tokio::join!(
        async {
            prompt(&mut rx).await;
            c.manager.cancel_test("t").unwrap();
        },
        c.manager.probe(
            &mut ticket,
            &c.targets[1],
            typed(SERVER_PASSWORD, false),
            emit
        )
    );
    assert_eq!(result.unwrap_err().code(), "cancelled");
    assert_eq!(
        c.last_probe(&mut ticket).await.unwrap_err().code(),
        "cancelled"
    );
    drop(ticket);
    c.all_closed().await;
}

/// Relays to `port` until frozen; then it neither reads nor closes, like a hung server.
async fn freezable(port: u16) -> (u16, tokio::sync::watch::Sender<bool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let own = listener.local_addr().unwrap().port();
    let (freeze, frozen) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut near, _)) = listener.accept().await {
            let mut frozen = frozen.clone();
            held.push(tokio::spawn(async move {
                let mut far = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut near, &mut far) => {}
                    () = async { drop(frozen.wait_for(|f| *f).await) } => std::future::pending().await,
                }
            }));
        }
    });
    (own, freeze)
}

#[tokio::test]
async fn a_host_that_hangs_does_not_keep_its_jump_host_open() {
    let mut c = chain(202, 2).await;
    let (port, freeze) = freezable(c.servers[1].port).await;
    KnownHosts::new(c.dir.path().join("known_hosts"), None)
        .trust("127.0.0.1", port, c.servers[1].key.public_key())
        .unwrap();
    c.targets[1].port = port;
    c.connect_all().await;
    let (channel, session) = c.manager.open_channel("c1").await.unwrap();
    let jump = c.manager.session("c0").await.unwrap();
    freeze.send(true).unwrap();
    // Filled until the connection cannot even take the disconnect.
    let chunk = vec![b'x'; 32 * 1024];
    while timeout(Duration::from_millis(300), channel.data(&chunk[..]))
        .await
        .is_ok()
    {}
    timeout(Duration::from_secs(8), c.manager.disconnect("c0"))
        .await
        .expect("the disconnect hangs")
        .unwrap();
    // Seen from here: the test bastion itself is stuck writing to the frozen host.
    eventually("both streams gone", || {
        jump.handle.is_closed() && session.handle.is_closed()
    })
    .await;
    assert!(c.connected().await.is_empty());
}

#[tokio::test]
async fn a_test_does_not_borrow_a_jump_host_edited_since_it_connected() {
    let mut c = chain(204, 2).await;
    c.connect(0).await.unwrap();
    c.targets[0].username = "other".into();
    c.targets[1].route = vec![hop(&c.targets[0])];
    let mut ticket = c.manager.start_test("t").unwrap();
    c.hop_probe(&mut ticket, 0).await.unwrap();
    assert_eq!(c.servers[0].accepted(), 2);
    c.last_probe(&mut ticket).await.unwrap();
    drop(ticket);
    eventually("only the app's connection left", || {
        c.servers[0].open_sessions() == 1
    })
    .await;
}

#[tokio::test]
async fn a_saved_password_is_not_sent_through_another_route() {
    let mut c = chain(206, 2).await;
    c.connect(0).await.unwrap();
    c.connect_with(1, typed(SERVER_PASSWORD, true), quiet())
        .await
        .unwrap();
    c.manager.disconnect("c1").await.unwrap();
    c.connect_with(1, None, quiet()).await.unwrap();
    c.manager.disconnect("c1").await.unwrap();
    let sent = c.servers[1].passwords().len();
    c.manager.disconnect("c0").await.unwrap();
    c.targets[0].username = "other".into();
    c.targets[1].route = vec![hop(&c.targets[0])];
    c.connect(0).await.unwrap();
    let err = c.connect_with(1, None, quiet()).await.unwrap_err();
    assert_eq!(err.code(), "secret_required");
    assert_eq!(c.servers[1].passwords().len(), sent);
}

#[tokio::test]
async fn a_jump_host_edited_since_it_connected_carries_nothing_new() {
    let mut c = chain(208, 3).await;
    c.connect(0).await.unwrap();
    c.connect(1).await.unwrap();
    // The farther of the two is as before; the one it goes through is not.
    c.targets[0].username = "other".into();
    c.targets[2].route[0] = hop(&c.targets[0]);
    let err = c.connect(2).await.unwrap_err();
    assert!(matches!(err, SshError::JumpChanged { jump } if jump == "C0"));
    assert_eq!(c.servers[2].accepted(), 0);
    c.manager.disconnect("c0").await.unwrap();
    c.targets[1].route = vec![hop(&c.targets[0])];
    c.targets[2].route = c.targets[..2].iter().map(hop).collect();
    c.connect_all().await;
}

#[tokio::test]
async fn a_test_does_not_borrow_a_jump_host_behind_an_edited_one() {
    let mut c = chain(211, 3).await;
    c.connect(0).await.unwrap();
    c.connect(1).await.unwrap();
    c.targets[0].username = "other".into();
    c.targets[1].route = vec![hop(&c.targets[0])];
    c.targets[2].route = c.targets[..2].iter().map(hop).collect();
    let mut ticket = c.manager.start_test("t").unwrap();
    c.hop_probe(&mut ticket, 0).await.unwrap();
    c.hop_probe(&mut ticket, 1).await.unwrap();
    // The open one goes through the first host as it was.
    assert_eq!(c.servers[1].accepted(), 2);
    c.last_probe(&mut ticket).await.unwrap();
}

/// What a shell of the test server answers to `text`.
async fn echo(channel: &mut russh::Channel<russh::client::Msg>, text: &'static [u8]) {
    channel.data(text).await.unwrap();
    while let Some(msg) = channel.wait().await {
        if let russh::ChannelMsg::Data { data } = msg {
            assert_eq!(&data[..], text);
            return;
        }
    }
    panic!("the shell ended");
}

#[tokio::test]
async fn a_flooding_host_whose_connection_is_stuck_does_not_stall_its_jump_host() {
    let c = chain(214, 2).await;
    c.connect_all().await;
    let (mut other, _session) = c.manager.open_channel("c0").await.unwrap();
    other.request_shell(true).await.unwrap();
    echo(&mut other, b"before").await;
    // Nobody reads this shell: its connection stops taking data, as it does when it is stuck
    // writing to a host that does not read.
    let (flooded, _held) = c.manager.open_channel("c1").await.unwrap();
    flooded.request_shell(true).await.unwrap();
    flooded.data(SHELL_FLOOD).await.unwrap();
    eventually("the flood", || c.servers[1].flood_sent() > 1024 * 1024).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    timeout(Duration::from_secs(15), echo(&mut other, b"after"))
        .await
        .expect("the other session stalls");
    assert!(c.connected().await.contains(&"c0".to_owned()));
}
