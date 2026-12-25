//! HTTP requests: build, send over a `Transport`, read, mask. Nothing from a request or a
//! response is logged but its method and status class.

mod body;
mod build;
mod client;
mod error;
pub mod format;
pub mod history;
pub mod import;
pub mod query;
mod redact;
pub mod requests;
pub mod send;
mod state;
pub mod target;
mod transport;
mod via;

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub use body::BodyView;
pub use build::{SecretUse, SecretValues, Sent, SentHeader, Where};
pub use client::Client;
pub use error::{HttpError, ViaKind};
pub use redact::MASK;
pub use state::{Busy, Kept, Responses, Sends};
pub use transport::Transport;
pub use via::SshChannel;

use crate::config::EnvironmentKind;
use crate::config::validate::{MAX_TIMEOUT_SECS, MIN_TIMEOUT_SECS};
use crate::vars::ResolvedRequest;
use history::Attempt;

pub const MAX_REDIRECTS: usize = 10;
pub const DISPLAY_CAP: usize = 5 * 1024 * 1024;
pub const KEEP_CAP: usize = 50 * 1024 * 1024;
pub const MAX_KEPT: usize = 16;
/// Bytes of kept bodies across all responses; the oldest go first, the newest always stays.
pub const MAX_KEPT_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_SENDS: usize = 8;
pub const USER_AGENT: &str = concat!("Carapace/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sizes {
    pub headers: u64,
    pub body: u64,
    pub received: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Redirect {
    pub status: u16,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentRef {
    pub id: String,
    pub name: String,
    pub kind: EnvironmentKind,
}

/// The saved host a request went through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViaRef {
    pub id: String,
    pub name: String,
}

/// Everything here is masked: no secret value the request sent is in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpResult {
    pub response_id: String,
    pub status: u16,
    pub reason: String,
    pub http_version: String,
    pub duration_ms: u64,
    pub sizes: Sizes,
    pub headers: Vec<(String, String)>,
    pub body: BodyView,
    pub redacted_names: Vec<String>,
    pub sent: Sent,
    pub redirects: Vec<Redirect>,
    pub dropped_auth_hosts: Vec<String>,
    /// `host:port` of a redirect not followed because the request went through a host and the
    /// redirect left its host and port; masked.
    pub redirect_held: Option<String>,
    pub environment: Option<EnvironmentRef>,
    pub via: Option<ViaRef>,
}

/// The app's HTTP state: one client, the kept responses, the sends in flight.
pub struct HttpState {
    pub client: Client,
    pub responses: Responses,
    pub sends: Sends,
}

impl Default for HttpState {
    fn default() -> Self {
        Self {
            client: Client::tcp(),
            responses: Responses::default(),
            sends: Sends::default(),
        }
    }
}

impl HttpState {
    /// Window `main` is gone or the app quits: nothing in flight, nothing kept.
    pub fn shutdown(&self) {
        self.sends.cancel_all();
        self.responses.clear();
    }
}

/// A failing host that only a redirect could have named, masked: shown as `MASK` whole when it
/// held a secret value.
fn masked_error(e: HttpError, redactor: &redact::Redactor) -> HttpError {
    let hide = |host: String| {
        if redactor.redacted(&host).1.is_empty() {
            host
        } else {
            redact::MASK.to_owned()
        }
    };
    match e {
        HttpError::Network { kind, host } => HttpError::Network {
            kind,
            host: hide(host),
        },
        HttpError::Tls { kind, host } => HttpError::Tls {
            kind,
            host: hide(host),
        },
        HttpError::Via { kind, host, via } => HttpError::Via {
            kind,
            host: hide(host),
            via,
        },
        other => other,
    }
}

fn note(found: &mut Vec<String>, names: Vec<String>) {
    for n in names {
        if !found.contains(&n) {
            found.push(n);
        }
    }
}

/// Sends a resolved request, keeps its body in `responses` and returns the masked result.
/// Stops with `cancelled` as soon as `cancel` fires. For tests of the client.
#[cfg(test)]
pub async fn run(
    client: &Client,
    request: &ResolvedRequest,
    secrets: &SecretValues,
    responses: &Responses,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<HttpResult, HttpError> {
    run_over(client, None, request, secrets, responses, cancel)
        .await?
        .result
}

/// Sends a resolved request over `transport` when given, else over the client's own, keeps its
/// body in `responses` and masks the result. Stops with `cancelled` as soon as `cancel` fires.
/// An error is a request refused before the network; what happens after is in the attempt.
pub async fn run_over(
    client: &Client,
    transport: Option<&dyn Transport>,
    request: &ResolvedRequest,
    secrets: &SecretValues,
    responses: &Responses,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<Attempt, HttpError> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let started = Instant::now();
    let prepared = build::prepare(request, secrets, USER_AGENT)?;
    let sent = prepared.sent.clone();
    let result = exchange(
        client, transport, request, prepared, responses, cancel, started,
    )
    .await;
    Ok(Attempt {
        at,
        duration_ms: millis(started),
        sent,
        result,
    })
}

fn millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

async fn exchange(
    client: &Client,
    transport: Option<&dyn Transport>,
    request: &ResolvedRequest,
    prepared: build::Prepared,
    responses: &Responses,
    cancel: &mut tokio::sync::oneshot::Receiver<()>,
    started: Instant,
) -> Result<HttpResult, HttpError> {
    let epoch = responses.epoch();
    let secs = request
        .settings
        .timeout_secs
        .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    let budget = Duration::from_secs(secs.into());
    let method = prepared.sent.method.clone();
    let follow = request.settings.follow_redirects;
    let work = tokio::time::timeout(budget, async {
        match transport {
            Some(t) => {
                client
                    .send_over(t, true, prepared.outgoing, follow, budget, KEEP_CAP)
                    .await
            }
            None => {
                client
                    .send(prepared.outgoing, follow, budget, KEEP_CAP)
                    .await
            }
        }
    });
    let redactor = prepared.redactor;
    let exchange = tokio::select! {
        r = work => r
            .map_err(|_| HttpError::Timeout(secs))?
            .map_err(|e| masked_error(e, &redactor))?,
        _ = cancel => return Err(HttpError::Cancelled),
    };
    let head = exchange.head;
    log::info!("http {method} -> {}xx", head.status / 100);

    let mut found = Vec::new();
    let content_type = head.header("content-type").map(str::to_owned);
    let body = body::view(
        &exchange.body,
        content_type.as_deref(),
        DISPLAY_CAP,
        &redactor,
        &mut found,
    );
    let mut reason = head.reason.clone();
    note(&mut found, redactor.redact(&mut reason));
    let mut shown = |text: &str| {
        let (text, names) = redactor.redacted(text);
        note(&mut found, names);
        text
    };
    let headers = head
        .headers
        .iter()
        .map(|(n, v)| (shown(n), shown(v)))
        .collect();
    let dropped_auth_hosts = exchange.dropped_hosts.iter().map(|h| shown(h)).collect();
    let redirect_held = exchange.held.as_deref().map(&mut shown);
    let redirects = exchange
        .redirects
        .into_iter()
        .map(|hop| {
            let (mut url, names) = redactor.redacted(&hop.url);
            let (_, sent_names) = redactor.redacted(&hop.location);
            // The server's Location held a secret the serialized URL no longer shows in a
            // form the redactor knows: hide the whole URL rather than a re-encoded value.
            if sent_names.iter().any(|n| !names.contains(n)) {
                url = redact::MASK.to_owned();
            }
            note(&mut found, names);
            note(&mut found, sent_names);
            Redirect {
                status: hop.status,
                url,
            }
        })
        .collect();
    let sizes = Sizes {
        headers: head.header_bytes,
        body: exchange.body.bytes.len() as u64,
        received: exchange.body.received,
    };
    let mut file_name = body::file_name(&exchange.url, content_type.as_deref());
    if !redactor.redacted(&file_name).1.is_empty() {
        file_name = body::default_file_name(content_type.as_deref());
    }
    let response_id = responses
        .keep(
            Kept {
                file_name,
                bytes: exchange.body.bytes,
            },
            epoch,
        )
        .ok_or(HttpError::Cancelled)?;
    Ok(HttpResult {
        response_id,
        status: head.status,
        reason,
        http_version: head.version.to_owned(),
        duration_ms: millis(started),
        sizes,
        headers,
        body,
        redacted_names: found,
        sent: prepared.sent,
        redirects,
        dropped_auth_hosts,
        redirect_held,
        environment: None,
        via: None,
    })
}

#[cfg(test)]
mod tests;
