use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::config::model::{RequestAuth, Row};
use crate::config::{EnvironmentKind, Variable, VariableKind, VariableScope};
use crate::http::HttpState;
use crate::secrets::{MemoryBackend, VarKey};

struct World {
    _dir: tempfile::TempDir,
    store: ConfigStore,
    secrets: SecretStore,
    env: String,
    home_request: String,
    request: String,
}

fn var(name: &str, kind: VariableKind, value: Option<&str>) -> Variable {
    Variable {
        name: name.into(),
        kind,
        value: value.map(str::to_owned),
    }
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let (secrets, _) = MemoryBackend::store();
    let project = store.create_project("Api").unwrap().id;
    let env = store
        .create_environment(&project, "Staging", EnvironmentKind::Staging)
        .unwrap()
        .id;
    store
        .set_variables(
            &VariableScope::Global,
            &[var("tok", VariableKind::Secret, None)],
        )
        .unwrap();
    store
        .set_variables(
            &VariableScope::Environment {
                project_id: project.clone(),
                environment_id: env.clone(),
            },
            &[
                var("host", VariableKind::Plain, Some("127.0.0.1")),
                var("etok", VariableKind::Secret, None),
            ],
        )
        .unwrap();
    let home_request = store.create_request(None, None, "home", None).unwrap().id;
    let request = store
        .create_request(Some(&project), None, "r", None)
        .unwrap()
        .id;
    World {
        _dir: dir,
        store,
        secrets,
        env,
        home_request,
        request,
    }
}

fn draft(url: &str, token: &str) -> RequestDefinition {
    RequestDefinition {
        via_host_id: None,
        url: url.into(),
        auth: RequestAuth::Bearer {
            token: Some(token.into()),
        },
        ..RequestDefinition::default()
    }
}

/// A send with no history.
#[allow(clippy::too_many_arguments)]
async fn send(
    store: &ConfigStore,
    secrets: &SecretStore,
    http: &HttpState,
    ssh: &SshManager,
    request_id: &str,
    draft: &RequestDefinition,
    environment_id: Option<&str>,
    send_id: &str,
) -> Res<HttpResult> {
    attempt(
        store,
        secrets,
        http,
        ssh,
        request_id,
        draft,
        environment_id,
        send_id,
    )
    .await?
    .result()
}

/// A manager with no connection, for sends that go direct.
fn no_ssh() -> SshManager {
    crate::ssh::test_server::isolated_manager(&std::env::temp_dir())
}

fn prepare_in(w: &World, request: &str, d: &RequestDefinition, env: Option<&str>) -> Res<Ready> {
    let cfg = w.store.snapshot().unwrap();
    prepare(&cfg, &w.secrets, request, d, env)
}

fn code_and_key(r: Res<Ready>) -> (&'static str, Option<&'static str>) {
    let e = r.err().expect("an error");
    (e.code, e.key)
}

#[test]
fn reads_the_secrets_a_send_needs_and_names_the_ones_without_a_value() {
    let w = world();
    let d = draft("https://${host}/", "${etok}");
    let e = prepare_in(&w, &w.request, &d, Some(&w.env)).err().unwrap();
    assert_eq!(e.code, "secret_not_set");
    assert_eq!(e.key, Some("errors.http.secretNotSet"));
    assert_eq!(e.params["name"], "etok");
    assert_eq!(e.params["env"], "Staging");
    assert_eq!(e.params["level"], "environment");

    w.secrets
        .set_var(
            &VarKey::environment(&w.env, "etok").unwrap(),
            &SecretString::from("value-1".to_owned()),
        )
        .unwrap();
    let ready = prepare_in(&w, &w.request, &d, Some(&w.env)).unwrap();
    assert_eq!(ready.request.url, "https://127.0.0.1/");
    assert_eq!(ready.secrets.0.len(), 1);
    let env = ready.environment.unwrap();
    assert_eq!(
        (env.id.as_str(), env.name.as_str()),
        (w.env.as_str(), "Staging")
    );

    let d = draft("https://a.example/", "${tok}");
    let e = prepare_in(&w, &w.home_request, &d, None).err().unwrap();
    assert_eq!(
        (e.code, e.key),
        ("secret_not_set", Some("errors.http.secretNotSetNone"))
    );
    assert_eq!(e.params["level"], "global");
}

#[test]
fn refuses_before_any_network_call() {
    let w = world();
    let d = draft("https://${host}/", "${tok}");
    let e = prepare_in(&w, &w.request, &d, None).err().unwrap();
    assert_eq!(
        (e.code, e.key),
        (
            "missing_variables",
            Some("errors.http.missingVariablesNone")
        )
    );
    assert_eq!(e.params["names"], "host");
    let other = w.store.create_project("Other").unwrap().id;
    let foreign = w
        .store
        .create_environment(&other, "Prod", EnvironmentKind::Production)
        .unwrap()
        .id;
    let e = prepare_in(&w, &w.request, &d, Some(&foreign))
        .err()
        .unwrap();
    assert_eq!(e.code, "not_found");
    assert_eq!(
        code_and_key(prepare_in(&w, &w.home_request, &d, Some(&w.env))),
        ("invalid_input", Some("errors.http.environmentInHome"))
    );
    let e = prepare_in(&w, "nope", &d, None).err().unwrap();
    assert_eq!(e.code, "not_found");
    assert_eq!(e.params["what"], "request");

    let d = draft("https://${tok}/", "${tok}");
    assert_eq!(
        code_and_key(prepare_in(&w, &w.home_request, &d, None)),
        ("secret_in_url", Some("errors.http.secretInUrl"))
    );
    let mut d = draft("https://a.example/", "${tok}");
    d.settings.timeout_secs = 0;
    assert_eq!(
        code_and_key(prepare_in(&w, &w.home_request, &d, None)),
        ("invalid_input", Some("errors.config.requestTimeout"))
    );
    let mut d = draft("https://a.example/", "${tok}");
    d.query = vec![Row {
        name: "${tok}".into(),
        value: String::new(),
        enabled: true,
    }];
    assert_eq!(
        code_and_key(prepare_in(&w, &w.home_request, &d, None)),
        ("invalid_input", Some("errors.config.secretInPlainField"))
    );
    let mut missing_in_env = draft("https://${nope}/", "${etok}");
    missing_in_env.auth = RequestAuth::None;
    let e = prepare_in(&w, &w.request, &missing_in_env, Some(&w.env))
        .err()
        .unwrap();
    assert_eq!(e.key, Some("errors.http.missingVariables"));
    assert_eq!(e.params["env"], "Staging");
    assert_eq!(e.params["count"], 1);
}

#[tokio::test]
async fn sends_under_the_environment_and_refuses_a_second_send_with_the_same_id() {
    let w = world();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await;
        }
    });
    let http = HttpState::default();
    let mut d = draft(&format!("http://${{host}}:{port}/"), "");
    d.auth = RequestAuth::None;
    let result = send(
        &w.store,
        &w.secrets,
        &http,
        &no_ssh(),
        &w.request,
        &d,
        Some(&w.env),
        "s1",
    )
    .await
    .unwrap();
    assert_eq!(result.status, 204);
    assert_eq!(result.environment.unwrap().name, "Staging");
    assert!(http.responses.get(&result.response_id).is_some());

    let _running = http.sends.begin("s2").unwrap();
    let e = send(
        &w.store,
        &w.secrets,
        &http,
        &no_ssh(),
        &w.request,
        &d,
        Some(&w.env),
        "s2",
    )
    .await
    .unwrap_err();
    assert_eq!(
        (e.code, e.key),
        ("conflict", Some("errors.http.sendRunning"))
    );

    let _more: Vec<_> = (0..crate::http::MAX_SENDS - 1)
        .map(|i| http.sends.begin(&format!("busy{i}")).unwrap())
        .collect();
    let e = send(
        &w.store,
        &w.secrets,
        &http,
        &no_ssh(),
        &w.request,
        &d,
        Some(&w.env),
        "s3",
    )
    .await
    .unwrap_err();
    assert_eq!(
        (e.code, e.key),
        ("conflict", Some("errors.http.tooManySends"))
    );
    assert_eq!(e.params["max"], 8);
}

async fn serve_once(response: &'static [u8]) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(response).await;
        }
    });
    port
}

#[tokio::test]
async fn saves_the_kept_body_outside_the_app_home_only() {
    let w = world();
    let port = serve_once(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
    )
    .await;
    let http = HttpState::default();
    let mut d = draft(&format!("http://127.0.0.1:{port}/x"), "");
    d.auth = RequestAuth::None;
    let result = send(
        &w.store,
        &w.secrets,
        &http,
        &no_ssh(),
        &w.home_request,
        &d,
        None,
        "s",
    )
    .await
    .unwrap();
    assert_eq!(result.status, 200);
    assert!(body_file_name(&http, &result.response_id).is_some());

    let out = tempfile::tempdir().unwrap();
    let name = save_body(
        &http,
        w.store.dir(),
        &result.response_id,
        out.path().join("body.txt"),
    )
    .unwrap();
    assert_eq!(name, "body.txt");
    assert_eq!(
        std::fs::read_to_string(out.path().join("body.txt")).unwrap(),
        "hello"
    );

    let e = save_body(
        &http,
        w.store.dir(),
        &result.response_id,
        w.store.dir().join("body.txt"),
    )
    .unwrap_err();
    assert_eq!(e.key, Some("errors.dataTransfer.insideHome"));
    let e = save_body(&http, w.store.dir(), &result.response_id, out.path().into()).unwrap_err();
    assert_eq!(e.key, Some("errors.dataTransfer.folderNamed"));
    let e = save_body(
        &http,
        w.store.dir(),
        &result.response_id,
        out.path().join("missing").join("b.txt"),
    )
    .unwrap_err();
    assert_eq!(e.key, Some("errors.dataTransfer.folderMissing"));

    drop_response(&http, &result.response_id);
    let e = save_body(
        &http,
        w.store.dir(),
        &result.response_id,
        out.path().join("again.txt"),
    )
    .unwrap_err();
    assert_eq!(
        (e.code, e.key),
        ("not_found", Some("errors.http.responseGone"))
    );
}

#[tokio::test]
async fn a_cancelled_send_stops_with_cancelled() {
    let w = world();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        // Accepts and never answers.
        let mut held = Vec::new();
        while let Ok((s, _)) = listener.accept().await {
            held.push(s);
        }
    });
    let http = std::sync::Arc::new(HttpState::default());
    let mut d = draft(&format!("http://127.0.0.1:{port}/"), "");
    d.auth = RequestAuth::None;
    let (store, secrets, request) = (w.store, w.secrets.clone(), w.home_request.clone());
    let running = {
        let http = http.clone();
        tokio::spawn(async move {
            send(
                &store,
                &secrets,
                &http,
                &no_ssh(),
                &request,
                &d,
                None,
                "slow",
            )
            .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    cancel(&http, "slow");
    let e = running.await.unwrap().unwrap_err();
    assert_eq!(e.code, "cancelled");
}

fn host_input(name: &str) -> crate::config::HostInput {
    crate::config::HostInput {
        name: name.into(),
        hostname: "127.0.0.1".into(),
        port: "22".into(),
        username: "me".into(),
        auth: crate::config::model::AuthMethod::Agent,
        jump_host_id: None,
    }
}

/// A project host `web` whose connection under the environment is open on an in-process SSH
/// server, and a plain HTTP server on 127.0.0.1 answering 204.
struct Via {
    w: World,
    host: String,
    server: crate::ssh::test_server::TestServer,
    connected: crate::ssh::test_server::Connected,
    http_port: u16,
}

async fn via_world() -> Via {
    let w = world();
    let cfg = w.store.snapshot().unwrap();
    let project = cfg.request(&w.request).unwrap().project_id.clone().unwrap();
    let host = w
        .store
        .create_host(Some(&project), None, &host_input("web"))
        .unwrap()
        .id;
    let server = crate::ssh::test_server::start_server(41).await;
    let connected = crate::ssh::test_server::manager_for(
        &server,
        &crate::ssh::connection_id(&host, Some(&w.env)),
    );
    connected.connect().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await;
        }
    });
    Via {
        w,
        host,
        server,
        connected,
        http_port,
    }
}

impl Via {
    async fn send(&self, d: &RequestDefinition, env: Option<&str>) -> Res<HttpResult> {
        let http = HttpState::default();
        send(
            &self.w.store,
            &self.w.secrets,
            &http,
            &self.connected.manager,
            &self.w.request,
            d,
            env,
            "via",
        )
        .await
    }

    fn draft(&self, port: u16) -> RequestDefinition {
        let mut d = draft(&format!("http://${{host}}:{port}/"), "");
        d.auth = RequestAuth::None;
        d.via_host_id = Some(self.host.clone());
        d
    }
}

#[tokio::test]
async fn sends_through_the_hosts_connection_under_the_environment() {
    let v = via_world().await;
    let r = v.send(&v.draft(v.http_port), Some(&v.w.env)).await.unwrap();
    assert_eq!(r.status, 204);
    let via = r.via.unwrap();
    assert_eq!(
        (via.id.as_str(), via.name.as_str()),
        (v.host.as_str(), "web")
    );
    assert_eq!(r.environment.unwrap().name, "Staging");
    assert_eq!(
        v.server.forwards(),
        vec![format!("127.0.0.1:{}", v.http_port)]
    );
}

#[tokio::test]
async fn a_host_connected_under_another_environment_is_not_connected() {
    let v = via_world().await;
    let mut d = v.draft(v.http_port);
    d.url = format!("http://127.0.0.1:{}/", v.http_port);
    let e = v.send(&d, None).await.unwrap_err();
    assert_eq!(
        (e.code, e.key),
        ("not_connected", Some("errors.http.viaNotConnected"))
    );
    assert_eq!(e.params["host"], "web");
    assert!(v.server.forwards().is_empty());
}

#[tokio::test]
async fn a_server_that_refuses_forwarding_gives_a_clear_error() {
    let v = via_world().await;
    v.server
        .refuse_forwarding(Some(russh::ChannelOpenFailure::AdministrativelyProhibited));
    let e = v
        .send(&v.draft(v.http_port), Some(&v.w.env))
        .await
        .unwrap_err();
    assert_eq!((e.code, e.key), ("via", Some("errors.http.via.prohibited")));
    assert_eq!(e.params["via"], "web");
}

#[tokio::test]
async fn a_target_the_server_cannot_reach_names_both_ends() {
    let v = via_world().await;
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let e = v.send(&v.draft(closed), Some(&v.w.env)).await.unwrap_err();
    assert_eq!(
        (e.code, e.key),
        ("via", Some("errors.http.via.unreachable"))
    );
    assert_eq!(e.params["host"], format!("127.0.0.1:{closed}"));
}

#[tokio::test]
async fn a_channel_on_a_connection_that_ended_is_not_opened() {
    let v = via_world().await;
    let id = crate::ssh::connection_id(&v.host, Some(&v.w.env));
    let session = v.connected.manager.session(&id).await.unwrap();
    v.connected.manager.disconnect(&id).await.unwrap();
    let channel = crate::http::SshChannel::new(session, "web".into(), id);
    let e = crate::http::Transport::connect(
        &channel,
        "127.0.0.1",
        v.http_port,
        std::time::Duration::from_secs(5),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(
        e,
        crate::http::HttpError::Via {
            kind: crate::http::ViaKind::Ended,
            host: format!("127.0.0.1:{}", v.http_port),
            via: "web".into(),
        }
    );
    assert!(v.server.forwards().is_empty());

    let e = v
        .send(&v.draft(v.http_port), Some(&v.w.env))
        .await
        .unwrap_err();
    assert_eq!(e.code, "not_connected");
}

#[test]
fn a_host_outside_the_requests_scope_is_refused_before_any_network_call() {
    let w = world();
    let home_host = w
        .store
        .create_host(None, None, &host_input("home"))
        .unwrap()
        .id;
    let mut d = draft("http://${host}/", "");
    d.auth = RequestAuth::None;
    d.via_host_id = Some(home_host.clone());
    assert_eq!(
        code_and_key(prepare_in(&w, &w.request, &d, Some(&w.env))),
        ("not_found", Some("errors.http.viaHostGone"))
    );
    d.via_host_id = Some("00000000-0000-4000-8000-00000000dead".into());
    assert_eq!(
        code_and_key(prepare_in(&w, &w.request, &d, Some(&w.env))),
        ("not_found", Some("errors.http.viaHostGone"))
    );
    d.via_host_id = Some(home_host);
    d.url = "http://127.0.0.1/".into();
    let ready = prepare_in(&w, &w.home_request, &d, None).unwrap();
    assert_eq!(ready.via.unwrap().name, "home");
}

/// Answers `GET /start` with a 302 to `location`, anything else with 204; counts connections.
async fn redirecting_server(
    location: String,
) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let response = if buf[..n].starts_with(b"GET /start ") {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_owned()
            };
            let _ = s.write_all(response.as_bytes()).await;
        }
    });
    (port, hits)
}

#[tokio::test]
async fn a_redirect_through_a_host_stays_on_the_requests_host_and_port() {
    let v = via_world().await;
    let (inside, inside_hits) = redirecting_server(String::new()).await;
    let (port, _) = redirecting_server(format!("http://127.0.0.1:{inside}/metadata")).await;
    let mut d = v.draft(port);
    d.url = format!("http://${{host}}:{port}/start");
    let r = v.send(&d, Some(&v.w.env)).await.unwrap();
    assert_eq!(r.status, 302);
    assert_eq!(
        r.redirect_held.as_deref(),
        Some(format!("127.0.0.1:{inside}").as_str())
    );
    assert!(r.redirects.is_empty());
    assert_eq!(inside_hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(v.server.forwards(), vec![format!("127.0.0.1:{port}")]);

    let (same, _) = redirecting_server("/next".into()).await;
    let mut d = v.draft(same);
    d.url = format!("http://${{host}}:{same}/start");
    let r = v.send(&d, Some(&v.w.env)).await.unwrap();
    assert_eq!((r.status, r.redirect_held), (204, None));
    assert_eq!(r.redirects.len(), 1);
}

#[tokio::test]
async fn a_dropped_stream_closes_its_channel() {
    let v = via_world().await;
    let id = crate::ssh::connection_id(&v.host, Some(&v.w.env));
    let session = v.connected.manager.session(&id).await.unwrap();
    let channel = crate::http::SshChannel::new(session, "web".into(), id);
    let io = crate::http::Transport::connect(
        &channel,
        "127.0.0.1",
        v.http_port,
        std::time::Duration::from_secs(5),
    )
    .await
    .unwrap_or_else(|_| panic!("the channel opens"));
    assert_eq!(v.server.closed_channels(), 0);
    drop(io);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while v.server.closed_channels() == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(v.server.closed_channels(), 1);
}

#[tokio::test]
async fn a_channel_confirmed_after_the_send_gave_up_is_closed() {
    let v = via_world().await;
    v.server
        .delay_forwarding(std::time::Duration::from_millis(600));
    let id = crate::ssh::connection_id(&v.host, Some(&v.w.env));
    let session = v.connected.manager.session(&id).await.unwrap();
    let channel = crate::http::SshChannel::new(session, "web".into(), id);
    let e = crate::http::Transport::connect(
        &channel,
        "127.0.0.1",
        v.http_port,
        std::time::Duration::from_millis(100),
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(
        e,
        crate::http::HttpError::Via {
            kind: crate::http::ViaKind::Other,
            ..
        }
    ));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while v.server.closed_channels() == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(v.server.closed_channels(), 1);
}

/// Answers each connection with `head` and `body`; `None` accepts and never answers.
async fn answering(response: Option<String>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut s, _)) = listener.accept().await {
            if let Some(text) = &response {
                let mut buf = [0u8; 8192];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(text.as_bytes()).await;
                let _ = s.shutdown().await;
            }
            held.push(s);
        }
    });
    port
}

struct Recorded {
    w: World,
    store: Arc<ConfigStore>,
    http: Arc<HttpState>,
    history: Arc<History>,
}

impl Recorded {
    fn new() -> Self {
        let w = world();
        w.secrets
            .set_var(
                &VarKey::global("tok").unwrap(),
                &SecretString::from("secret-variable-value".to_owned()),
            )
            .unwrap();
        let home = w._dir.path().to_path_buf();
        Self {
            store: Arc::new(ConfigStore::new(home.clone())),
            http: Arc::default(),
            history: Arc::new(History::new(&home, w.secrets.clone())),
            w,
        }
    }

    fn mode(&self, mode: HistoryMode) {
        self.store
            .update_settings(&crate::config::SettingsPatch {
                request_history: Some(mode),
                ..Default::default()
            })
            .unwrap();
    }

    async fn send(&self, d: &RequestDefinition) -> Sending {
        super::send(
            &self.store,
            &self.w.secrets,
            &self.http,
            &no_ssh(),
            &self.history,
            &self.w.home_request,
            d,
            None,
            "s",
        )
        .await
    }

    fn summaries(&self) -> Vec<crate::http::history::Summary> {
        let rows = self.history.list(&self.w.home_request).unwrap();
        rows.into_iter().map(|r| r.summary.unwrap()).collect()
    }
}

fn http_response(headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_that_reach_the_network_are_recorded_and_refusals_are_not() {
    use crate::http::history::{Failure, Outcome};
    let r = Recorded::new();
    let port = answering(Some(http_response("", "hello"))).await;
    let d = draft(&format!("http://127.0.0.1:{port}/a?b=1"), "${tok}");
    let sent = r.send(&d).await;
    assert_eq!(sent.result.unwrap().status, 200);
    assert_eq!(sent.recording.unwrap().await.unwrap(), Ok(()));

    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let refused = format!("http://{}/", closed.local_addr().unwrap());
    drop(closed);
    let sent = r.send(&draft(&refused, "${tok}")).await;
    assert_eq!(sent.result.unwrap_err().code, "network");
    assert_eq!(sent.recording.unwrap().await.unwrap(), Ok(()));

    let silent = answering(None).await;
    let mut slow = draft(&format!("http://127.0.0.1:{silent}/"), "${tok}");
    slow.settings.timeout_secs = 1;
    let sent = r.send(&slow).await;
    assert_eq!(sent.result.unwrap_err().code, "timeout");
    assert_eq!(sent.recording.unwrap().await.unwrap(), Ok(()));

    let http = r.http.clone();
    slow.settings.timeout_secs = 30;
    let (sent, ()) = tokio::join!(r.send(&slow), async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        cancel(&http, "s");
    });
    assert_eq!(sent.result.unwrap_err().code, "cancelled");
    assert_eq!(sent.recording.unwrap().await.unwrap(), Ok(()));

    for bad in ["https://${nowhere}/", "ftp://a.example/", ""] {
        let sent = r.send(&draft(bad, "${tok}")).await;
        assert!(sent.result.is_err() && sent.recording.is_none(), "{bad}");
    }

    let all = r.summaries();
    assert_eq!(all.len(), 4);
    assert_eq!(all[0].outcome, Outcome::Cancelled);
    assert!(all[0].duration_ms >= 100);
    assert_eq!(all[1].outcome, Outcome::Failed(Failure::Timeout(1)));
    assert!(matches!(
        all[2].outcome,
        Outcome::Failed(Failure::Network { .. })
    ));
    assert!(matches!(
        all[3].outcome,
        Outcome::Response { status: 200, .. }
    ));
    assert_eq!(all[3].url, format!("http://127.0.0.1:{port}/a?b=1"));
    assert_eq!(all[3].body_bytes, Some(5));
}

#[tokio::test(flavor = "multi_thread")]
async fn no_secret_password_cookie_or_url_is_in_the_files_of_the_history() {
    let r = Recorded::new();
    r.mode(HistoryMode::WithBodies);
    let port = answering(Some(http_response(
        "Content-Type: text/plain\r\nSet-Cookie: sid=cookie-from-server\r\n",
        "you sent secret-variable-value",
    )))
    .await;
    let mut d = draft(
        &format!("http://127.0.0.1:{port}/a-path-of-the-url"),
        "${tok}",
    );
    d.method = crate::config::model::HttpMethod::Post;
    d.body = crate::config::model::RequestBody::Json {
        text: r#"{"password":"typed-in-the-body"}"#.into(),
    };
    let sent = r.send(&d).await;
    assert_eq!(sent.recording.unwrap().await.unwrap(), Ok(()));
    let id = r.history.list(&r.w.home_request).unwrap()[0].id.clone();
    let detail = r.history.detail(&id).unwrap();
    assert_eq!(detail.definition, d);
    // Inside the sealed entry too: known secrets and the cookie are masked.
    let text = serde_json::to_string(&detail).unwrap();
    assert!(text.contains("you sent ••••••"), "{text}");
    for masked in ["secret-variable-value", "cookie-from-server"] {
        assert!(!text.contains(masked), "{masked}");
    }
    let mut found = 0;
    for file in std::fs::read_dir(r.w._dir.path()).unwrap() {
        let file = file.unwrap();
        if !file.file_name().to_string_lossy().starts_with("history") {
            continue;
        }
        found += 1;
        let bytes = std::fs::read(file.path()).unwrap();
        for needle in [
            "secret-variable-value",
            "typed-in-the-body",
            "cookie-from-server",
            "127.0.0.1",
            "a-path-of-the-url",
            "you sent",
        ] {
            let hit = bytes.windows(needle.len()).any(|w| w == needle.as_bytes());
            assert!(!hit, "{needle} in {:?}", file.file_name());
        }
    }
    assert_eq!(found, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_history_that_cannot_be_written_neither_delays_nor_fails_a_send() {
    let r = Recorded::new();
    let port = answering(Some(http_response("", "hello"))).await;
    let d = draft(&format!("http://127.0.0.1:{port}/"), "${tok}");
    r.send(&d).await.recording.unwrap().await.unwrap().unwrap();
    let file = r.w._dir.path().join(crate::http::history::FILE_NAME);
    let holder = rusqlite::Connection::open(file).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let started = std::time::Instant::now();
    let sent = r.send(&d).await;
    assert_eq!(sent.result.unwrap().status, 200);
    assert!(started.elapsed() < std::time::Duration::from_millis(1500));
    assert_eq!(
        sent.recording.unwrap().await.unwrap(),
        Err(crate::http::history::HistoryError::Busy)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn off_records_nothing_and_a_broken_settings_file_counts_as_off() {
    let r = Recorded::new();
    let port = answering(Some(http_response("", "hello"))).await;
    let d = draft(&format!("http://127.0.0.1:{port}/"), "${tok}");
    r.mode(HistoryMode::Off);
    assert!(r.send(&d).await.recording.is_none());
    std::fs::write(r.w._dir.path().join("settings.toml"), "request_history = ").unwrap();
    assert!(r.send(&d).await.recording.is_none());
    assert!(r.summaries().is_empty());
}
