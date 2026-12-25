//! What an entry holds, and what is left out or masked before it is stored.

use serde::{Deserialize, Serialize};

use crate::config::model::RequestDefinition;
use crate::http::error::{NetworkKind, TlsKind, UrlProblem, ViaKind};
use crate::http::import::is_sensitive_name;
use crate::http::{
    BodyView, EnvironmentRef, HttpError, HttpResult, MASK, Redirect, Sent, Sizes, ViaRef,
};

/// Bytes of a text body kept in an entry.
pub const MAX_STORED_BODY: usize = 1024 * 1024;

/// How a send ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Response { status: u16, reason: String },
    Failed(Failure),
    Cancelled,
}

/// A failed send, by kind: its text is built when shown, in the current language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Failure {
    InvalidUrl(UrlProblem),
    Network {
        kind: NetworkKind,
        host: String,
    },
    Tls {
        kind: TlsKind,
        host: String,
    },
    Via {
        kind: ViaKind,
        host: String,
        via: String,
    },
    Timeout(u32),
    TooManyRedirects,
    Protocol,
    Decoding,
}

impl Failure {
    pub fn error(&self) -> HttpError {
        match self.clone() {
            Self::InvalidUrl(p) => HttpError::InvalidUrl(p),
            Self::Network { kind, host } => HttpError::Network { kind, host },
            Self::Tls { kind, host } => HttpError::Tls { kind, host },
            Self::Via { kind, host, via } => HttpError::Via { kind, host, via },
            Self::Timeout(secs) => HttpError::Timeout(secs),
            Self::TooManyRedirects => HttpError::TooManyRedirects,
            Self::Protocol => HttpError::Protocol,
            Self::Decoding => HttpError::Decoding,
        }
    }
}

impl Outcome {
    fn of(result: &Result<HttpResult, HttpError>) -> Self {
        let failure = match result {
            Ok(r) => {
                return Self::Response {
                    status: r.status,
                    reason: r.reason.clone(),
                };
            }
            Err(HttpError::Cancelled) => return Self::Cancelled,
            Err(HttpError::InvalidUrl(p)) => Failure::InvalidUrl(*p),
            Err(HttpError::Network { kind, host }) => Failure::Network {
                kind: *kind,
                host: host.clone(),
            },
            Err(HttpError::Tls { kind, host }) => Failure::Tls {
                kind: *kind,
                host: host.clone(),
            },
            Err(HttpError::Via { kind, host, via }) => Failure::Via {
                kind: *kind,
                host: host.clone(),
                via: via.clone(),
            },
            Err(HttpError::Timeout(secs)) => Failure::Timeout(*secs),
            Err(HttpError::TooManyRedirects) => Failure::TooManyRedirects,
            Err(HttpError::Decoding) => Failure::Decoding,
            Err(HttpError::Protocol | HttpError::InvalidInput(_)) => Failure::Protocol,
        };
        Self::Failed(failure)
    }
}

/// What the list shows of an entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub method: String,
    pub url: String,
    pub outcome: Outcome,
    pub duration_ms: u64,
    /// Decoded size of the body, for a response.
    pub body_bytes: Option<u64>,
    pub environment: Option<EnvironmentRef>,
    pub via: Option<ViaRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StoredBody {
    /// The setting leaves bodies out.
    Off,
    Empty,
    #[serde(rename_all = "camelCase")]
    Binary {
        content_type: Option<String>,
        total_bytes: u64,
    },
    #[serde(rename_all = "camelCase")]
    Text {
        text: String,
        content_type: Option<String>,
        stored_bytes: u64,
        total_bytes: u64,
        cut: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredResponse {
    pub http_version: String,
    pub sizes: Sizes,
    pub headers: Vec<(String, String)>,
    /// A header or redirect value was replaced by [`MASK`] because of its name.
    pub headers_masked: bool,
    pub body: StoredBody,
    pub redacted_names: Vec<String>,
    pub redirects: Vec<Redirect>,
    pub dropped_auth_hosts: Vec<String>,
    pub redirect_held: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail {
    pub sent: Sent,
    pub definition: RequestDefinition,
    pub response: Option<StoredResponse>,
}

/// An entry ready to be sealed.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEntry {
    pub request_id: String,
    /// When the send started, in milliseconds since the Unix epoch.
    pub at: i64,
    pub summary: Summary,
    pub detail: Detail,
}

/// A send that reached the network stage. Everything in it is already masked.
#[derive(Debug)]
pub struct Attempt {
    pub at: i64,
    pub duration_ms: u64,
    pub sent: Sent,
    pub result: Result<HttpResult, HttpError>,
}

impl NewEntry {
    pub fn new(
        request_id: &str,
        definition: &RequestDefinition,
        attempt: &Attempt,
        environment: Option<&EnvironmentRef>,
        via: Option<&ViaRef>,
        with_body: bool,
    ) -> Self {
        let response = attempt.result.as_ref().ok();
        Self {
            request_id: request_id.to_owned(),
            at: attempt.at,
            summary: Summary {
                method: attempt.sent.method.clone(),
                url: attempt.sent.url.clone(),
                outcome: Outcome::of(&attempt.result),
                duration_ms: attempt.duration_ms,
                body_bytes: response.map(|r| r.sizes.body),
                environment: environment.cloned(),
                via: via.cloned(),
            },
            detail: Detail {
                sent: attempt.sent.clone(),
                definition: definition.clone(),
                response: response.map(|r| stored_response(r, with_body)),
            },
        }
    }
}

fn stored_response(r: &HttpResult, with_body: bool) -> StoredResponse {
    let mut headers_masked = false;
    let headers = r
        .headers
        .iter()
        .map(|(name, value)| {
            let shown = if is_sensitive(name) && !value.is_empty() {
                MASK.to_owned()
            } else {
                mask_parameters(value)
            };
            headers_masked |= shown != *value;
            (name.clone(), shown)
        })
        .collect();
    let redirects = r
        .redirects
        .iter()
        .map(|hop| {
            let url = mask_parameters(&hop.url);
            headers_masked |= url != hop.url;
            Redirect {
                status: hop.status,
                url,
            }
        })
        .collect();
    StoredResponse {
        http_version: r.http_version.clone(),
        sizes: r.sizes.clone(),
        headers,
        headers_masked,
        body: stored_body(&r.body, with_body),
        redacted_names: r.redacted_names.clone(),
        redirects,
        dropped_auth_hosts: r.dropped_auth_hosts.clone(),
        redirect_held: r.redirect_held.clone(),
    }
}

fn stored_body(body: &BodyView, with_body: bool) -> StoredBody {
    match body {
        BodyView::Empty => StoredBody::Empty,
        BodyView::Binary {
            content_type,
            total_bytes,
            ..
        } => StoredBody::Binary {
            content_type: content_type.clone(),
            total_bytes: *total_bytes,
        },
        BodyView::Text { .. } if !with_body => StoredBody::Off,
        BodyView::Text {
            text,
            content_type,
            total_bytes,
            truncated,
            stopped_at_cap,
            ..
        } => {
            let mut end = text.len().min(MAX_STORED_BODY);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            StoredBody::Text {
                text: text[..end].to_owned(),
                content_type: content_type.clone(),
                stored_bytes: end as u64,
                total_bytes: *total_bytes,
                cut: end < text.len() || *truncated || *stopped_at_cap,
            }
        }
    }
}

/// Wider than the names an import asks about: masking one too many costs nothing here.
fn is_sensitive(name: &str) -> bool {
    const ONE_TIME: [&str; 8] = [
        "code",
        "ticket",
        "otp",
        "assertion",
        "samlresponse",
        "samlrequest",
        "samlart",
        "oauthverifier",
    ];
    if is_sensitive_name(name) {
        return true;
    }
    let flat = |text: &str| -> String {
        text.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    // "tokens" counts them (`X-RateLimit-Remaining-Tokens`).
    let token = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(flat)
        .any(|word| {
            word.strip_suffix("tokens")
                .unwrap_or(&word)
                .contains("token")
        });
    let name = flat(name);
    token || name.contains("secret") || ONE_TIME.contains(&name.as_str())
}

fn decoded(text: &str) -> String {
    let one_name = text.replace('&', "%26").replace('=', "%3D");
    url::form_urlencoded::parse(one_name.as_bytes())
        .map(|(n, _)| n.into_owned())
        .collect()
}

/// A value (`next=https%3A%2F%2F…`) may hold an address or parameters of its own, encoded more
/// than once. A value still encoded at the last level looked at counts as sensitive.
fn holds_sensitive(value: &str) -> bool {
    const LEVELS: usize = 5;
    let mut value = value.to_owned();
    for _ in 0..LEVELS {
        if names_sensitive(&value) || mask_userinfo(&value) != value {
            return true;
        }
        let next = decoded(&value);
        if next == value {
            return false;
        }
        value = next;
    }
    true
}

/// Whether `text` has a `name=value` with a sensitive name, wherever it stands.
fn names_sensitive(text: &str) -> bool {
    const BOUNDS: [char; 11] = ['=', '?', '#', '&', ';', ',', '/', '"', '\'', '<', '>'];
    let mut pieces = text.split_inclusive(BOUNDS).peekable();
    while let Some(piece) = pieces.next() {
        if let Some(name) = piece.strip_suffix('=')
            && pieces
                .peek()
                .is_some_and(|v| !v.starts_with(['=', '&', '#', ';']))
            && is_sensitive(name)
        {
            return true;
        }
    }
    false
}

/// `text`, a URL or a header value that may hold some, with the values of sensitive query and
/// fragment parameters masked, and the user name and password of an address.
pub(super) fn mask_parameters(text: &str) -> String {
    const QUOTES: [char; 3] = ['"', '<', '>'];
    let text = mask_userinfo(text);
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    let mut in_parameters = false;
    while !rest.is_empty() {
        let end = rest
            .find(|c| matches!(c, '?' | '#' | '&' | ';') || QUOTES.contains(&c))
            .unwrap_or(rest.len());
        let (piece, mut after) = rest.split_at(end);
        match piece.split_once('=') {
            Some((name, value)) if in_parameters && !value.is_empty() => {
                out.push_str(name);
                out.push('=');
                if is_sensitive(&decoded(name)) {
                    out.push_str(MASK);
                    // Not `;` or `?`: the value may hold them.
                    let end = after
                        .find(|c| matches!(c, '&' | '#') || QUOTES.contains(&c))
                        .unwrap_or(after.len());
                    after = &after[end..];
                } else if holds_sensitive(value) {
                    out.push_str(MASK);
                } else {
                    out.push_str(value);
                }
            }
            _ if piece.contains('%') && holds_sensitive(piece) => out.push_str(MASK),
            _ => out.push_str(piece),
        }
        let Some(separator) = after.chars().next() else {
            break;
        };
        in_parameters = match separator {
            '?' | '#' | ';' => true,
            '&' => in_parameters,
            _ => false,
        };
        out.push(separator);
        rest = &after[separator.len_utf8()..];
    }
    out
}

fn mask_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("//").map(|i| i + 2) {
        let (before, address) = rest.split_at(start);
        out.push_str(before);
        let end = address
            .find(['/', '?', '#', '"', '<', '>', ' '])
            .unwrap_or(address.len());
        rest = address;
        if let Some(at) = address[..end].rfind('@') {
            out.push_str(MASK);
            rest = &address[at..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_parameters_of_a_url_are_masked() {
        for (url, shown) in [
            (
                "https://h/cb?code=abc&state=x&access_token=t",
                "https://h/cb?code=••••••&state=x&access_token=••••••",
            ),
            ("/cb#id_token=t&expires=3", "/cb#id_token=••••••&expires=3"),
            (
                "https://h/?access%5Ftoken=t",
                "https://h/?access%5Ftoken=••••••",
            ),
            ("https://u:p@h/a?b=1", "https://••••••@h/a?b=1"),
            (
                "0; url=https://h/?token=t",
                "0; url=https://h/?token=••••••",
            ),
            (
                "<https://h/?page=2&token=t>; rel=\"next\"",
                "<https://h/?page=2&token=••••••>; rel=\"next\"",
            ),
            ("https://h/a?token=", "https://h/a?token="),
            (
                "https://h/cb?scope=read,write&access_token=t",
                "https://h/cb?scope=read,write&access_token=••••••",
            ),
            (
                "https://h/?token=a,b;c?d e&x=1#token=f",
                "https://h/?token=••••••&x=1#token=••••••",
            ),
            ("https://u:p&w,x;y@h/", "https://••••••@h/"),
            (
                "https://h/?next=https://u:p@h/",
                "https://h/?next=https://••••••@h/",
            ),
            ("https://h/?a=b@c&d=//e", "https://h/?a=b@c&d=//e"),
            (
                "https://h/?token_value=a&SAMLResponse=b&ticket=c",
                "https://h/?token_value=••••••&SAMLResponse=••••••&ticket=••••••",
            ),
            (
                "/login?next=https%3A%2F%2Fh%2Fcb%3Ftoken%3Dabc&x=1",
                "/login?next=••••••&x=1",
            ),
            (
                "/login?next=%2Fcb%253Ftoken%253Dabc%3Fa%3D%252Fb%253Ftoken%253Dc",
                "/login?next=••••••",
            ),
            (
                "/login?next=https%3A%2F%2Fh%2Fcb%3Fpage%3D2",
                "/login?next=https%3A%2F%2Fh%2Fcb%3Fpage%3D2",
            ),
            (
                "https://h/app;jsessionid=1A2B",
                "https://h/app;jsessionid=••••••",
            ),
            ("/login?next=/cb%3Ftoken=abc&x=1", "/login?next=••••••&x=1"),
            ("/cb?state=token%3Dabc%26x%3D1", "/cb?state=••••••"),
            ("/cb?state=x%3D1%26code%3Dabc", "/cb?state=••••••"),
            ("/cb?token%253Dabc", "/cb?••••••"),
            ("/login?next=%2Fcb%3Ftoken%3D%2Fabc", "/login?next=••••••"),
            ("/cb?state=token%252525253Dabc", "/cb?state=••••••"),
            ("/cb?token_string=abc", "/cb?token_string=••••••"),
            ("/a?q=100%&sum=a%3Db", "/a?q=100%&sum=a%3Db"),
            ("/a?data=dG9rZW4%3D%3D", "/a?data=dG9rZW4%3D%3D"),
            ("text/html; charset=utf-8", "text/html; charset=utf-8"),
            ("https://h/é?é=1", "https://h/é?é=1"),
        ] {
            assert_eq!(mask_parameters(url), shown);
        }
    }

    #[test]
    fn a_value_encoded_many_times_is_masked_without_going_deeper() {
        let deep = format!("/cb?{}%{}3Dabc", "a=".repeat(50_000), "25".repeat(50_000));
        assert_eq!(mask_parameters(&deep), "/cb?a=••••••");
        let flat = format!("/cb?x={}", "a%3D".repeat(50_000));
        assert_eq!(mask_parameters(&flat), flat);
    }

    #[test]
    fn header_names_that_hold_a_credential_are_sensitive() {
        for name in [
            "Set-Cookie",
            "X-Token-Value",
            "X-Secret-Id",
            "X-Api-Key",
            "X-Tokenstring",
        ] {
            assert!(is_sensitive(name), "{name}");
        }
        for name in [
            "ETag",
            "Location",
            "X-RateLimit-Remaining-Tokens",
            "X-RateLimit-Tokens-Reset",
        ] {
            assert!(!is_sensitive(name), "{name}");
        }
    }

    #[test]
    fn a_failure_keeps_its_kind_and_host() {
        let host = "h:1".to_owned();
        for e in [
            HttpError::InvalidUrl(UrlProblem::Scheme),
            HttpError::Network {
                kind: NetworkKind::Dns,
                host: host.clone(),
            },
            HttpError::Tls {
                kind: TlsKind::Expired,
                host: host.clone(),
            },
            HttpError::Via {
                kind: ViaKind::Ended,
                host,
                via: "web-1".into(),
            },
            HttpError::Timeout(3),
            HttpError::TooManyRedirects,
            HttpError::Protocol,
            HttpError::Decoding,
        ] {
            let Outcome::Failed(f) = Outcome::of(&Err(e.clone())) else {
                panic!("{e}");
            };
            let text = serde_json::to_string(&f).unwrap();
            assert_eq!(serde_json::from_str::<Failure>(&text).unwrap().error(), e);
        }
        assert_eq!(Outcome::of(&Err(HttpError::Cancelled)), Outcome::Cancelled);
    }
}
