use thiserror::Error;

use super::resolve::{Layers, SecretRef};
use super::template::{Segment, parse_capped, single_reference};
use crate::config::model::{
    ApiKeyPlace, HttpMethod, Part, RequestAuth, RequestBody, RequestDefinition, RequestSettings,
    Row, Template, VariableKind,
};
use crate::config::validate::{self, MAX_BODY_BYTES, MAX_ROW_CHARS, MAX_URL_CHARS};
use crate::text::{Localized, Text};

/// A resolved template where a secret may appear: plain text, and secret variables still as
/// references. The value is read from the keychain only to send.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Value(pub Vec<Piece>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Secret(SecretRef),
}

impl Value {
    pub fn secrets(&self) -> impl Iterator<Item = &SecretRef> {
        self.0.iter().filter_map(|p| match p {
            Piece::Secret(s) => Some(s),
            Piece::Text(_) => None,
        })
    }

    pub fn uses_secret(&self) -> bool {
        self.secrets().next().is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.0
            .iter()
            .all(|p| matches!(p, Piece::Text(t) if t.is_empty()))
    }
}

/// An enabled row: the name is plain, the value may hold secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRow {
    pub name: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedBody {
    None,
    Raw { text: Value, content_type: String },
    Json { text: Value },
    Form { fields: Vec<ResolvedRow> },
    Multipart { parts: Vec<ResolvedRow> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedRequestAuth {
    None,
    Basic {
        username: String,
        password: Option<SecretRef>,
    },
    Bearer {
        token: Option<SecretRef>,
    },
    ApiKey {
        place: ApiKeyPlace,
        name: String,
        value: SecretRef,
    },
}

/// Headers Carapace always sets itself.
const RESERVED_HEADERS: [&str; 3] = ["host", "content-length", "transfer-encoding"];

/// Whether a resolved name can carry an API key.
pub fn api_key_name(place: ApiKeyPlace, name: &str) -> Result<(), Text> {
    let header = place == ApiKeyPlace::Header;
    if header
        && RESERVED_HEADERS
            .iter()
            .any(|r| r.eq_ignore_ascii_case(name))
    {
        return Err(crate::text!(
            "errors.http.headerReserved",
            "the {name} header is set by Carapace",
            name = name
        ));
    }
    if name.is_empty()
        || (header && hyper::header::HeaderName::from_bytes(name.as_bytes()).is_err())
    {
        return Err(crate::text!(
            "errors.http.apiKeyName",
            "the API key does not have a valid name"
        ));
    }
    Ok(())
}

/// Whether an enabled row of this name takes the place of an API key called `key`.
pub fn replaces_api_key(place: ApiKeyPlace, row: &str, key: &str) -> bool {
    match place {
        ApiKeyPlace::Header => row.trim().eq_ignore_ascii_case(key),
        ApiKeyPlace::Query => row == key,
    }
}

/// What a request sends, plain parts resolved, secrets as references. The URL is the stored
/// one resolved (plain variables only), without the query rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRequest {
    pub method: HttpMethod,
    pub url: String,
    pub query: Vec<ResolvedRow>,
    pub headers: Vec<ResolvedRow>,
    pub body: ResolvedBody,
    pub auth: ResolvedRequestAuth,
    pub settings: RequestSettings,
}

fn row_values(rows: &[ResolvedRow]) -> impl Iterator<Item = &Value> {
    rows.iter().map(|r| &r.value)
}

impl ResolvedRequest {
    /// Every secret the request sends, once each, in order.
    pub fn secret_refs(&self) -> Vec<&SecretRef> {
        let mut values: Vec<&Value> = row_values(&self.query).collect();
        values.extend(row_values(&self.headers));
        match &self.body {
            ResolvedBody::None => {}
            ResolvedBody::Raw { text, .. } | ResolvedBody::Json { text } => values.push(text),
            ResolvedBody::Form { fields: r } | ResolvedBody::Multipart { parts: r } => {
                values.extend(row_values(r))
            }
        }
        let mut out: Vec<&SecretRef> = Vec::new();
        for s in values.into_iter().flat_map(Value::secrets) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        let auth = match &self.auth {
            ResolvedRequestAuth::Basic { password, .. } => password.as_ref(),
            ResolvedRequestAuth::Bearer { token } => token.as_ref(),
            ResolvedRequestAuth::ApiKey { value, .. } => Some(value),
            ResolvedRequestAuth::None => None,
        };
        if let Some(s) = auth
            && !out.contains(&s)
        {
            out.push(s);
        }
        out
    }
}

/// Checked in this order: names no layer defines first, then secrets where they may not go,
/// then the other problems. Messages name variables, never values.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum RequestResolveError {
    #[error("missing variables: {}", .0.join(", "))]
    Missing(Vec<String>),
    #[error("secret variables in the URL: {}", .0.join(", "))]
    SecretInUrl(Vec<String>),
    #[error("{}", .0.iter().map(|t| t.message.as_str()).collect::<Vec<_>>().join("; "))]
    Invalid(Vec<Text>),
}

impl Localized for RequestResolveError {
    fn text(&self) -> Text {
        match self {
            Self::Missing(names) => crate::text!(
                "errors.http.missingVariablesNone",
                "missing variables: {names}",
                count = names.len(),
                names = names.join(", ")
            ),
            Self::SecretInUrl(names) => crate::text!(
                "errors.http.secretInUrl",
                "secret variables cannot be used in the URL: {names}",
                count = names.len(),
                names = names.join(", ")
            ),
            Self::Invalid(list) => list.first().cloned().unwrap_or_else(|| {
                crate::text!(
                    "errors.http.unresolved",
                    "the request could not be resolved"
                )
            }),
        }
    }
}

struct Resolver<'a> {
    layers: Layers<'a>,
    missing: Vec<String>,
    in_url: Vec<String>,
    errors: Vec<Text>,
}

/// Where a reference stands: the URL (a secret is `secret_in_url`), another plain field (a
/// secret is `invalid_input`), or a value that may carry a secret.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Url,
    Plain,
    Value,
}

impl Resolver<'_> {
    fn note(list: &mut Vec<String>, name: &str) {
        if !list.iter().any(|m| m == name) {
            list.push(name.to_owned());
        }
    }

    fn error(&mut self, t: Text) {
        if !self.errors.contains(&t) {
            self.errors.push(t);
        }
    }

    fn value(&mut self, template: &str, max: usize, place: Place) -> Option<Value> {
        // The definition was validated: a template that no longer parses is refused whole.
        let Ok(segments) = parse_capped(template, max) else {
            self.error(crate::text!(
                "errors.http.unresolved",
                "the request could not be resolved"
            ));
            return None;
        };
        let mut out: Vec<Piece> = Vec::new();
        let mut complete = true;
        let push = |out: &mut Vec<Piece>, t: &str| match out.last_mut() {
            Some(Piece::Text(last)) => last.push_str(t),
            _ => out.push(Piece::Text(t.to_owned())),
        };
        for s in segments {
            match s {
                Segment::Literal(l) => push(&mut out, &l),
                Segment::Reference(name) => match self.layers.lookup(name) {
                    None => {
                        Self::note(&mut self.missing, name);
                        complete = false;
                    }
                    Some((level, v)) if v.kind == VariableKind::Secret => match place {
                        Place::Value => out.push(Piece::Secret(SecretRef {
                            level,
                            name: name.to_owned(),
                        })),
                        Place::Url => {
                            Self::note(&mut self.in_url, name);
                            complete = false;
                        }
                        Place::Plain => {
                            self.error(crate::text!(
                                "errors.config.secretInPlainField",
                                "secret variable {name} used in a non-secret field",
                                name = name
                            ));
                            complete = false;
                        }
                    },
                    Some((_, v)) => push(&mut out, v.value.as_deref().unwrap_or("")),
                },
            }
        }
        complete.then_some(Value(out))
    }

    fn plain(&mut self, template: &str, max: usize, place: Place) -> Option<String> {
        let v = self.value(template, max, place)?;
        Some(
            v.0.into_iter()
                .map(|p| match p {
                    Piece::Text(t) => t,
                    Piece::Secret(_) => String::new(),
                })
                .collect(),
        )
    }

    fn rows<'r>(&mut self, rows: impl Iterator<Item = (&'r str, &'r str)>) -> Vec<ResolvedRow> {
        let mut out = Vec::new();
        for (name, value) in rows {
            let name = self.plain(name, MAX_ROW_CHARS, Place::Plain);
            let value = self.value(value, MAX_ROW_CHARS, Place::Value);
            if let (Some(name), Some(value)) = (name, value) {
                out.push(ResolvedRow { name, value });
            }
        }
        out
    }

    /// `null` or one reference whose winning layer is secret, as for a host's secret fields.
    fn secret(&mut self, label: &'static str, template: &Option<Template>) -> Option<SecretRef> {
        let template = template.as_ref()?;
        let Some(name) = single_reference(template) else {
            self.error(validate::not_a_secret_reference(label));
            return None;
        };
        match self.layers.lookup(name) {
            None => {
                Self::note(&mut self.missing, name);
                None
            }
            Some((_, v)) if v.kind == VariableKind::Plain => {
                self.error(crate::text!(
                    "errors.config.plainInSecretField",
                    "plain variable {name} used in a secret field",
                    name = name
                ));
                None
            }
            Some((level, _)) => Some(SecretRef {
                level,
                name: name.to_owned(),
            }),
        }
    }
}

fn enabled(rows: &[Row]) -> impl Iterator<Item = (&str, &str)> {
    rows.iter()
        .filter(|r| r.enabled)
        .map(|r| (r.name.as_str(), r.value.as_str()))
}

fn enabled_parts(parts: &[Part]) -> impl Iterator<Item = (&str, &str)> {
    parts
        .iter()
        .filter(|p| p.enabled)
        .map(|p| (p.name.as_str(), p.value.as_str()))
}

/// The variable names the request's templates reference, once each, in field order.
/// `all_rows`: disabled rows too; otherwise only what a send resolves.
pub fn request_references(d: &RequestDefinition, all_rows: bool) -> Vec<&str> {
    fn row_templates(rows: &[Row], all_rows: bool) -> impl Iterator<Item = &str> {
        rows.iter()
            .filter(move |r| all_rows || r.enabled)
            .flat_map(|r| [r.name.as_str(), r.value.as_str()])
    }
    let rows = |r| row_templates(r, all_rows);
    let mut templates = vec![d.url.as_str()];
    templates.extend(rows(&d.query));
    templates.extend(rows(&d.headers));
    match &d.body {
        RequestBody::None => {}
        RequestBody::Raw { text, content_type } => templates.extend([text.as_str(), content_type]),
        RequestBody::Json { text } => templates.push(text),
        RequestBody::Form { fields } => templates.extend(rows(fields)),
        RequestBody::Multipart { parts } => templates.extend(
            parts
                .iter()
                .filter(|p| all_rows || p.enabled)
                .flat_map(|p| [p.name.as_str(), p.value.as_str()]),
        ),
    }
    match &d.auth {
        RequestAuth::None => {}
        RequestAuth::Basic { username, password } => {
            templates.push(username);
            templates.extend(password.as_deref());
        }
        RequestAuth::Bearer { token } => templates.extend(token.as_deref()),
        RequestAuth::ApiKey { name, value, .. } => {
            templates.push(name);
            templates.extend(value.as_deref());
        }
    }
    let mut out: Vec<&str> = Vec::new();
    for t in templates {
        for s in parse_capped(t, usize::MAX).unwrap_or_default() {
            if let Segment::Reference(name) = s
                && !out.contains(&name)
            {
                out.push(name);
            }
        }
    }
    out
}

/// Resolves what the request sends (disabled rows and the unselected body and auth kinds are
/// left out) with the host layers. Keeps going after a problem so every name is reported.
pub fn resolve_request(
    d: &RequestDefinition,
    layers: Layers<'_>,
) -> Result<ResolvedRequest, RequestResolveError> {
    let mut r = Resolver {
        layers,
        missing: Vec::new(),
        in_url: Vec::new(),
        errors: Vec::new(),
    };
    let url = r.plain(&d.url, MAX_URL_CHARS, Place::Url);
    let query = r.rows(enabled(&d.query));
    let headers = r.rows(enabled(&d.headers));
    let body = match &d.body {
        RequestBody::None => Some(ResolvedBody::None),
        RequestBody::Raw { text, content_type } => {
            let text = r.value(text, MAX_BODY_BYTES, Place::Value);
            let content_type = r.plain(content_type, crate::vars::MAX_TEMPLATE_CHARS, Place::Plain);
            match (text, content_type) {
                (Some(text), Some(content_type)) => Some(ResolvedBody::Raw { text, content_type }),
                _ => None,
            }
        }
        RequestBody::Json { text } => r
            .value(text, MAX_BODY_BYTES, Place::Value)
            .map(|text| ResolvedBody::Json { text }),
        RequestBody::Form { fields } => Some(ResolvedBody::Form {
            fields: r.rows(enabled(fields)),
        }),
        RequestBody::Multipart { parts } => Some(ResolvedBody::Multipart {
            parts: r.rows(enabled_parts(parts)),
        }),
    };
    let auth = match &d.auth {
        RequestAuth::None => Some(ResolvedRequestAuth::None),
        RequestAuth::Basic { username, password } => {
            let username = r.plain(username, crate::vars::MAX_TEMPLATE_CHARS, Place::Plain);
            let password = match password {
                None => Some(None),
                Some(_) => r.secret("password", password).map(Some),
            };
            match (username, password) {
                (Some(username), Some(password)) => {
                    Some(ResolvedRequestAuth::Basic { username, password })
                }
                _ => None,
            }
        }
        RequestAuth::Bearer { token } => match token {
            None => Some(ResolvedRequestAuth::Bearer { token: None }),
            Some(_) => r
                .secret("token", token)
                .map(|t| ResolvedRequestAuth::Bearer { token: Some(t) }),
        },
        RequestAuth::ApiKey { value: None, .. } => Some(ResolvedRequestAuth::None),
        RequestAuth::ApiKey { place, name, value } => r
            .plain(name, crate::vars::MAX_TEMPLATE_CHARS, Place::Plain)
            .and_then(|name| {
                let name = name.trim().to_owned();
                let rows = match place {
                    ApiKeyPlace::Header => &headers,
                    ApiKeyPlace::Query => &query,
                };
                if let Err(e) = api_key_name(*place, &name) {
                    r.error(e);
                    return None;
                }
                if rows
                    .iter()
                    .any(|h| replaces_api_key(*place, &h.name, &name))
                    || (*place == ApiKeyPlace::Query
                        && url
                            .as_deref()
                            .is_some_and(|u| crate::http::query::has_parameter(u, &name)))
                {
                    return Some(ResolvedRequestAuth::None);
                }
                r.secret("value", value)
                    .map(|value| ResolvedRequestAuth::ApiKey {
                        place: *place,
                        name,
                        value,
                    })
            }),
    };
    if !r.missing.is_empty() {
        return Err(RequestResolveError::Missing(r.missing));
    }
    if !r.in_url.is_empty() {
        return Err(RequestResolveError::SecretInUrl(r.in_url));
    }
    if !r.errors.is_empty() {
        return Err(RequestResolveError::Invalid(r.errors));
    }
    match (url, body, auth) {
        (Some(url), Some(body), Some(auth)) => Ok(ResolvedRequest {
            method: d.method,
            url,
            query,
            headers,
            body,
            auth,
            settings: d.settings,
        }),
        _ => Err(RequestResolveError::Invalid(vec![crate::text!(
            "errors.http.unresolved",
            "the request could not be resolved"
        )])),
    }
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;
