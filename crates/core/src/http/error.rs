use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::text::{Localized, Text};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UrlProblem {
    Syntax,
    Scheme,
    Host,
    Userinfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NetworkKind {
    Dns,
    Refused,
    Reset,
    Unreachable,
    Other,
}

impl NetworkKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Refused => "refused",
            Self::Reset => "reset",
            Self::Unreachable => "unreachable",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TlsKind {
    Untrusted,
    Expired,
    NameMismatch,
    Version,
    Other,
}

impl TlsKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::Expired => "expired",
            Self::NameMismatch => "name_mismatch",
            Self::Version => "version",
            Self::Other => "other",
        }
    }
}

/// Why a channel through the host a request is sent through failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ViaKind {
    /// The server does not forward TCP (`AllowTcpForwarding no`, unknown channel type).
    Prohibited,
    /// The server tried and could not reach the target.
    Unreachable,
    /// The SSH connection ended.
    Ended,
    Other,
}

impl ViaKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Prohibited => "prohibited",
            Self::Unreachable => "unreachable",
            Self::Ended => "ended",
            Self::Other => "other",
        }
    }
}

/// Errors of a send. `host` is `host:port` of the server that failed; nothing else from the
/// request (URL, headers, body) is ever put in an error.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum HttpError {
    #[error("invalid URL")]
    InvalidUrl(UrlProblem),
    #[error("{0}")]
    InvalidInput(Text),
    #[error("could not reach {host} ({})", .kind.code())]
    Network { kind: NetworkKind, host: String },
    #[error("secure connection to {host} failed ({})", .kind.code())]
    Tls { kind: TlsKind, host: String },
    /// `via` is the name of the saved host the request goes through, `host` the target.
    #[error("could not reach {host} through {via} ({})", .kind.code())]
    Via {
        kind: ViaKind,
        host: String,
        via: String,
    },
    #[error("no response within {0} s")]
    Timeout(u32),
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("the response is not valid HTTP")]
    Protocol,
    #[error("the response body could not be decoded")]
    Decoding,
    #[error("the request was cancelled")]
    Cancelled,
}

impl HttpError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "invalid_url",
            Self::InvalidInput(_) => "invalid_input",
            Self::Network { .. } => "network",
            Self::Tls { .. } => "tls",
            Self::Via { .. } => "via",
            Self::Timeout(_) => "timeout",
            Self::TooManyRedirects => "too_many_redirects",
            Self::Protocol | Self::Decoding => "protocol",
            Self::Cancelled => "cancelled",
        }
    }
}

impl Localized for HttpError {
    fn text(&self) -> Text {
        match self {
            Self::InvalidUrl(UrlProblem::Syntax) => {
                crate::text!("errors.http.invalidUrl", "the URL is not valid")
            }
            Self::InvalidUrl(UrlProblem::Scheme) => crate::text!(
                "errors.http.invalidScheme",
                "the URL must start with http:// or https://"
            ),
            Self::InvalidUrl(UrlProblem::Host) => {
                crate::text!("errors.http.urlHost", "the URL has no host")
            }
            Self::InvalidUrl(UrlProblem::Userinfo) => crate::text!(
                "errors.http.urlUserinfo",
                "a user name or password in the URL is not supported; use Auth"
            ),
            Self::InvalidInput(t) => t.clone(),
            Self::Network { kind, host } => {
                let reason = kind.code();
                match kind {
                    NetworkKind::Dns => crate::text!(
                        "errors.http.network.dns",
                        "could not find {host}",
                        host = host,
                        reason = reason
                    ),
                    NetworkKind::Refused => crate::text!(
                        "errors.http.network.refused",
                        "{host} refused the connection",
                        host = host,
                        reason = reason
                    ),
                    NetworkKind::Reset => crate::text!(
                        "errors.http.network.reset",
                        "the connection to {host} was reset",
                        host = host,
                        reason = reason
                    ),
                    NetworkKind::Unreachable => crate::text!(
                        "errors.http.network.unreachable",
                        "{host} is unreachable from this network",
                        host = host,
                        reason = reason
                    ),
                    NetworkKind::Other => crate::text!(
                        "errors.http.network.other",
                        "could not reach {host}",
                        host = host,
                        reason = reason
                    ),
                }
            }
            Self::Tls { kind, host } => {
                let reason = kind.code();
                match kind {
                    TlsKind::Untrusted => crate::text!(
                        "errors.http.tls.untrusted",
                        "the certificate of {host} is not trusted",
                        host = host,
                        reason = reason
                    ),
                    TlsKind::Expired => crate::text!(
                        "errors.http.tls.expired",
                        "the certificate of {host} has expired or is not valid yet",
                        host = host,
                        reason = reason
                    ),
                    TlsKind::NameMismatch => crate::text!(
                        "errors.http.tls.nameMismatch",
                        "the certificate of {host} is for another name",
                        host = host,
                        reason = reason
                    ),
                    TlsKind::Version => crate::text!(
                        "errors.http.tls.version",
                        "{host} does not support a secure TLS version",
                        host = host,
                        reason = reason
                    ),
                    TlsKind::Other => crate::text!(
                        "errors.http.tls.other",
                        "the secure connection to {host} failed",
                        host = host,
                        reason = reason
                    ),
                }
            }
            Self::Via { kind, host, via } => {
                let reason = kind.code();
                match kind {
                    ViaKind::Prohibited => crate::text!(
                        "errors.http.via.prohibited",
                        "{via} does not allow port forwarding",
                        via = via,
                        host = host,
                        reason = reason
                    ),
                    ViaKind::Unreachable => crate::text!(
                        "errors.http.via.unreachable",
                        "{via} could not reach {host}",
                        via = via,
                        host = host,
                        reason = reason
                    ),
                    ViaKind::Ended => crate::text!(
                        "errors.http.via.ended",
                        "the connection to {via} ended",
                        via = via,
                        host = host,
                        reason = reason
                    ),
                    ViaKind::Other => crate::text!(
                        "errors.http.via.other",
                        "the channel through {via} to {host} failed",
                        via = via,
                        host = host,
                        reason = reason
                    ),
                }
            }
            Self::Timeout(seconds) => crate::text!(
                "errors.http.timeout",
                "no response within {seconds} s",
                seconds = *seconds
            ),
            Self::TooManyRedirects => crate::text!(
                "errors.http.tooManyRedirects",
                "stopped after {max} redirects",
                max = super::MAX_REDIRECTS
            ),
            Self::Protocol => {
                crate::text!("errors.http.protocol", "the response is not valid HTTP")
            }
            Self::Decoding => crate::text!(
                "errors.http.protocol",
                "the response body could not be decoded"
            ),
            Self::Cancelled => crate::text!("errors.http.cancelled", "the request was cancelled"),
        }
    }
}
