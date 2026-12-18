use std::io;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::{Body, Buf, Frame, SizeHint};
use hyper::header::{self, HeaderName};
use hyper_util::rt::TokioIo;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{self, ClientConfig, pki_types::ServerName};
use url::Url;
use zeroize::Zeroizing;

use super::MAX_REDIRECTS;
use super::body::{Coding, Received, Sink};
use super::build::{OutHeader, Outgoing};
use super::error::{HttpError, NetworkKind, TlsKind, UrlProblem};
use super::target::{self, Endpoint};
use super::transport::{BoxIo, Tcp, Transport, network_kind};

/// A request body that wipes its bytes when hyper is done with it.
struct SecretBody(Option<ZBuf>);

struct ZBuf {
    data: Zeroizing<Vec<u8>>,
    pos: usize,
}

impl Buf for ZBuf {
    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    fn chunk(&self) -> &[u8] {
        &self.data[self.pos..]
    }

    fn advance(&mut self, n: usize) {
        self.pos += n;
    }
}

impl Body for SecretBody {
    type Data = ZBuf;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<ZBuf>, Self::Error>>> {
        Poll::Ready(self.0.take().map(|b| Ok(Frame::data(b))))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0.as_ref().map_or(0, |b| b.remaining() as u64))
    }
}

pub struct Head {
    pub status: u16,
    pub reason: String,
    pub version: &'static str,
    /// Names lowercased, values as received (lossy UTF-8).
    pub headers: Vec<(String, String)>,
    pub header_bytes: u64,
}

impl Head {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// A redirect followed: its status, the `Location` as the server sent it and the URL it
/// resolved to.
#[derive(Debug)]
pub struct Hop {
    pub status: u16,
    pub location: String,
    pub url: String,
}

pub struct Exchange {
    pub head: Head,
    pub body: Received,
    pub url: Url,
    /// Each redirect followed, unmasked.
    pub redirects: Vec<Hop>,
    pub dropped_hosts: Vec<String>,
    /// `host:port` of a redirect that was not followed because it left the request's host and
    /// port over a transport limited to them; the 3xx is the result. Unmasked.
    pub held: Option<String>,
}

pub struct Client {
    transport: Arc<dyn Transport>,
    tls: OnceLock<Result<Arc<ClientConfig>, rustls::Error>>,
}

fn platform_tls() -> Result<Arc<ClientConfig>, rustls::Error> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls_platform_verifier::Verifier::new(provider.clone())?;
    // `dangerous()` only names the API that plugs a verifier in: this one is the OS's.
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn tls_kind(e: &rustls::Error) -> TlsKind {
    use rustls::CertificateError as C;
    match e {
        rustls::Error::InvalidCertificate(c) => match c {
            C::UnknownIssuer | C::BadSignature | C::Revoked | C::UnknownRevocationStatus => {
                TlsKind::Untrusted
            }
            C::Expired
            | C::ExpiredContext { .. }
            | C::NotValidYet
            | C::NotValidYetContext { .. } => TlsKind::Expired,
            C::NotValidForName | C::NotValidForNameContext { .. } => TlsKind::NameMismatch,
            _ => TlsKind::Other,
        },
        rustls::Error::PeerIncompatible(_)
        | rustls::Error::AlertReceived(rustls::AlertDescription::ProtocolVersion) => {
            TlsKind::Version
        }
        _ => TlsKind::Other,
    }
}

fn hyper_error(e: &hyper::Error, host: &str) -> HttpError {
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        if let Some(io) = s.downcast_ref::<io::Error>() {
            return HttpError::Network {
                kind: network_kind(io),
                host: host.to_owned(),
            };
        }
        source = s.source();
    }
    if e.is_incomplete_message() {
        return HttpError::Network {
            kind: NetworkKind::Reset,
            host: host.to_owned(),
        };
    }
    HttpError::Protocol
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

const CREDENTIAL_HEADERS: [HeaderName; 3] = [
    header::AUTHORIZATION,
    header::COOKIE,
    header::PROXY_AUTHORIZATION,
];

const BODY_HEADERS: [HeaderName; 4] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONTENT_ENCODING,
    header::CONTENT_LANGUAGE,
];

impl Client {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            tls: OnceLock::new(),
        }
    }

    pub fn tcp() -> Self {
        Self::new(Arc::new(Tcp))
    }

    /// Trusts `roots` only, instead of the OS store. Test builds only: the app has no way to
    /// trust anything the OS does not.
    #[cfg(test)]
    pub fn with_roots(transport: Arc<dyn Transport>, roots: rustls::RootCertStore) -> Self {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let client = Self::new(transport);
        let _ = client.tls.set(Ok(Arc::new(config)));
        client
    }

    fn tls_config(&self, host: &str) -> Result<Arc<ClientConfig>, HttpError> {
        self.tls
            .get_or_init(platform_tls)
            .clone()
            .map_err(|e| HttpError::Tls {
                kind: tls_kind(&e),
                host: host.to_owned(),
            })
    }

    async fn open(
        &self,
        transport: &dyn Transport,
        ep: &Endpoint,
        budget: Duration,
    ) -> Result<BoxIo, HttpError> {
        let io = transport.connect(&ep.host, ep.port, budget).await?;
        if !ep.https {
            return Ok(io);
        }
        let shown = ep.display();
        let name = ServerName::try_from(ep.host.clone())
            .map_err(|_| HttpError::InvalidUrl(UrlProblem::Host))?;
        let connector = TlsConnector::from(self.tls_config(&shown)?);
        match connector.connect(name, io).await {
            Ok(tls) => Ok(Box::new(tls)),
            Err(e) => Err(
                match e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
                    Some(t) => HttpError::Tls {
                        kind: tls_kind(t),
                        host: shown,
                    },
                    None => HttpError::Network {
                        kind: network_kind(&e),
                        host: shown,
                    },
                },
            ),
        }
    }

    /// One request and response on a fresh connection. The body is read only when `read`
    /// says so for the head; the connection is driven in this task, so dropping the future
    /// (cancel, timeout) closes it.
    async fn exchange(
        &self,
        transport: &dyn Transport,
        out: &Outgoing,
        budget: Duration,
        cap: usize,
        read: impl Fn(&Head) -> bool,
    ) -> Result<(Head, Option<Received>), HttpError> {
        let ep = target::endpoint(&out.url)?;
        let shown = ep.display();
        let io = self.open(transport, &ep, budget).await?;
        let (mut sender, conn) = hyper::client::conn::http1::Builder::new()
            .title_case_headers(true)
            .handshake::<_, SecretBody>(TokioIo::new(io))
            .await
            .map_err(|e| hyper_error(&e, &shown))?;
        let mut conn = std::pin::pin!(conn);
        let mut conn_done = false;

        let uri: hyper::Uri = target::request_target(&out.url)
            .parse()
            .map_err(|_| HttpError::InvalidUrl(UrlProblem::Syntax))?;
        let mut req = hyper::Request::builder()
            .method(out.method.clone())
            .uri(uri)
            .body(SecretBody(out.body.as_ref().map(|b| ZBuf {
                data: b.clone(),
                pos: 0,
            })))
            .map_err(|_| HttpError::Protocol)?;
        for h in &out.headers {
            req.headers_mut().append(h.name.clone(), h.value.clone());
        }

        let response = {
            let send = sender.send_request(req);
            let mut send = std::pin::pin!(send);
            loop {
                tokio::select! {
                    r = &mut send => break r.map_err(|e| hyper_error(&e, &shown))?,
                    c = &mut conn, if !conn_done => {
                        conn_done = true;
                        if let Err(e) = c {
                            return Err(hyper_error(&e, &shown));
                        }
                    }
                }
            }
        };
        let (parts, mut body) = response.into_parts();
        let headers: Vec<(String, String)> = parts
            .headers
            .iter()
            .map(|(n, v)| {
                (
                    n.as_str().to_owned(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let reason = parts
            .extensions
            .get::<hyper::ext::ReasonPhrase>()
            .map(|r| String::from_utf8_lossy(r.as_bytes()).into_owned())
            .or_else(|| parts.status.canonical_reason().map(str::to_owned))
            .unwrap_or_default();
        let version = match parts.version {
            hyper::Version::HTTP_10 => "HTTP/1.0",
            hyper::Version::HTTP_09 => "HTTP/0.9",
            _ => "HTTP/1.1",
        };
        let header_bytes = (version.len() + 5 + reason.len() + 2) as u64
            + headers
                .iter()
                .map(|(n, v)| (n.len() + v.len() + 4) as u64)
                .sum::<u64>()
            + 2;
        let head = Head {
            status: parts.status.as_u16(),
            reason,
            version,
            headers,
            header_bytes,
        };
        if !read(&head) {
            return Ok((head, None));
        }

        let mut sink = Sink::new(Coding::from_header(head.header("content-encoding")), cap);
        loop {
            tokio::select! {
                frame = body.frame() => match frame {
                    None => break,
                    Some(Err(e)) => return Err(hyper_error(&e, &shown)),
                    Some(Ok(f)) => {
                        if let Ok(data) = f.into_data() {
                            sink.push(&data)?;
                            if sink.full() {
                                break;
                            }
                        }
                    }
                },
                c = &mut conn, if !conn_done => {
                    conn_done = true;
                    if let Err(e) = c {
                        return Err(hyper_error(&e, &shown));
                    }
                }
            }
        }
        Ok((head, Some(sink.finish()?)))
    }

    /// Sends `out` and follows redirects when `follow` is set. Not bounded in time: the
    /// caller wraps it in the request's timeout.
    pub async fn send(
        &self,
        out: Outgoing,
        follow: bool,
        budget: Duration,
        cap: usize,
    ) -> Result<Exchange, HttpError> {
        self.send_over(&*self.transport, false, out, follow, budget, cap)
            .await
    }

    /// [`Client::send`] over `transport` instead of the client's own: every hop of the
    /// redirect chain goes through it. With `same_endpoint`, a redirect to another host or
    /// port is not followed: over a host's SSH connection it would let any server the request
    /// reaches send the next request to an address inside that host's network.
    pub async fn send_over(
        &self,
        transport: &dyn Transport,
        same_endpoint: bool,
        mut out: Outgoing,
        follow: bool,
        budget: Duration,
        cap: usize,
    ) -> Result<Exchange, HttpError> {
        let mut redirects = Vec::new();
        let mut dropped_hosts: Vec<String> = Vec::new();
        loop {
            let current = out.url.clone();
            let next_of = |head: &Head| -> Option<Url> {
                if !follow || !is_redirect(head.status) {
                    return None;
                }
                let next = current.join(head.header("location")?).ok()?;
                target::check(&next).ok()?;
                Some(next)
            };
            let (head, body) = self
                .exchange(transport, &out, budget, cap, |h| next_of(h).is_none())
                .await?;
            let Some(mut next) = next_of(&head) else {
                return Ok(Exchange {
                    head,
                    body: body.unwrap_or_else(Received::empty),
                    url: out.url,
                    redirects,
                    dropped_hosts,
                    held: None,
                });
            };
            if redirects.len() >= MAX_REDIRECTS {
                return Err(HttpError::TooManyRedirects);
            }
            next.set_fragment(None);
            if same_endpoint {
                let (from, to) = (target::endpoint(&current)?, target::endpoint(&next)?);
                if (&from.host, from.port) != (&to.host, to.port) {
                    return Ok(Exchange {
                        head,
                        body: Received::empty(),
                        url: out.url,
                        redirects,
                        dropped_hosts,
                        held: Some(to.display()),
                    });
                }
            }
            let cross = target::origin(&next) != target::origin(&current);
            let to_get = head.status == 303 && out.method != hyper::Method::HEAD
                || matches!(head.status, 301 | 302) && out.method == hyper::Method::POST;
            if cross && !to_get && out.body_uses_secret {
                // A 307/308 would replay a body holding a secret to another origin: stop and
                // show the redirect instead.
                return Ok(Exchange {
                    head,
                    body: Received::empty(),
                    url: out.url,
                    redirects,
                    dropped_hosts,
                    held: None,
                });
            }
            if to_get {
                out.method = hyper::Method::GET;
                out.body = None;
                out.body_uses_secret = false;
                out.headers.retain(|h| !BODY_HEADERS.contains(&h.name));
            }
            if cross {
                let before = out.headers.len();
                out.headers
                    .retain(|h| !h.secret && !CREDENTIAL_HEADERS.contains(&h.name));
                if out.headers.len() != before {
                    let host = next.host_str().unwrap_or_default().to_owned();
                    if !dropped_hosts.contains(&host) {
                        dropped_hosts.push(host);
                    }
                }
            }
            out.headers.retain(|h| h.name != header::HOST);
            let host = target::host_header(&next);
            out.headers.insert(
                0,
                OutHeader {
                    name: header::HOST,
                    value: hyper::header::HeaderValue::from_str(&host)
                        .map_err(|_| HttpError::InvalidUrl(UrlProblem::Host))?,
                    secret: false,
                },
            );
            redirects.push(Hop {
                status: head.status,
                location: head.header("location").unwrap_or_default().to_owned(),
                url: next.to_string(),
            });
            out.url = next;
        }
    }
}
