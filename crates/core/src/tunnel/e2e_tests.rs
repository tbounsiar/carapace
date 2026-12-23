//! Tunnels against the disposable sshd in `e2e/sshd`. Run only with `CARAPACE_E2E=1`
//! after `node e2e/sshd/setup.mjs up`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use super::*;
use crate::ssh::test_server::{E2E_SERVER, isolated_manager, target};
use crate::ssh::{ConnectEvent, TargetAuth};

const CONNECTION: &str = "e2e-tunnel";

fn enabled() -> bool {
    let on = std::env::var("CARAPACE_E2E").is_ok_and(|v| v == "1");
    if !on {
        eprintln!("skipped: set CARAPACE_E2E=1 to run the sshd e2e tests");
    }
    on
}

fn key_path() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e/.work/id_ed25519");
    assert!(path.exists(), "missing {path:?}, run setup.mjs up");
    let canonical = std::fs::canonicalize(path).unwrap();
    let s = canonical.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

/// Connects through the real host key prompt, answered like a user accepting it.
async fn connected(dir: &Path) -> Arc<SshManager> {
    let ssh = Arc::new(isolated_manager(dir));
    let target = target(
        CONNECTION,
        2222,
        "carapace",
        TargetAuth::Key {
            key_path: key_path(),
            passphrase: None,
            registered: Vec::new(),
        },
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let emit: Arc<dyn Fn(ConnectEvent) + Send + Sync> = Arc::new(move |e| {
        let _ = tx.send(e);
    });
    let manager = ssh.clone();
    let task = tokio::spawn(async move { manager.connect(&target, None, &|| true, emit).await });
    loop {
        match rx.recv().await.expect("connect ended without a prompt") {
            ConnectEvent::HostKeyPrompt { request_id, .. } => {
                ssh.answer_host_key(&request_id, true).unwrap();
                break;
            }
            ConnectEvent::Status { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    task.await.unwrap().unwrap();
    ssh
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn forward(tunnel: &str, local_port: u16, remote_port: u16) -> Forward {
    Forward {
        connection_id: CONNECTION.into(),
        host_id: CONNECTION.into(),
        tunnel_id: tunnel.into(),
        local_port,
        remote_host: "localhost".into(),
        remote_port,
        host_name: "e2e".into(),
        tunnel_name: tunnel.into(),
    }
}

/// The server's own sshd, reached through the tunnel, greets with its banner and answers a
/// client banner; closing the connection ends the tunnel and frees the port.
#[tokio::test(flavor = "multi_thread")]
async fn talks_to_a_service_on_the_server_through_a_tunnel() {
    if !enabled() {
        return;
    }
    let _shared = E2E_SERVER.read().await;
    let dir = tempfile::tempdir().unwrap();
    let ssh = connected(dir.path()).await;
    let tunnels = Tunnels::default();
    let port = free_port();
    tunnels
        .start(&ssh, forward("sshd", port, 22))
        .await
        .unwrap();

    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut banner = Vec::new();
    let mut byte = [0u8; 1];
    while !banner.ends_with(b"\n") {
        tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut byte))
            .await
            .expect("banner in time")
            .unwrap();
        banner.push(byte[0]);
    }
    assert!(banner.starts_with(b"SSH-2.0-OpenSSH"), "{banner:?}");
    s.write_all(b"SSH-2.0-carapace-e2e\r\n").await.unwrap();
    let status = tunnels.list();
    assert_eq!(status[0].state, State::Listening);
    assert!(status[0].bytes_in >= banner.len() as u64);
    assert_eq!(status[0].open, 1);
    drop(s);

    ssh.disconnect(CONNECTION).await.unwrap();
    for _ in 0..250 {
        if tunnels.list()[0].state == State::Ended(Ended::ConnectionClosed) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        tunnels.list()[0].state,
        State::Ended(Ended::ConnectionClosed)
    );
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("port free");
}

async fn read_line(s: &mut TcpStream) -> Vec<u8> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while !line.ends_with(b"\n") {
        tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut byte))
            .await
            .expect("line in time")
            .unwrap();
        line.push(byte[0]);
    }
    line
}

/// Bytes go both ways: the server only sends its key exchange init after it has read the client
/// banner written through the tunnel. Stop then frees the port and the tunnel starts again.
#[tokio::test(flavor = "multi_thread")]
async fn bytes_round_trip_and_stop_frees_the_port() {
    if !enabled() {
        return;
    }
    let _shared = E2E_SERVER.read().await;
    let dir = tempfile::tempdir().unwrap();
    let ssh = connected(dir.path()).await;
    let tunnels = Tunnels::default();
    let port = free_port();
    tunnels
        .start(&ssh, forward("round-trip", port, 22))
        .await
        .unwrap();

    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let banner = read_line(&mut s).await;
    assert!(banner.starts_with(b"SSH-2.0-OpenSSH"), "{banner:?}");
    let hello = b"SSH-2.0-carapace-e2e\r\n";
    s.write_all(hello).await.unwrap();
    let mut kex = [0u8; 6];
    tokio::time::timeout(Duration::from_secs(10), s.read_exact(&mut kex))
        .await
        .expect("key exchange init in time")
        .unwrap();
    // SSH_MSG_KEXINIT is message 20, after the 4-byte length and the padding length byte.
    assert_eq!(kex[5], 20, "{kex:?}");
    for _ in 0..250 {
        let st = &tunnels.list()[0];
        if st.bytes_out >= hello.len() as u64 && st.bytes_in >= (banner.len() + kex.len()) as u64 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let st = &tunnels.list()[0];
    assert!(st.bytes_out >= hello.len() as u64, "{st:?}");
    assert!(st.bytes_in >= (banner.len() + kex.len()) as u64, "{st:?}");
    drop(s);

    tunnels.stop(CONNECTION, "round-trip").await;
    assert!(tunnels.list().is_empty());
    drop(std::net::TcpListener::bind(("127.0.0.1", port)).expect("port free after stop"));

    tunnels
        .start(&ssh, forward("round-trip", port, 22))
        .await
        .unwrap();
    let mut again = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(read_line(&mut again).await.starts_with(b"SSH-2.0-OpenSSH"));
    drop(again);
    tunnels.shutdown().await;
    ssh.disconnect(CONNECTION).await.unwrap();
}

/// OpenSSH answers "connect failed" for a closed port on its side: the tunnel keeps listening
/// and reports the fault.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_target_is_a_fault_not_an_end() {
    if !enabled() {
        return;
    }
    let _shared = E2E_SERVER.read().await;
    let dir = tempfile::tempdir().unwrap();
    let ssh = connected(dir.path()).await;
    let tunnels = Tunnels::default();
    let port = free_port();
    tunnels
        .start(&ssh, forward("closed", port, 1))
        .await
        .unwrap();
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut rest)).await;
    for _ in 0..250 {
        if tunnels.list()[0].fault.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = &tunnels.list()[0];
    assert_eq!(status.fault, Some(Fault::Unreachable));
    assert_eq!(status.state, State::Listening);
    tunnels.shutdown().await;
    ssh.disconnect(CONNECTION).await.unwrap();
}
