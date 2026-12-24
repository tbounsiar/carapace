use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::config::model::AuthMethod;
use crate::config::{
    EnvironmentKind, HostInput, TunnelInput, Variable, VariableKind, VariableScope,
};
use crate::ssh::test_server::{Connected, TestServer, manager_for, start_server};

/// A port nothing listens on right now, never the same twice in this run. Taken below the
/// ephemeral ranges (Windows and macOS 49152+, Linux 32768+), so another test binding port 0
/// cannot be given it before the tunnel binds.
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // Spread test processes running at the same time apart.
    let offset = (std::process::id() % 100) as u16 * 100;
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(n < 10_000, "no free test port");
        let port = 20_000 + (offset + n) % 10_000;
        let free = |ip: &str| std::net::TcpListener::bind((ip, port)).is_ok();
        if free("127.0.0.1") && free("0.0.0.0") {
            return port;
        }
    }
}

/// A TCP server on 127.0.0.1 that echoes what it reads.
async fn echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

struct World {
    server: TestServer,
    connected: Connected,
    tunnels: Tunnels,
}

async fn world(seed: u8) -> World {
    let server = start_server(seed).await;
    let connected = manager_for(&server, "conn-1");
    connected.connect().await.unwrap();
    World {
        server,
        connected,
        tunnels: Tunnels::default(),
    }
}

fn forward(tunnel: &str, local_port: u16, remote_port: u16) -> Forward {
    Forward {
        connection_id: "conn-1".into(),
        host_id: "host-1".into(),
        tunnel_id: tunnel.into(),
        local_port,
        remote_host: "127.0.0.1".into(),
        remote_port,
        host_name: "web".into(),
        tunnel_name: format!("127.0.0.1:{local_port}"),
    }
}

async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn round_trip(port: u16, payload: &[u8]) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(payload).await.unwrap();
    let mut got = vec![0u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut got))
        .await
        .unwrap()
        .unwrap();
    got
}

#[tokio::test(flavor = "multi_thread")]
async fn carries_bytes_both_ways_and_counts_them() {
    let w = world(61).await;
    let target = echo_server().await;
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, target))
        .await
        .unwrap();
    assert_eq!(round_trip(port, b"hello tunnel").await, b"hello tunnel");
    let status = w.tunnels.list();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].state, State::Listening);
    assert_eq!(status[0].bytes_out, 12);
    assert_eq!(status[0].bytes_in, 12);
    assert_eq!(status[0].target, format!("127.0.0.1:{target}"));
    assert_eq!(
        w.server.forwards(),
        vec![format!("127.0.0.1:{target}")],
        "one channel per client"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn several_clients_at_once() {
    let w = world(62).await;
    let target = echo_server().await;
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, target))
        .await
        .unwrap();
    let mut joins = Vec::new();
    for i in 0..8u8 {
        joins.push(tokio::spawn(async move {
            let payload = vec![i; 50_000];
            assert_eq!(round_trip(port, &payload).await, payload);
        }));
    }
    for j in joins {
        j.await.unwrap();
    }
    assert_eq!(w.tunnels.list()[0].bytes_out, 400_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_frees_the_port_and_closes_clients() {
    let w = world(63).await;
    let target = echo_server().await;
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, target))
        .await
        .unwrap();
    let mut held = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    held.write_all(b"x").await.unwrap();
    let mut one = [0u8; 1];
    held.read_exact(&mut one).await.unwrap();
    wait_until("one open client", || w.tunnels.list()[0].open == 1).await;
    w.tunnels.stop("conn-1", "t1").await;
    assert!(w.tunnels.list().is_empty());
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), held.read_to_end(&mut rest)).await;
    assert!(read.is_ok(), "the client socket is closed by the stop");
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("port free after stop");
    // A restart on the same port works at once.
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, target))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_taken_outside_the_app_is_refused() {
    let w = world(64).await;
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let e = w
        .tunnels
        .start(&w.connected.manager, forward("t1", port, 9))
        .await
        .unwrap_err();
    assert_eq!(e, TunnelError::PortInUse { port });
    assert_eq!(CommandError::from(e).code, "port_in_use");
    assert!(w.tunnels.list().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_another_program_listens_on_for_every_address_is_refused() {
    let w = world(65).await;
    let taken = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let e = w
        .tunnels
        .start(&w.connected.manager, forward("t1", port, 9))
        .await
        .unwrap_err();
    assert_eq!(e, TunnelError::PortInUse { port });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_used_by_another_tunnel_names_it() {
    let w = world(66).await;
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, 9))
        .await
        .unwrap();
    let e = w
        .tunnels
        .start(&w.connected.manager, forward("t2", port, 9))
        .await
        .unwrap_err();
    assert_eq!(
        e,
        TunnelError::PortUsedByTunnel {
            port,
            tunnel: format!("127.0.0.1:{port}"),
            host: "web".into()
        }
    );
    let again = w
        .tunnels
        .start(&w.connected.manager, forward("t1", port, 9))
        .await
        .unwrap_err();
    assert_eq!(again, TunnelError::AlreadyRunning);
}

#[tokio::test(flavor = "multi_thread")]
async fn not_connected_is_refused_before_binding() {
    let w = world(67).await;
    let mut f = forward("t1", free_port(), 9);
    f.connection_id = "other".into();
    let e = w.tunnels.start(&w.connected.manager, f).await.unwrap_err();
    assert_eq!(e, TunnelError::NotConnected { host: "web".into() });
    assert_eq!(CommandError::from(e).code, "not_connected");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_refusing_forwarding_ends_the_tunnel() {
    let w = world(68).await;
    w.server
        .refuse_forwarding(Some(russh::ChannelOpenFailure::AdministrativelyProhibited));
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, 9))
        .await
        .unwrap();
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut rest)).await;
    wait_until("refused", || {
        w.tunnels.list()[0].state == State::Ended(Ended::Refused)
    })
    .await;
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("port free after a refusal");
    // Ended tunnels keep their status until started again or stopped.
    w.server.refuse_forwarding(None);
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, 9))
        .await
        .unwrap();
    assert_eq!(w.tunnels.list()[0].state, State::Listening);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_target_keeps_listening_with_a_fault() {
    let w = world(69).await;
    w.server
        .refuse_forwarding(Some(russh::ChannelOpenFailure::ConnectFailed));
    let target = echo_server().await;
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, target))
        .await
        .unwrap();
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut rest)).await;
    wait_until("fault", || {
        w.tunnels.list()[0].fault == Some(Fault::Unreachable)
    })
    .await;
    assert_eq!(w.tunnels.list()[0].state, State::Listening);
    w.server.refuse_forwarding(None);
    assert_eq!(round_trip(port, b"ok").await, b"ok");
    wait_until("fault cleared", || w.tunnels.list()[0].fault.is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_connection_ends_its_tunnels() {
    let w = world(70).await;
    let target = echo_server().await;
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, target))
        .await
        .unwrap();
    let mut changes = w.tunnels.subscribe();
    changes.mark_unchanged();
    w.connected.manager.disconnect("conn-1").await.unwrap();
    wait_until("ended", || {
        w.tunnels
            .list()
            .first()
            .is_some_and(|s| s.state == State::Ended(Ended::ConnectionClosed))
    })
    .await;
    assert!(changes.has_changed().unwrap());
    std::net::TcpListener::bind(("127.0.0.1", port))
        .expect("port free after the connection closed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_drop_ends_its_tunnels() {
    let w = world(71).await;
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, 9))
        .await
        .unwrap();
    // The test server only tracks clients that opened a session channel.
    let _session = w.connected.manager.open_channel("conn-1").await.unwrap();
    w.server.drop_clients().await;
    wait_until("ended", || {
        w.tunnels.list()[0].state == State::Ended(Ended::ConnectionClosed)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_where_picks_by_host() {
    let w = world(72).await;
    let (a, b) = (free_port(), free_port());
    w.tunnels
        .start(&w.connected.manager, forward("t1", a, 9))
        .await
        .unwrap();
    let mut other = forward("t2", b, 9);
    other.host_id = "host-2".into();
    w.tunnels.start(&w.connected.manager, other).await.unwrap();
    w.tunnels.stop_where(|_, host, _| host == "host-1").await;
    let left = w.tunnels.list();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].tunnel_id, "t2");
    w.tunnels.shutdown().await;
    assert!(w.tunnels.list().is_empty());
}

fn host_input(name: &str) -> HostInput {
    HostInput {
        name: name.into(),
        hostname: "example.com".into(),
        port: "22".into(),
        username: "me".into(),
        auth: AuthMethod::Agent,
        jump_host_id: None,
    }
}

fn tunnel_input(local_port: u16, remote_host: &str, remote_port: &str) -> TunnelInput {
    TunnelInput {
        id: None,
        label: None,
        local_port,
        remote_host: remote_host.into(),
        remote_port: remote_port.into(),
        start_at_connect: false,
    }
}

#[test]
fn resolves_with_the_environment_layer() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let project = store.create_project("Shop").unwrap();
    let env = store
        .create_environment(&project.id, "staging", EnvironmentKind::Staging)
        .unwrap();
    let plain = |name: &str, value: &str| Variable {
        name: name.into(),
        kind: VariableKind::Plain,
        value: Some(value.into()),
    };
    let project_scope = VariableScope::Project {
        project_id: project.id.clone(),
    };
    store
        .set_variables(&project_scope, &[plain("db", "db.internal")])
        .unwrap();
    let env_scope = VariableScope::Environment {
        project_id: project.id.clone(),
        environment_id: env.id.clone(),
    };
    store
        .set_variables(&env_scope, &[plain("db_port", "6432")])
        .unwrap();
    let host = store
        .create_host(Some(&project.id), None, &host_input("db-1"))
        .unwrap();
    let mut labelled = tunnel_input(15432, "${db}", "${db_port}");
    labelled.label = Some("  Postgres ".into());
    labelled.start_at_connect = true;
    let host = store
        .set_tunnels(
            &host.id,
            &[labelled, tunnel_input(18080, "localhost", "8080")],
        )
        .unwrap();
    let id = host.tunnels[0].id.clone();
    assert_eq!(host.tunnels[0].label.as_deref(), Some("Postgres"));

    let f = resolve(&store, &host.id, Some(&env.id), &id).unwrap();
    assert_eq!(
        (f.remote_host.as_str(), f.remote_port, f.local_port),
        ("db.internal", 6432, 15432)
    );
    assert_eq!(f.connection_id, connection_id(&host.id, Some(&env.id)));
    assert_eq!(f.tunnel_name, "Postgres");

    let missing = resolve(&store, &host.id, None, &id).unwrap_err();
    assert_eq!(missing.code, "missing_variables");
    let gone = resolve(&store, &host.id, None, "nope").unwrap_err();
    assert_eq!(gone.code, "not_found");
    assert_eq!(autostart(&store, &host.id), vec![id]);
}

#[test]
fn set_tunnels_keeps_ids_and_checks_ports() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let host = store.create_host(None, None, &host_input("h")).unwrap();
    let saved = store
        .set_tunnels(&host.id, &[tunnel_input(2000, "localhost", "80")])
        .unwrap();
    let id = saved.tunnels[0].id.clone();
    let mut kept = tunnel_input(2001, "localhost", "81");
    kept.id = Some(id.clone());
    let mut foreign = tunnel_input(2002, "localhost", "82");
    let foreign_id = uuid::Uuid::new_v4().to_string();
    foreign.id = Some(foreign_id.clone());
    let after = store.set_tunnels(&host.id, &[kept, foreign]).unwrap();
    assert_eq!(after.tunnels[0].id, id, "an existing id is kept");
    assert_ne!(
        after.tunnels[1].id, foreign_id,
        "an id the host does not have is replaced"
    );
    let dup = store
        .set_tunnels(
            &host.id,
            &[
                tunnel_input(3000, "localhost", "80"),
                tunnel_input(3000, "localhost", "81"),
            ],
        )
        .unwrap_err();
    assert!(matches!(dup, crate::config::ConfigError::InvalidInput(_)));
    for bad in [
        tunnel_input(0, "localhost", "80"),
        tunnel_input(3000, "bad host", "80"),
        tunnel_input(3000, "localhost", "70000"),
        tunnel_input(3000, "${unclosed", "80"),
    ] {
        assert!(store.set_tunnels(&host.id, &[bad]).is_err());
    }
    let mut long = tunnel_input(3000, "localhost", "80");
    long.label = Some("x".repeat(65));
    assert!(store.set_tunnels(&host.id, &[long]).is_err());
    let many: Vec<_> = (0..33)
        .map(|i| tunnel_input(4000 + i, "localhost", "80"))
        .collect();
    assert!(store.set_tunnels(&host.id, &many).is_err());
    // Reloaded from disk unchanged.
    let reread = ConfigStore::new(dir.path().to_path_buf())
        .snapshot()
        .unwrap();
    assert_eq!(reread.host(&host.id).unwrap().tunnels, after.tunnels);
}

#[test]
fn concurrent_tunnel_edits_all_land() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let host = store.create_host(None, None, &host_input("h")).unwrap();
    std::thread::scope(|s| {
        for i in 0..8u16 {
            let (store, host_id) = (&store, &host.id);
            s.spawn(move || {
                store
                    .edit_tunnels(host_id, |list| {
                        list.push(tunnel_input(5000 + i, "localhost", "80"));
                        Ok(())
                    })
                    .unwrap();
            });
        }
    });
    let saved = store
        .snapshot()
        .unwrap()
        .host(&host.id)
        .unwrap()
        .tunnels
        .clone();
    let mut ports: Vec<u16> = saved.iter().map(|t| t.local_port).collect();
    ports.sort_unstable();
    assert_eq!(ports, (5000..5008).collect::<Vec<_>>());

    // Ids are kept, a failing change saves nothing, and the result is checked like set_tunnels.
    let first = saved[0].id.clone();
    let after = store
        .edit_tunnels(&host.id, |list| {
            list[0].start_at_connect = true;
            Ok(())
        })
        .unwrap();
    assert_eq!(after.tunnels[0].id, first);
    assert!(after.tunnels[0].start_at_connect);
    let refused = store.edit_tunnels(&host.id, |_| {
        Err(crate::config::ConfigError::NotFound("tunnel"))
    });
    assert!(matches!(
        refused,
        Err(crate::config::ConfigError::NotFound("tunnel"))
    ));
    let dup = store.edit_tunnels(&host.id, |list| {
        list.push(tunnel_input(5000, "localhost", "81"));
        Ok(())
    });
    assert!(matches!(
        dup,
        Err(crate::config::ConfigError::InvalidInput(_))
    ));
    let reread = store.snapshot().unwrap();
    assert_eq!(reread.host(&host.id).unwrap().tunnels, after.tunnels);
    assert!(store.edit_tunnels("nope", |_| Ok(())).is_err());
}

#[test]
fn hosts_without_tunnels_write_no_field() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    store.create_host(None, None, &host_input("h")).unwrap();
    let raw = std::fs::read_to_string(dir.path().join("data.json")).unwrap();
    assert!(!raw.contains("tunnels"));
}

#[test]
fn a_file_with_a_bad_tunnel_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let host = store.create_host(None, None, &host_input("h")).unwrap();
    store
        .set_tunnels(&host.id, &[tunnel_input(2000, "localhost", "80")])
        .unwrap();
    let path = dir.path().join("data.json");
    let raw = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        raw.replace("\"localPort\": 2000", "\"localPort\": 0"),
    )
    .unwrap();
    let e = ConfigStore::new(dir.path().to_path_buf())
        .snapshot()
        .unwrap_err();
    assert!(matches!(e, crate::config::ConfigError::Corrupt));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_a_start_cancels_it() {
    let w = world(73).await;
    let port = free_port();
    let tunnels = w.tunnels.clone();
    // Either order is fine; what must never happen is a tunnel left running after the stop.
    let start = {
        let manager = &w.connected.manager;
        let f = forward("t1", port, 9);
        async move { tunnels.start(manager, f).await }
    };
    let stop = async {
        tokio::task::yield_now().await;
        w.tunnels.stop("conn-1", "t1").await;
    };
    let (started, ()) = tokio::join!(start, stop);
    match started {
        Err(TunnelError::Cancelled) => assert!(w.tunnels.list().is_empty()),
        // The start finished before the stop ran: then the stop stopped it.
        Ok(()) => assert!(w.tunnels.list().is_empty()),
        Err(e) => panic!("{e:?}"),
    }
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("port free");
}

#[test]
fn a_saved_label_must_be_trimmed() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let host = store.create_host(None, None, &host_input("h")).unwrap();
    let mut t = tunnel_input(2000, "localhost", "80");
    t.label = Some("pg".into());
    store.set_tunnels(&host.id, &[t]).unwrap();
    let path = dir.path().join("data.json");
    let raw = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, raw.replace("\"label\": \"pg\"", "\"label\": \"  \"")).unwrap();
    assert!(
        ConfigStore::new(dir.path().to_path_buf())
            .snapshot()
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn retain_saved_stops_tunnels_the_config_no_longer_holds() {
    let w = world(74).await;
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let host = store.create_host(None, None, &host_input("web")).unwrap();
    let host = store
        .set_tunnels(&host.id, &[tunnel_input(free_port(), "127.0.0.1", "9")])
        .unwrap();
    let saved = host.tunnels[0].clone();
    let mut kept = forward(&saved.id, saved.local_port, 9);
    kept.host_id = host.id.clone();
    let gone = forward("not-saved", free_port(), 9);
    w.tunnels.start(&w.connected.manager, kept).await.unwrap();
    w.tunnels.start(&w.connected.manager, gone).await.unwrap();
    w.tunnels.retain_saved(&store.snapshot().unwrap()).await;
    let left = w.tunnels.list();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].tunnel_id, saved.id);
}

#[tokio::test(flavor = "multi_thread")]
async fn start_saved_refuses_a_deleted_tunnel() {
    let w = world(75).await;
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let host = store.create_host(None, None, &host_input("web")).unwrap();
    let e = w
        .tunnels
        .start_saved(&store, &w.connected.manager, &host.id, None, "nope", None)
        .await
        .unwrap_err();
    assert_eq!(e.code, "not_found");
    // Not connected: the host's connection id is not the test server's.
    let host = store
        .set_tunnels(&host.id, &[tunnel_input(free_port(), "127.0.0.1", "9")])
        .unwrap();
    let e = w
        .tunnels
        .start_saved(
            &store,
            &w.connected.manager,
            &host.id,
            None,
            &host.tunnels[0].id,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, "not_connected");
    assert!(w.tunnels.list().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_called_after_the_start_was_asked_cancels_it_even_when_it_runs_first() {
    let server = start_server(76).await;
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let host = store.create_host(None, None, &host_input("web")).unwrap();
    let host = store
        .set_tunnels(&host.id, &[tunnel_input(free_port(), "127.0.0.1", "9")])
        .unwrap();
    let connected = manager_for(&server, &host.id);
    connected.connect().await.unwrap();
    let tunnels = Tunnels::default();
    let id = host.tunnels[0].id.clone();
    let since = tunnels.epoch(&host.id, &id);
    // The stop runs to completion before the start even begins.
    tunnels.stop(&host.id, &id).await;
    let e = tunnels
        .start_saved(&store, &connected.manager, &host.id, None, &id, Some(since))
        .await
        .unwrap_err();
    assert_eq!(e.code, "cancelled");
    assert!(tunnels.is_idle());
    // A start asked after the stop runs.
    let since = tunnels.epoch(&host.id, &id);
    tunnels
        .start_saved(&store, &connected.manager, &host.id, None, &id, Some(since))
        .await
        .unwrap();
    assert!(!tunnels.is_idle());
}

#[tokio::test(start_paused = true)]
async fn a_silent_client_is_closed_after_the_idle_timeout() {
    let stats = Stats::default();
    let (local, _local_peer) = tokio::io::duplex(64);
    let (remote, _remote_peer) = tokio::io::duplex(64);
    let idle = Duration::from_secs(60);
    let began = tokio::time::Instant::now();
    assert_eq!(carry(local, remote, &stats, idle).await, Carried::Idle);
    assert_eq!(began.elapsed(), idle);
}

#[tokio::test(start_paused = true)]
async fn reads_either_way_keep_a_client_open() {
    let stats = Stats::default();
    let (local, mut local_peer) = tokio::io::duplex(64);
    let (remote, mut remote_peer) = tokio::io::duplex(64);
    let idle = Duration::from_secs(60);
    let began = tokio::time::Instant::now();
    let talk = async move {
        let mut one = [0u8; 1];
        // Only the client talks, then only the server: each read pushes the deadline back.
        for _ in 0..3 {
            tokio::time::sleep(idle / 2).await;
            local_peer.write_all(b"a").await.unwrap();
            remote_peer.read_exact(&mut one).await.unwrap();
        }
        for _ in 0..3 {
            tokio::time::sleep(idle / 2).await;
            remote_peer.write_all(b"b").await.unwrap();
            local_peer.read_exact(&mut one).await.unwrap();
        }
        (local_peer, remote_peer)
    };
    let (carried, _peers) = tokio::join!(carry(local, remote, &stats, idle), talk);
    assert_eq!(carried, Carried::Idle);
    assert_eq!(began.elapsed(), idle * 3 + idle);
    assert_eq!(stats.bytes_out.load(Ordering::Relaxed), 3);
    assert_eq!(stats.bytes_in.load(Ordering::Relaxed), 3);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_ends_both_ways_is_done() {
    let stats = Stats::default();
    let (local, local_peer) = tokio::io::duplex(64);
    let (remote, remote_peer) = tokio::io::duplex(64);
    drop((local_peer, remote_peer));
    let carried = carry(local, remote, &stats, Duration::from_secs(60)).await;
    assert_eq!(carried, Carried::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_aborts_a_channel_open_the_server_has_not_answered() {
    let w = world(77).await;
    w.server.delay_forwarding(Duration::from_secs(30));
    let port = free_port();
    w.tunnels
        .start(&w.connected.manager, forward("t1", port, 9))
        .await
        .unwrap();
    let stats = w
        .tunnels
        .lock()
        .entries
        .get(&("conn-1".to_string(), "t1".to_string()))
        .unwrap()
        .stats
        .clone();
    let _client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    wait_until("a pending open", || {
        stats.opening.load(Ordering::Relaxed) == 1
    })
    .await;
    w.tunnels.stop("conn-1", "t1").await;
    assert_eq!(stats.opening.load(Ordering::Relaxed), 0);
}
