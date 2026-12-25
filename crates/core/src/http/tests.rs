use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::rustls;

use super::error::{NetworkKind, TlsKind, UrlProblem};
use super::redact::MASK;
use super::transport::Tcp;
use super::*;
use crate::config::model::{
    ApiKeyPlace, HttpMethod, RequestAuth, RequestBody, RequestDefinition, RequestSettings, Row,
};
use crate::config::{Variable, VariableKind};
use crate::vars::{Layers, Level, SecretRef, resolve_request};

#[derive(Debug, Clone, Default)]
struct Seen {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The request as received, for echo responses.
    fn raw(&self) -> String {
        let mut out = format!("{} {}\n", self.method, self.target);
        for (n, v) in &self.headers {
            out.push_str(&format!("{n}: {v}\n"));
        }
        out.push('\n');
        out.push_str(&String::from_utf8_lossy(&self.body));
        out
    }
}

type Handler = Arc<dyn Fn(&Seen) -> Vec<u8> + Send + Sync>;

struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (n, v) in headers {
        out.push_str(&format!("{n}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

fn echo() -> Handler {
    Arc::new(|s: &Seen| {
        response(
            "200 OK",
            &[("Content-Type", "text/plain")],
            s.raw().as_bytes(),
        )
    })
}

async fn handle<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    handler: Handler,
    seen: Arc<Mutex<Vec<Seen>>>,
) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let mut s = Seen {
        method: parts.next().unwrap_or_default().to_owned(),
        target: parts.next().unwrap_or_default().to_owned(),
        ..Seen::default()
    };
    loop {
        line.clear();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((n, v)) = l.split_once(':') {
            s.headers.push((n.trim().to_owned(), v.trim().to_owned()));
        }
    }
    let len: usize = s
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    if reader.read_exact(&mut body).await.is_err() {
        return;
    }
    s.body = body;
    let out = handler(&s);
    seen.lock().unwrap().push(s);
    let mut stream = reader.into_inner();
    let _ = stream.write_all(&out).await;
    let _ = stream.shutdown().await;
}

async fn serve(handler: Handler) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(handle(stream, handler.clone(), log.clone()));
        }
    });
    Server { port, seen }
}

/// Accepts connections and never answers.
async fn silent() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            open.push(stream);
        }
    });
    port
}

fn row(name: &str, value: &str) -> Row {
    Row {
        name: name.into(),
        value: value.into(),
        enabled: true,
    }
}

fn get(url: &str) -> RequestDefinition {
    RequestDefinition {
        via_host_id: None,
        url: url.into(),
        ..RequestDefinition::default()
    }
}

fn secret_var(name: &str) -> Variable {
    Variable {
        name: name.into(),
        kind: VariableKind::Secret,
        value: None,
    }
}

const SECRETS: [(&str, &str); 4] = [
    ("api_key", "k3y-v4lue/x+y z"),
    ("token", "t0ken-value-123"),
    ("password", "hunter2hunter2"),
    ("short", "abc"),
];

fn vars() -> Vec<Variable> {
    SECRETS.iter().map(|(n, _)| secret_var(n)).collect()
}

fn values() -> SecretValues {
    let mut v = SecretValues::default();
    for (n, s) in SECRETS {
        v.0.insert(
            SecretRef {
                level: Level::Global,
                name: n.into(),
            },
            SecretString::from(s.to_owned()),
        );
    }
    v
}

fn resolve(d: &RequestDefinition) -> ResolvedRequest {
    let globals = vars();
    let layers = Layers {
        global: &globals,
        project: None,
        environment: None,
    };
    resolve_request(d, layers).unwrap()
}

async fn send_with(client: &Client, d: &RequestDefinition) -> Result<HttpResult, HttpError> {
    let responses = Responses::default();
    let (_tx, mut rx) = tokio::sync::oneshot::channel();
    run(client, &resolve(d), &values(), &responses, &mut rx).await
}

async fn send(d: &RequestDefinition) -> Result<HttpResult, HttpError> {
    send_with(&Client::tcp(), d).await
}

fn assert_no_secret(result: &HttpResult) {
    let json = serde_json::to_string(result).unwrap();
    for (name, value) in SECRETS {
        if value.len() >= redact::MIN_SEARCHED_CHARS {
            assert!(!json.contains(value), "{name} leaked: {json}");
        }
    }
    let b64 = data_encoding::BASE64.encode(b"me:hunter2hunter2");
    assert!(!json.contains(&b64), "basic pair leaked");
}

fn text(result: &HttpResult) -> &str {
    match &result.body {
        body::BodyView::Text { text, .. } => text,
        other => panic!("text expected, got {other:?}"),
    }
}

#[tokio::test]
async fn sends_secrets_where_placed_and_masks_them_everywhere() {
    let server = serve(echo()).await;
    let d = RequestDefinition {
        via_host_id: None,
        method: HttpMethod::Post,
        url: server.url("/echo"),
        query: vec![row("key", "${api_key}"), row("plain", "a b")],
        headers: vec![row("X-Token", "pre-${token}"), row("X-Plain", "visible")],
        body: RequestBody::Json {
            text: r#"{"key":"${api_key}","pin":"${short}"}"#.into(),
        },
        auth: RequestAuth::Basic {
            username: "me".into(),
            password: Some("${password}".into()),
        },
        settings: RequestSettings::default(),
    };
    let result = send(&d).await.unwrap();
    let seen = &server.seen()[0];

    assert_eq!(seen.method, "POST");
    assert_eq!(
        seen.target, "/echo?key=k3y-v4lue%2Fx%2By%20z&plain=a%20b",
        "a space is %20 in a query"
    );
    assert_eq!(seen.header("x-token"), Some("pre-t0ken-value-123"));
    let b64 = data_encoding::BASE64.encode(b"me:hunter2hunter2");
    assert_eq!(
        seen.header("authorization"),
        Some(format!("Basic {b64}").as_str())
    );
    assert_eq!(seen.header("content-type"), Some("application/json"));
    assert_eq!(seen.header("accept"), Some("*/*"));
    assert_eq!(seen.header("accept-encoding"), Some("gzip, deflate"));
    assert_eq!(seen.header("user-agent"), Some(USER_AGENT));
    assert_eq!(
        seen.header("host"),
        Some(format!("127.0.0.1:{}", server.port).as_str())
    );
    assert_eq!(
        String::from_utf8_lossy(&seen.body),
        r#"{"key":"k3y-v4lue/x+y z","pin":"abc"}"#
    );

    assert_eq!(result.status, 200);
    assert_eq!(result.reason, "OK");
    assert_eq!(result.http_version, "HTTP/1.1");
    assert_no_secret(&result);
    let echoed = text(&result);
    assert!(echoed.contains(&format!("pre-{MASK}")), "{echoed}");
    assert!(echoed.contains(&format!("Basic {MASK}")), "{echoed}");
    assert!(echoed.contains(&format!("key={MASK}&plain")), "{echoed}");
    // Under four characters: masked in `sent`, not searched in the response.
    assert!(echoed.contains(r#""pin":"abc""#), "{echoed}");
    for name in ["api_key", "token", "password"] {
        assert!(result.redacted_names.contains(&name.to_owned()), "{name}");
    }
    assert!(!result.redacted_names.contains(&"short".to_owned()));

    let sent = &result.sent;
    assert_eq!(
        sent.url,
        format!("{}?key={MASK}&plain=a%20b", server.url("/echo"))
    );
    assert_eq!(
        sent.body_preview.as_deref(),
        Some(format!(r#"{{"key":"{MASK}","pin":"{MASK}"}}"#).as_str())
    );
    let names: Vec<(&str, bool)> = sent
        .headers
        .iter()
        .map(|h| (h.name.as_str(), h.automatic))
        .collect();
    assert_eq!(
        names,
        vec![
            ("host", true),
            ("user-agent", true),
            ("accept", true),
            ("accept-encoding", true),
            ("authorization", true),
            ("content-type", true),
            ("content-length", true),
            ("x-token", false),
            ("x-plain", false),
        ]
    );
    let value = |n: &str| {
        sent.headers
            .iter()
            .find(|h| h.name == n)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(value("authorization"), format!("Basic {MASK}"));
    assert_eq!(value("x-token"), format!("pre-{MASK}"));
    let places: Vec<(&str, build::Where)> = sent
        .secrets
        .iter()
        .map(|s| (s.name.as_str(), s.place))
        .collect();
    assert_eq!(
        places,
        vec![
            ("api_key", build::Where::Query),
            ("token", build::Where::Header),
            ("api_key", build::Where::Body),
            ("short", build::Where::Body),
            ("password", build::Where::Auth),
        ]
    );
    assert!(result.sizes.headers > 0);
    assert_eq!(result.sizes.body, result.sizes.received);
}

#[tokio::test]
async fn a_user_header_replaces_the_automatic_one() {
    let server = serve(echo()).await;
    let mut d = get(&server.url("/"));
    d.headers = vec![
        row("Accept", "application/json"),
        row("user-agent", "custom"),
        row("", ""),
    ];
    let result = send(&d).await.unwrap();
    let seen = &server.seen()[0];
    assert_eq!(seen.header("accept"), Some("application/json"));
    assert_eq!(seen.header("user-agent"), Some("custom"));
    let accept: Vec<_> = result
        .sent
        .headers
        .iter()
        .filter(|h| h.name == "accept")
        .collect();
    assert_eq!(accept.len(), 1);
    assert!(!accept[0].automatic);

    d.headers = vec![row("Content-Length", "3")];
    let err = send(&d).await.unwrap_err();
    assert_eq!(err.code(), "invalid_input");
    d.headers = vec![row("bad name", "x")];
    assert_eq!(send(&d).await.unwrap_err().code(), "invalid_input");
}

#[tokio::test]
async fn response_headers_and_url_encoded_echoes_are_masked() {
    let server = serve(Arc::new(|s: &Seen| {
        let echoed = s.target.clone();
        response(
            "200 OK",
            &[("X-Echo", &echoed), ("Content-Type", "application/json")],
            format!(r#"{{"lower":"{}"}}"#, echoed.to_lowercase()).as_bytes(),
        )
    }))
    .await;
    let mut d = get(&server.url("/q"));
    d.query = vec![row("k", "${api_key}")];
    let result = send(&d).await.unwrap();
    let header = result
        .headers
        .iter()
        .find(|(n, _)| n == "x-echo")
        .map(|(_, v)| v.clone())
        .unwrap();
    assert_eq!(header, format!("/q?k={MASK}"));
    assert!(
        text(&result).contains(&format!("k={MASK}")),
        "{}",
        text(&result)
    );
    assert_eq!(result.redacted_names, vec!["api_key".to_owned()]);
    assert_no_secret(&result);
}

fn redirect(status: &'static str, to: String) -> Handler {
    Arc::new(move |_: &Seen| response(status, &[("Location", &to)], b""))
}

#[tokio::test]
async fn a_redirect_to_another_origin_drops_credentials_and_secret_headers() {
    let target = serve(echo()).await;
    let start = serve(redirect("302 Found", target.url("/next?x=1"))).await;
    let mut d = get(&start.url("/start"));
    d.headers = vec![
        row("X-Secret", "${token}"),
        row("Cookie", "session=1"),
        row("X-Plain", "kept"),
    ];
    d.auth = RequestAuth::Bearer {
        token: Some("${api_key}".into()),
    };
    let result = send(&d).await.unwrap();
    let first = &start.seen()[0];
    assert_eq!(
        first.header("authorization"),
        Some("Bearer k3y-v4lue/x+y z")
    );
    let second = &target.seen()[0];
    assert_eq!(second.target, "/next?x=1");
    assert_eq!(second.header("authorization"), None);
    assert_eq!(second.header("x-secret"), None);
    assert_eq!(second.header("cookie"), None);
    assert_eq!(second.header("x-plain"), Some("kept"));
    assert_eq!(
        second.header("host"),
        Some(format!("127.0.0.1:{}", target.port).as_str())
    );
    assert_eq!(result.dropped_auth_hosts, vec!["127.0.0.1".to_owned()]);
    assert_eq!(
        result.redirects,
        vec![Redirect {
            status: 302,
            url: target.url("/next?x=1"),
        }]
    );
    assert_eq!(result.status, 200);
}

#[tokio::test]
async fn a_same_origin_redirect_keeps_credentials() {
    let server = serve(Arc::new(|s: &Seen| {
        if s.target == "/a" {
            response("301 Moved Permanently", &[("Location", "/b")], b"")
        } else {
            echo()(s)
        }
    }))
    .await;
    let mut d = get(&server.url("/a"));
    d.auth = RequestAuth::Bearer {
        token: Some("${token}".into()),
    };
    let result = send(&d).await.unwrap();
    let seen = server.seen();
    assert_eq!(seen[1].target, "/b");
    assert_eq!(
        seen[1].header("authorization"),
        Some("Bearer t0ken-value-123")
    );
    assert!(result.dropped_auth_hosts.is_empty());
    assert_no_secret(&result);
}

#[tokio::test]
async fn see_other_switches_to_get_and_307_keeps_the_body() {
    for (status, method, body) in [
        ("303 See Other", "GET", ""),
        ("302 Found", "GET", ""),
        ("307 Temporary Redirect", "POST", "payload"),
        ("308 Permanent Redirect", "POST", "payload"),
    ] {
        let target = serve(echo()).await;
        let start = serve(redirect(status, target.url("/after"))).await;
        let mut d = get(&start.url("/form"));
        d.method = HttpMethod::Post;
        d.body = RequestBody::Raw {
            text: "payload".into(),
            content_type: String::new(),
        };
        send(&d).await.unwrap();
        assert_eq!(start.seen()[0].header("content-type"), Some("text/plain"));
        let after = &target.seen()[0];
        assert_eq!(after.method, method, "{status}");
        assert_eq!(String::from_utf8_lossy(&after.body), body, "{status}");
        if method == "GET" {
            assert_eq!(after.header("content-type"), None, "{status}");
            assert_eq!(after.header("content-length"), None, "{status}");
        }
    }
}

#[tokio::test]
async fn a_307_to_another_origin_never_replays_a_secret_body() {
    let target = serve(echo()).await;
    let start = serve(redirect("307 Temporary Redirect", target.url("/x"))).await;
    let mut d = get(&start.url("/"));
    d.method = HttpMethod::Post;
    d.body = RequestBody::Json {
        text: r#"{"k":"${api_key}"}"#.into(),
    };
    let result = send(&d).await.unwrap();
    assert_eq!(result.status, 307);
    assert!(target.seen().is_empty());
}

#[tokio::test]
async fn stops_after_ten_redirects_or_when_not_following() {
    let server = serve(Arc::new(|_: &Seen| {
        response("302 Found", &[("Location", "/again")], b"")
    }))
    .await;
    let mut d = get(&server.url("/"));
    assert_eq!(send(&d).await.unwrap_err(), HttpError::TooManyRedirects);
    assert_eq!(server.seen().len(), MAX_REDIRECTS + 1);

    d.settings.follow_redirects = false;
    let result = send(&d).await.unwrap();
    assert_eq!(result.status, 302);
    assert!(result.redirects.is_empty());
}

#[tokio::test]
async fn decodes_gzip_and_tells_binary_apart() {
    let data = b"compressed text ".repeat(200);
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(&data).unwrap();
    let gz = e.finish().unwrap();
    let body = gz.clone();
    let server = serve(Arc::new(move |s: &Seen| {
        if s.target == "/png" {
            response("200 OK", &[("Content-Type", "image/png")], b"\x89PNG\r\n")
        } else {
            response(
                "200 OK",
                &[("Content-Type", "text/plain"), ("Content-Encoding", "gzip")],
                &body,
            )
        }
    }))
    .await;
    let result = send(&get(&server.url("/gz"))).await.unwrap();
    assert_eq!(text(&result).as_bytes(), &data[..]);
    assert_eq!(result.sizes.body, data.len() as u64);
    assert_eq!(result.sizes.received, gz.len() as u64);

    let result = send(&get(&server.url("/png"))).await.unwrap();
    assert!(matches!(
        result.body,
        body::BodyView::Binary { total_bytes: 6, .. }
    ));
}

#[tokio::test]
async fn reading_stops_at_the_keep_cap() {
    let server = serve(Arc::new(|_: &Seen| {
        response("200 OK", &[("Content-Type", "text/plain")], &[b'a'; 10_000])
    }))
    .await;
    let client = Client::tcp();
    let prepared = build::prepare(&resolve(&get(&server.url("/"))), &values(), USER_AGENT).unwrap();
    let exchange = client
        .send(prepared.outgoing, true, Duration::from_secs(5), 1000)
        .await
        .unwrap();
    assert_eq!(exchange.body.bytes.len(), 1000);
    assert!(exchange.body.stopped_at_cap);
}

#[tokio::test]
async fn keeps_the_body_for_saving_with_a_name_from_the_url() {
    let server = serve(Arc::new(|_: &Seen| {
        response(
            "200 OK",
            &[("Content-Type", "application/json")],
            b"{\"a\":1}",
        )
    }))
    .await;
    let responses = Responses::default();
    let (_tx, mut rx) = tokio::sync::oneshot::channel();
    let result = run(
        &Client::tcp(),
        &resolve(&get(&server.url("/v1/users"))),
        &values(),
        &responses,
        &mut rx,
    )
    .await
    .unwrap();
    let kept = responses.get(&result.response_id).unwrap();
    assert_eq!(&*kept.bytes, b"{\"a\":1}");
    assert_eq!(kept.file_name, "users.json");
}

#[tokio::test]
async fn header_names_the_content_type_and_the_save_name_are_masked() {
    let server = serve(Arc::new(|s: &Seen| {
        if s.target == "/start" {
            return response("302 Found", &[("Location", "/files/t0ken-value-123")], b"");
        }
        response(
            "200 OK",
            &[
                ("X-t0ken-value-123", "1"),
                ("Content-Type", "text/plain; tag=t0ken-value-123"),
            ],
            b"hello",
        )
    }))
    .await;
    let mut d = get(&server.url("/start"));
    d.headers = vec![row("X-Token", "${token}")];
    let responses = Responses::default();
    let (_tx, mut rx) = tokio::sync::oneshot::channel();
    let result = run(&Client::tcp(), &resolve(&d), &values(), &responses, &mut rx)
        .await
        .unwrap();
    assert!(
        result
            .headers
            .iter()
            .any(|(n, _)| *n == format!("x-{MASK}"))
    );
    match &result.body {
        body::BodyView::Text { content_type, .. } => {
            assert_eq!(
                content_type.as_deref(),
                Some(format!("text/plain; tag={MASK}").as_str())
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        result.redirects[0].url,
        server.url(&format!("/files/{MASK}"))
    );
    assert_eq!(result.redacted_names, vec!["token".to_owned()]);
    assert_eq!(
        responses.get(&result.response_id).unwrap().file_name,
        "response.txt"
    );
    assert_no_secret(&result);
}

#[tokio::test]
async fn a_location_whose_secret_the_url_rewrites_hides_the_whole_redirect() {
    let server = serve(Arc::new(|s: &Seen| {
        if s.target == "/start" {
            return response(
                "302 Found",
                &[("Location", "/a/t0ken-value-123/../done")],
                b"",
            );
        }
        response("204 No Content", &[], b"")
    }))
    .await;
    let mut d = get(&server.url("/start"));
    d.headers = vec![row("X-Token", "${token}")];
    let result = send(&d).await.unwrap();
    assert_eq!(server.seen()[1].target, "/a/done");
    assert_eq!(
        result.redirects,
        vec![Redirect {
            status: 302,
            url: MASK.to_owned(),
        }]
    );
    assert_eq!(result.redacted_names, vec!["token".to_owned()]);
}

#[tokio::test]
async fn hosts_named_by_a_redirect_are_masked() {
    let target = serve(echo()).await;
    let start = serve(redirect(
        "302 Found",
        format!("http://t0ken-value-123:{}/", target.port),
    ))
    .await;
    let mut d = get(&start.url("/"));
    d.headers = vec![row("X-Token", "${token}")];
    let client = Client::new(Arc::new(Loopback));
    let result = send_with(&client, &d).await.unwrap();
    assert_eq!(result.dropped_auth_hosts, vec![MASK.to_owned()]);
    assert_no_secret(&result);

    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let start = serve(redirect(
        "302 Found",
        format!("http://t0ken-value-123:{port}/"),
    ))
    .await;
    let err = send_with(&client, &{
        let mut d = get(&start.url("/"));
        d.headers = vec![row("X-Token", "${token}")];
        d
    })
    .await
    .unwrap_err();
    assert_eq!(
        err,
        HttpError::Network {
            kind: NetworkKind::Refused,
            host: MASK.to_owned(),
        }
    );
}

#[tokio::test]
async fn a_body_that_arrives_after_shutdown_is_not_kept() {
    let server = serve(Arc::new(|_: &Seen| {
        response("200 OK", &[("Content-Type", "text/plain")], b"late")
    }))
    .await;
    let state = HttpState::default();
    let (_tx, mut rx) = tokio::sync::oneshot::channel();
    let resolved = resolve(&get(&server.url("/")));
    let secrets = values();
    let send = run(
        &state.client,
        &resolved,
        &secrets,
        &state.responses,
        &mut rx,
    );
    let mut send = std::pin::pin!(send);
    // Started (the epoch is read on the first poll), then the page goes away.
    assert!(futures_poll_once(send.as_mut()).await.is_none());
    state.shutdown();
    assert_eq!(send.await.unwrap_err(), HttpError::Cancelled);
    assert_eq!(state.responses.len(), 0);
}

async fn futures_poll_once<F: std::future::Future + Unpin>(f: F) -> Option<F::Output> {
    let mut f = f;
    std::future::poll_fn(|cx| {
        std::task::Poll::Ready(match std::pin::Pin::new(&mut f).poll(cx) {
            std::task::Poll::Ready(v) => Some(v),
            std::task::Poll::Pending => None,
        })
    })
    .await
}

#[tokio::test]
async fn cancel_ends_the_send() {
    let port = silent().await;
    let responses = Responses::default();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let request = resolve(&get(&format!("http://127.0.0.1:{port}/")));
    let values = values();
    let client = Client::tcp();
    let send = run(&client, &request, &values, &responses, &mut rx);
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = tx.send(());
    };
    let (result, ()) = tokio::join!(send, cancel);
    assert_eq!(result.unwrap_err(), HttpError::Cancelled);
}

#[tokio::test]
async fn times_out_and_reports_refused_connections() {
    let port = silent().await;
    let mut d = get(&format!("http://127.0.0.1:{port}/"));
    d.settings.timeout_secs = 1;
    assert_eq!(send(&d).await.unwrap_err(), HttpError::Timeout(1));

    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let err = send(&get(&format!("http://127.0.0.1:{port}/")))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        HttpError::Network {
            kind: NetworkKind::Refused,
            host: format!("127.0.0.1:{port}"),
        }
    );
}

#[tokio::test]
async fn refuses_urls_it_cannot_send() {
    for (url, problem) in [
        ("ftp://example.com/", UrlProblem::Scheme),
        ("https://user:pw@example.com/", UrlProblem::Userinfo),
        ("not a url", UrlProblem::Scheme),
    ] {
        assert_eq!(
            send(&get(url)).await.unwrap_err(),
            HttpError::InvalidUrl(problem),
            "{url}"
        );
    }
}

struct Tls {
    port: u16,
    ca: rustls::pki_types::CertificateDer<'static>,
}

/// An HTTPS server for `localhost` whose certificate a test CA signed.
async fn tls_server() -> Tls {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Carapace test CA");
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let mut leaf_params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    let leaf = leaf_params
        .signed_by(&leaf_key, &Issuer::from_params(&ca_params, &ca_key))
        .unwrap();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into());
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![leaf.der().clone()], key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let seen = seen.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(stream).await {
                    handle(tls, echo(), seen).await;
                }
            });
        }
    });
    Tls {
        port,
        ca: ca.der().clone(),
    }
}

/// Only to localhost:port on IPv4, whatever `localhost` resolves to first.
struct Loopback;

impl transport::Transport for Loopback {
    fn connect<'a>(
        &'a self,
        host: &'a str,
        port: u16,
        budget: Duration,
    ) -> transport::Connecting<'a> {
        // Any name resolves to the loopback address; a failure still names the host asked for.
        Box::pin(async move {
            Tcp.connect("127.0.0.1", port, budget)
                .await
                .map_err(|e| match e {
                    HttpError::Network { kind, .. } => HttpError::Network {
                        kind,
                        host: format!("{host}:{port}"),
                    },
                    other => other,
                })
        })
    }
}

#[tokio::test]
async fn an_unknown_certificate_authority_is_untrusted() {
    let server = tls_server().await;
    let client = Client::new(Arc::new(Loopback));
    let err = send_with(
        &client,
        &get(&format!("https://localhost:{}/", server.port)),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        HttpError::Tls {
            kind: TlsKind::Untrusted,
            host: format!("localhost:{}", server.port),
        }
    );
    assert_eq!(err.code(), "tls");
}

#[tokio::test]
async fn a_trusted_certificate_connects_and_a_wrong_name_does_not() {
    let server = tls_server().await;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(server.ca.clone()).unwrap();
    let client = Client::with_roots(Arc::new(Loopback), roots.clone());
    let result = send_with(
        &client,
        &get(&format!("https://localhost:{}/hi", server.port)),
    )
    .await
    .unwrap();
    assert_eq!(result.status, 200);
    assert!(text(&result).starts_with("GET /hi"));

    let client = Client::with_roots(Arc::new(Loopback), roots);
    let err = send_with(
        &client,
        &get(&format!("https://127.0.0.1:{}/", server.port)),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            HttpError::Tls {
                kind: TlsKind::NameMismatch,
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn the_result_serializes_as_the_frontend_reads_it() {
    let r = HttpResult {
        response_id: "r".into(),
        status: 200,
        reason: "OK".into(),
        http_version: "HTTP/1.1".into(),
        duration_ms: 5,
        sizes: Sizes {
            headers: 1,
            body: 2,
            received: 3,
        },
        headers: vec![("a".into(), "b".into())],
        body: body::BodyView::Empty,
        redacted_names: vec![],
        sent: build::Sent {
            method: "GET".into(),
            url: "u".into(),
            headers: vec![],
            body_preview: None,
            secrets: vec![build::SecretUse {
                name: "k".into(),
                place: build::Where::Auth,
            }],
        },
        redirects: vec![],
        dropped_auth_hosts: vec![],
        redirect_held: None,
        environment: None,
        via: None,
    };
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["responseId"], "r");
    assert_eq!(v["httpVersion"], "HTTP/1.1");
    assert_eq!(v["durationMs"], 5);
    assert_eq!(v["headers"][0][1], "b");
    assert_eq!(v["body"]["kind"], "empty");
    assert_eq!(v["sent"]["bodyPreview"], serde_json::Value::Null);
    assert_eq!(v["sent"]["secrets"][0]["where"], "auth");
    assert_eq!(v["droppedAuthHosts"], serde_json::json!([]));
    let text = body::BodyView::Text {
        text: "t".into(),
        content_type: None,
        shown_bytes: 1,
        total_bytes: 1,
        truncated: false,
        stopped_at_cap: false,
    };
    let v = serde_json::to_value(text).unwrap();
    assert_eq!(v["shownBytes"], 1);
    assert_eq!(v["stoppedAtCap"], false);
}

fn api_key(place: ApiKeyPlace, name: &str) -> RequestAuth {
    RequestAuth::ApiKey {
        place,
        name: name.into(),
        value: Some("${api_key}".into()),
    }
}

#[tokio::test]
async fn an_api_key_in_a_header_is_sent_masked_and_dropped_on_another_origin() {
    let target = serve(echo()).await;
    let start = serve(redirect("302 Found", target.url("/next"))).await;
    let mut d = get(&start.url("/start"));
    d.auth = api_key(ApiKeyPlace::Header, "X-API-Key");
    let result = send(&d).await.unwrap();
    assert_eq!(start.seen()[0].header("x-api-key"), Some("k3y-v4lue/x+y z"));
    assert_eq!(target.seen()[0].header("x-api-key"), None);
    assert_eq!(result.dropped_auth_hosts, vec!["127.0.0.1".to_owned()]);

    let server = serve(echo()).await;
    d.url = server.url("/echo");
    let result = send(&d).await.unwrap();
    assert_no_secret(&result);
    let echoed = text(&result);
    assert!(echoed.contains(&format!("X-Api-Key: {MASK}")), "{echoed}");
    let sent = result
        .sent
        .headers
        .iter()
        .find(|h| h.name == "x-api-key")
        .unwrap();
    assert_eq!((sent.value.as_str(), sent.automatic), (MASK, true));
}

#[tokio::test]
async fn an_api_key_in_the_query_comes_after_the_rows_and_stays_masked() {
    let server = serve(echo()).await;
    let mut d = get(&server.url("/echo?a=1"));
    d.query = vec![row("q", "x y")];
    d.auth = api_key(ApiKeyPlace::Query, "api_key");
    let result = send(&d).await.unwrap();
    assert_eq!(
        server.seen()[0].target,
        "/echo?a=1&q=x%20y&api_key=k3y-v4lue%2Fx%2By%20z"
    );
    assert_no_secret(&result);
    assert_eq!(
        result.sent.url,
        server.url(&format!("/echo?a=1&q=x%20y&api_key={MASK}"))
    );
    assert!(
        !text(&result).contains("k3y-v4lue"),
        "the encoded value is masked too: {}",
        text(&result)
    );

    let target = serve(echo()).await;
    let start = serve(redirect("302 Found", target.url("/next"))).await;
    d.url = start.url("/start");
    send(&d).await.unwrap();
    assert_eq!(target.seen()[0].target, "/next");
}

#[tokio::test]
async fn an_enabled_row_takes_the_place_of_the_api_key() {
    let server = serve(echo()).await;
    let mut d = get(&server.url("/"));
    d.headers = vec![row("x-api-key", "typed")];
    d.auth = api_key(ApiKeyPlace::Header, "X-API-Key");
    send(&d).await.unwrap();
    d.headers[0].enabled = false;
    send(&d).await.unwrap();
    d.query = vec![row("api_key", "typed")];
    d.auth = api_key(ApiKeyPlace::Query, "api_key");
    send(&d).await.unwrap();
    let seen = server.seen();
    let keys = |s: &Seen| {
        s.headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case("x-api-key"))
            .map(|(_, v)| v.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&seen[0]), ["typed"]);
    assert_eq!(keys(&seen[1]), ["k3y-v4lue/x+y z"]);
    assert_eq!(seen[2].target, "/?api_key=typed");
}

#[tokio::test]
async fn an_api_key_replaces_an_automatic_header_of_its_name() {
    let server = serve(echo()).await;
    let mut d = get(&server.url("/"));
    d.auth = api_key(ApiKeyPlace::Header, "User-Agent");
    send(&d).await.unwrap();
    let agents: Vec<_> = server.seen()[0]
        .headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("user-agent"))
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(agents, ["k3y-v4lue/x+y z"]);
}

#[test]
fn an_api_key_needs_a_usable_name_and_a_value() {
    let globals = vars();
    let layers = Layers {
        global: &globals,
        project: None,
        environment: None,
    };
    let refused = |place, name: &str| {
        let mut d = get("http://a.example/");
        d.auth = api_key(place, name);
        resolve_request(&d, layers).is_err()
    };
    for name in [
        "Host",
        "content-length",
        "Transfer-Encoding",
        "",
        " ",
        "a b",
        "é",
    ] {
        assert!(refused(ApiKeyPlace::Header, name), "{name:?}");
    }
    assert!(refused(ApiKeyPlace::Query, " "));
    assert!(!refused(ApiKeyPlace::Query, "host"));
    assert!(refused(ApiKeyPlace::Header, "X-${token}"), "a secret name");

    let mut d = get("http://a.example/");
    d.auth = RequestAuth::ApiKey {
        place: ApiKeyPlace::Header,
        name: "X-API-Key".into(),
        value: None,
    };
    assert_eq!(resolve(&d).auth, crate::vars::ResolvedRequestAuth::None);
}

#[tokio::test]
async fn a_form_body_keeps_plus_for_a_space() {
    let server = serve(echo()).await;
    let mut d = get(&server.url("/"));
    d.method = HttpMethod::Post;
    d.query = vec![row("a b", "c+d")];
    d.body = RequestBody::Form {
        fields: vec![row("a b", "c d")],
    };
    send(&d).await.unwrap();
    let seen = &server.seen()[0];
    assert_eq!(seen.target, "/?a%20b=c%2Bd");
    assert_eq!(seen.body, b"a+b=c+d");
}
