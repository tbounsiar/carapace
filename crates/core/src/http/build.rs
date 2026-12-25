use std::collections::HashMap;

use hyper::header::{HeaderName, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::{Url, form_urlencoded};
use zeroize::Zeroizing;

use super::error::HttpError;
use super::redact::{MASK, Redactor};
use super::target;
use crate::config::model::ApiKeyPlace;
use crate::vars::{
    Piece, ResolvedBody, ResolvedRequest, ResolvedRequestAuth, ResolvedRow, SecretRef, Value,
};

/// What the `sent` view shows of a body at most.
pub const MAX_BODY_PREVIEW: usize = 64 * 1024;

/// The values of the secrets a request sends, by reference. Never logged, never serialized.
#[derive(Default)]
pub struct SecretValues(pub HashMap<SecretRef, SecretString>);

impl std::fmt::Debug for SecretValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretValues({} values)", self.0.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Where {
    Query,
    Header,
    Body,
    Auth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretUse {
    pub name: String,
    #[serde(rename = "where")]
    pub place: Where,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentHeader {
    pub name: String,
    pub value: String,
    pub automatic: bool,
}

/// What was sent, with every secret value as `••••••`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sent {
    pub method: String,
    pub url: String,
    pub headers: Vec<SentHeader>,
    pub body_preview: Option<String>,
    pub secrets: Vec<SecretUse>,
}

/// One header to send. `secret`: its value came from a secret (or is the Authorization of
/// Auth), so it never follows a redirect to another origin.
pub struct OutHeader {
    pub name: HeaderName,
    pub value: HeaderValue,
    pub secret: bool,
}

/// The request as it goes on the wire; holds secret values.
pub struct Outgoing {
    pub method: hyper::Method,
    pub url: Url,
    pub headers: Vec<OutHeader>,
    pub body: Option<Zeroizing<Vec<u8>>>,
    pub body_uses_secret: bool,
}

pub struct Prepared {
    pub outgoing: Outgoing,
    pub sent: Sent,
    pub redactor: Redactor,
}

struct Builder<'a> {
    secrets: &'a SecretValues,
    redactor: Redactor,
    uses: Vec<SecretUse>,
}

fn invalid(t: crate::text::Text) -> HttpError {
    HttpError::InvalidInput(t)
}

fn not_resolved() -> HttpError {
    invalid(crate::text!(
        "errors.http.unresolved",
        "the request could not be resolved"
    ))
}

impl Builder<'_> {
    fn value_of(&mut self, s: &SecretRef, place: Where) -> Result<&SecretString, HttpError> {
        let v = self.secrets.0.get(s).ok_or_else(not_resolved)?;
        let used = SecretUse {
            name: s.name.clone(),
            place,
        };
        if !self.uses.contains(&used) {
            self.uses.push(used);
            self.redactor.secret(&s.name, v);
        }
        Ok(v)
    }

    /// The real text and the masked one.
    fn render(
        &mut self,
        v: &Value,
        place: Where,
        encode: impl Fn(&str) -> String,
    ) -> Result<(Zeroizing<String>, String), HttpError> {
        // Encoded first and joined into a buffer of the final size: a buffer that grows
        // would leave copies of a secret behind in the memory it frees.
        let mut pieces: Vec<(Zeroizing<String>, bool)> = Vec::with_capacity(v.0.len());
        for p in &v.0 {
            match p {
                Piece::Text(t) => pieces.push((Zeroizing::new(encode(t)), false)),
                Piece::Secret(s) => {
                    let value = self.value_of(s, place)?;
                    pieces.push((Zeroizing::new(encode(value.expose_secret())), true));
                }
            }
        }
        let mut real = Zeroizing::new(String::with_capacity(
            pieces.iter().map(|(p, _)| p.len()).sum(),
        ));
        let mut shown = String::new();
        for (piece, secret) in &pieces {
            real.push_str(piece);
            shown.push_str(if *secret { MASK } else { piece });
        }
        Ok((real, shown))
    }

    fn form(
        &mut self,
        rows: &[ResolvedRow],
        place: Where,
    ) -> Result<(Zeroizing<String>, String), HttpError> {
        // `+` is a space in form bodies only; some servers read it as a plus sign in a URL.
        let space = if place == Where::Body { "+" } else { "%20" };
        let encode = |s: &str| {
            let mut out = String::with_capacity(s.len() * 3);
            out.extend(
                form_urlencoded::byte_serialize(s.as_bytes())
                    .map(|part| if part == "+" { space } else { part }),
            );
            out
        };
        let mut pairs = Vec::with_capacity(rows.len());
        for row in rows
            .iter()
            .filter(|r| !(r.name.is_empty() && r.value.is_empty()))
        {
            let (value, masked) = self.render(&row.value, place, encode)?;
            pairs.push((encode(&row.name), value, masked));
        }
        let size = pairs.iter().map(|(n, v, _)| n.len() + v.len() + 2).sum();
        let mut real = Zeroizing::new(String::with_capacity(size));
        let mut shown = String::new();
        for (name, value, masked) in &pairs {
            if !real.is_empty() {
                real.push('&');
                shown.push('&');
            }
            real.push_str(name);
            real.push('=');
            real.push_str(value);
            shown.push_str(name);
            shown.push('=');
            shown.push_str(masked);
        }
        Ok((real, shown))
    }
}

fn boundary(parts: &[(&str, &[u8])]) -> String {
    loop {
        let mut raw = [0u8; 16];
        if getrandom::fill(&mut raw).is_err() {
            raw = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
                .to_le_bytes();
        }
        let b = format!("----carapace{}", data_encoding::HEXLOWER.encode(&raw));
        let clash = parts.iter().any(|(name, value)| {
            name.contains(b.as_str()) || value.windows(b.len()).any(|w| w == b.as_bytes())
        });
        if !clash {
            return b;
        }
    }
}

/// `"`, CR and LF in a part name, escaped as HTML forms do.
fn part_name(name: &str) -> String {
    name.replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn multipart(
    real: &[(String, Zeroizing<String>)],
    shown: &[(String, String)],
) -> (Zeroizing<Vec<u8>>, String, String) {
    let parts: Vec<(&str, &[u8])> = real
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_bytes()))
        .collect();
    let b = boundary(&parts);
    let heads: Vec<String> = real
        .iter()
        .map(|(name, _)| {
            format!(
                "--{b}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n",
                part_name(name)
            )
        })
        .collect();
    let tail = format!("--{b}--\r\n");
    let size = heads.iter().map(String::len).sum::<usize>()
        + real.iter().map(|(_, v)| v.len() + 2).sum::<usize>()
        + tail.len();
    let mut body = Zeroizing::new(Vec::with_capacity(size));
    let mut preview = String::new();
    for ((head, (_, value)), (_, masked)) in heads.iter().zip(real).zip(shown) {
        body.extend_from_slice(head.as_bytes());
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
        preview.push_str(head);
        preview.push_str(masked);
        preview.push_str("\r\n");
    }
    body.extend_from_slice(tail.as_bytes());
    preview.push_str(&tail);
    (body, preview, format!("multipart/form-data; boundary={b}"))
}

fn header_name(raw: &str, row: usize) -> Result<HeaderName, HttpError> {
    HeaderName::from_bytes(raw.as_bytes()).map_err(|_| {
        invalid(crate::text!(
            "errors.http.headerName",
            "header row {row} does not have a valid name",
            row = row
        ))
    })
}

fn header_value(raw: &str, name: &HeaderName) -> Result<HeaderValue, HttpError> {
    HeaderValue::from_str(raw).map_err(|_| {
        invalid(crate::text!(
            "errors.http.headerValue",
            "the value of header {name} contains characters a header cannot hold",
            name = name.as_str()
        ))
    })
}

fn preview(text: String) -> String {
    if text.len() <= MAX_BODY_PREVIEW {
        return text;
    }
    let mut end = MAX_BODY_PREVIEW;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Builds what goes on the wire and the masked view of it. The masked view is built side by
/// side with the real one, so it hides a secret wherever Rust put it, short values included.
pub fn prepare(
    r: &ResolvedRequest,
    secrets: &SecretValues,
    user_agent: &str,
) -> Result<Prepared, HttpError> {
    let mut b = Builder {
        secrets,
        redactor: Redactor::default(),
        uses: Vec::new(),
    };
    let base = target::parse(&r.url)?;
    let (mut query, mut query_shown) = b.form(&r.query, Where::Query)?;
    if let ResolvedRequestAuth::ApiKey {
        place: ApiKeyPlace::Query,
        name,
        value,
    } = &r.auth
    {
        let row = ResolvedRow {
            name: name.clone(),
            value: Value(vec![Piece::Secret(value.clone())]),
        };
        let (key, key_shown) = b.form(&[row], Where::Auth)?;
        let sep = if query.is_empty() { "" } else { "&" };
        let mut both = Zeroizing::new(String::with_capacity(query.len() + sep.len() + key.len()));
        both.push_str(&query);
        both.push_str(sep);
        both.push_str(&key);
        query = both;
        query_shown = format!("{query_shown}{sep}{key_shown}");
    }
    let url = Url::parse(&Zeroizing::new(target::with_query(&base, &query)))
        .map_err(|_| HttpError::InvalidUrl(super::error::UrlProblem::Syntax))?;
    let shown_url = target::with_query(&base, &query_shown);

    let mut user: Vec<(OutHeader, String)> = Vec::new();
    for (i, row) in r.headers.iter().enumerate() {
        if row.name.is_empty() && row.value.is_empty() {
            continue;
        }
        let name = header_name(&row.name, i + 1)?;
        if name == hyper::header::CONTENT_LENGTH || name == hyper::header::TRANSFER_ENCODING {
            return Err(invalid(crate::text!(
                "errors.http.headerReserved",
                "the {name} header is set by Carapace",
                name = name.as_str()
            )));
        }
        let (value, shown) = b.render(&row.value, Where::Header, str::to_owned)?;
        let mut value = header_value(&value, &name)?;
        let secret = row.value.uses_secret();
        value.set_sensitive(secret);
        user.push((
            OutHeader {
                name,
                value,
                secret,
            },
            shown,
        ));
    }

    let (body, body_shown, content_type) = match &r.body {
        ResolvedBody::None => (None, None, None),
        ResolvedBody::Raw { text, content_type } => {
            let (real, shown) = b.render(text, Where::Body, str::to_owned)?;
            let ct = if content_type.trim().is_empty() {
                "text/plain".to_owned()
            } else {
                content_type.clone()
            };
            (Some(bytes(real)), Some(shown), Some(ct))
        }
        ResolvedBody::Json { text } => {
            let (real, shown) = b.render(text, Where::Body, str::to_owned)?;
            (
                Some(bytes(real)),
                Some(shown),
                Some("application/json".to_owned()),
            )
        }
        ResolvedBody::Form { fields } => {
            let (real, shown) = b.form(fields, Where::Body)?;
            (
                Some(bytes(real)),
                Some(shown),
                Some("application/x-www-form-urlencoded".to_owned()),
            )
        }
        ResolvedBody::Multipart { parts } => {
            let mut real = Vec::new();
            let mut shown = Vec::new();
            for p in parts
                .iter()
                .filter(|p| !(p.name.is_empty() && p.value.is_empty()))
            {
                let (value, masked) = b.render(&p.value, Where::Body, str::to_owned)?;
                real.push((p.name.clone(), value));
                shown.push((p.name.clone(), masked));
            }
            let (body, preview, ct) = multipart(&real, &shown);
            (Some(body), Some(preview), Some(ct))
        }
    };
    let body_uses_secret = b.uses.iter().any(|u| u.place == Where::Body);

    use hyper::header;
    let auth = match &r.auth {
        ResolvedRequestAuth::None
        | ResolvedRequestAuth::Bearer { token: None }
        | ResolvedRequestAuth::ApiKey {
            place: ApiKeyPlace::Query,
            ..
        } => None,
        ResolvedRequestAuth::ApiKey {
            place: ApiKeyPlace::Header,
            name,
            value,
        } => {
            crate::vars::api_key_name(ApiKeyPlace::Header, name).map_err(invalid)?;
            let header = HeaderName::from_bytes(name.as_bytes()).map_err(|_| not_resolved())?;
            let v = b.value_of(value, Where::Auth)?;
            Some((header, prefixed("", v.expose_secret()), MASK.to_owned()))
        }
        ResolvedRequestAuth::Basic { username, password } => {
            let secret = match password {
                Some(p) => Some(b.value_of(p, Where::Auth)?.expose_secret()),
                None => None,
            };
            let mut pair = Zeroizing::new(String::with_capacity(
                username.len() + 1 + secret.map_or(0, str::len),
            ));
            pair.push_str(username);
            pair.push(':');
            pair.push_str(secret.unwrap_or_default());
            let encoded = Zeroizing::new(data_encoding::BASE64.encode(pair.as_bytes()));
            if let Some(p) = password {
                b.redactor.basic(&p.name, encoded.clone());
            }
            Some((
                header::AUTHORIZATION,
                prefixed("Basic ", &encoded),
                format!("Basic {MASK}"),
            ))
        }
        ResolvedRequestAuth::Bearer { token: Some(t) } => {
            let v = b.value_of(t, Where::Auth)?;
            Some((
                header::AUTHORIZATION,
                prefixed("Bearer ", v.expose_secret()),
                format!("Bearer {MASK}"),
            ))
        }
    };

    // A header of the request, or the API key, takes the place of an automatic one.
    let key_name = auth.as_ref().map(|(name, ..)| name.clone());
    let has = |name: &HeaderName, secret: bool| {
        user.iter().any(|(h, _)| h.name == *name) || (!secret && key_name.as_ref() == Some(name))
    };
    let mut headers: Vec<OutHeader> = Vec::new();
    let mut shown_headers: Vec<SentHeader> = Vec::new();
    let mut automatic = |name: HeaderName, value: HeaderValue, shown: String, secret: bool| {
        if !has(&name, secret) {
            shown_headers.push(SentHeader {
                name: name.as_str().to_owned(),
                value: shown,
                automatic: true,
            });
            headers.push(OutHeader {
                name,
                value,
                secret,
            });
        }
    };
    let host = target::host_header(&url);
    automatic(
        header::HOST,
        header_value(&host, &header::HOST)?,
        host,
        false,
    );
    automatic(
        header::USER_AGENT,
        header_value(user_agent, &header::USER_AGENT)?,
        user_agent.to_owned(),
        false,
    );
    automatic(
        header::ACCEPT,
        HeaderValue::from_static("*/*"),
        "*/*".into(),
        false,
    );
    automatic(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("gzip, deflate"),
        "gzip, deflate".into(),
        false,
    );
    if let Some((name, value, shown)) = auth {
        let mut v = header_value(&value, &name)?;
        v.set_sensitive(true);
        automatic(name, v, shown, true);
    }
    if let Some(ct) = &content_type {
        automatic(
            header::CONTENT_TYPE,
            header_value(ct, &header::CONTENT_TYPE)?,
            ct.clone(),
            false,
        );
    }
    if let Some(body) = &body {
        let len = body.len().to_string();
        headers.push(OutHeader {
            name: header::CONTENT_LENGTH,
            value: HeaderValue::from_str(&len).map_err(|_| not_resolved())?,
            secret: false,
        });
        shown_headers.push(SentHeader {
            name: header::CONTENT_LENGTH.as_str().to_owned(),
            value: len,
            automatic: true,
        });
    }
    for (h, shown) in user {
        shown_headers.push(SentHeader {
            name: h.name.as_str().to_owned(),
            value: shown,
            automatic: false,
        });
        headers.push(h);
    }

    let mut sent = Sent {
        method: r.method.as_str().to_owned(),
        url: shown_url,
        headers: shown_headers,
        body_preview: body_shown.map(preview),
        secrets: b.uses,
    };
    let redactor = b.redactor;
    redactor.redact(&mut sent.url);
    for h in &mut sent.headers {
        redactor.redact(&mut h.value);
    }
    if let Some(p) = &mut sent.body_preview {
        redactor.redact(p);
    }
    let method =
        hyper::Method::from_bytes(r.method.as_str().as_bytes()).map_err(|_| not_resolved())?;
    Ok(Prepared {
        outgoing: Outgoing {
            method,
            url,
            headers,
            body,
            body_uses_secret,
        },
        sent,
        redactor,
    })
}

fn bytes(mut s: Zeroizing<String>) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(std::mem::take(&mut *s).into_bytes())
}

fn prefixed(prefix: &str, value: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(prefix.len() + value.len()));
    out.push_str(prefix);
    out.push_str(value);
    out
}
