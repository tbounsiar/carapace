//! Saved requests: create, edit, rename, duplicate, delete, and the preview line of a draft.

use crate::config::model::{ApiKeyPlace, Request, RequestDefinition};
use crate::config::{ConfigFile, ConfigStore};
use crate::edit::optional;
use crate::error::CommandError;
use crate::resolve::required;
use crate::text::Text;
use crate::vars::{
    Layers, Piece, RequestResolveError, ResolvedRequestAuth, Value, resolve_request,
};

use super::redact::MASK;

type Res<T> = Result<T, CommandError>;

/// `definition` absent: GET, empty URL, defaults.
pub fn create(
    store: &ConfigStore,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    name: &str,
    definition: Option<&RequestDefinition>,
) -> Res<Request> {
    let (project_id, parent_id) = (project_id.map(str::to_owned), parent_id.map(str::to_owned));
    let project_id = optional("projectId", &project_id)?;
    let parent_id = optional("parentId", &parent_id)?;
    Ok(store.create_request(project_id, parent_id, name, definition)?)
}

pub fn update(
    store: &ConfigStore,
    request_id: &str,
    definition: &RequestDefinition,
) -> Res<Request> {
    required("requestId", request_id)?;
    Ok(store.update_request(request_id, definition)?)
}

pub fn rename(store: &ConfigStore, request_id: &str, name: &str) -> Res<Request> {
    required("requestId", request_id)?;
    Ok(store.rename_request(request_id, name)?)
}

pub fn duplicate(store: &ConfigStore, request_id: &str, name: &str) -> Res<Request> {
    required("requestId", request_id)?;
    Ok(store.duplicate_request(request_id, name)?)
}

/// Kept responses of the request stay until the interface drops them.
pub fn delete(store: &ConfigStore, request_id: &str) -> Res<()> {
    required("requestId", request_id)?;
    store.delete_request(request_id)?;
    Ok(())
}

/// The first of `base`, `{base} 2`, `{base} 3`... that no sibling of `request_id` uses.
/// `copy`/`copy_n` make the candidate names ("{name} copy", "{name} copy {n}").
pub fn free_name(
    config: &ConfigFile,
    request_id: &str,
    copy: impl Fn() -> String,
    copy_n: impl Fn(usize) -> String,
) -> Option<String> {
    let source = config.request(request_id)?;
    let taken = |name: &str| {
        config.nodes.iter().any(|n| {
            n.as_request().is_some_and(|r| {
                r.project_id == source.project_id
                    && r.parent_id == source.parent_id
                    && r.name.eq_ignore_ascii_case(name)
            })
        })
    };
    let first = copy();
    if !taken(&first) {
        return Some(first);
    }
    (2..1000).map(copy_n).find(|n| !taken(n))
}

#[derive(Debug, Clone, PartialEq)]
pub enum Problem {
    /// Names of secret variables used in the URL or a query name.
    SecretInUrl(Vec<String>),
    /// A template or definition rule, as the send would report it.
    Invalid(Text),
    /// The resolved URL does not parse, or is not http(s): the reason to show.
    InvalidUrl(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewState {
    /// No URL yet.
    Empty,
    Ok,
    /// Names no layer defines, sorted.
    Missing(Vec<String>),
    Error(Problem),
}

/// What the request bar shows under the URL: the URL a send would use, secret values as
/// `MASK`. Mirrors the send's resolution; the send stays the authority.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub state: PreviewState,
    pub url: String,
    /// Secret variables the draft sends, sorted.
    pub secrets: Vec<String>,
    /// The host a secret would reach over plain HTTP (not a loopback name).
    pub plain_http_host: Option<String>,
}

fn shown(value: &Value) -> String {
    value
        .0
        .iter()
        .map(|p| match p {
            Piece::Text(t) => t.as_str(),
            Piece::Secret(_) => MASK,
        })
        .collect()
}

fn with_query(base: &str, pairs: &[String]) -> String {
    if pairs.is_empty() {
        return base.to_owned();
    }
    let (head, hash) = match base.find('#') {
        Some(i) => base.split_at(i),
        None => (base, ""),
    };
    let sep = if head.contains('?') { '&' } else { '?' };
    format!("{head}{sep}{}{hash}", pairs.join("&"))
}

const LOCAL_HOSTS: [&str; 4] = ["localhost", "127.0.0.1", "[::1]", "::1"];

/// The preview of `draft` in the scope `project_id` (Home: `None`) under `environment_id`.
/// An unknown project or environment resolves with the layers that exist.
pub fn preview(
    config: &ConfigFile,
    project_id: Option<&str>,
    environment_id: Option<&str>,
    draft: &RequestDefinition,
) -> Preview {
    let mut out = Preview {
        state: PreviewState::Empty,
        url: String::new(),
        secrets: Vec::new(),
        plain_http_host: None,
    };
    if draft.url.trim().is_empty() {
        return out;
    }
    let project = project_id.and_then(|id| config.project(id));
    let environment = project.and_then(|p| environment_id.and_then(|id| p.environment(id)));
    let resolved = match resolve_request(draft, Layers::of(config, project, environment)) {
        Ok(r) => r,
        Err(e) => {
            out.url = draft.url.clone();
            out.state = match e {
                RequestResolveError::Missing(mut names) => {
                    names.sort();
                    PreviewState::Missing(names)
                }
                RequestResolveError::SecretInUrl(mut names) => {
                    names.sort();
                    PreviewState::Error(Problem::SecretInUrl(names))
                }
                e @ RequestResolveError::Invalid(_) => {
                    PreviewState::Error(Problem::Invalid(crate::text::Localized::text(&e)))
                }
            };
            return out;
        }
    };
    let mut pairs: Vec<String> = resolved
        .query
        .iter()
        .filter(|r| !r.name.is_empty() || !r.value.is_empty())
        .map(|r| {
            if r.value.is_empty() {
                r.name.clone()
            } else {
                format!("{}={}", r.name, shown(&r.value))
            }
        })
        .collect();
    if let ResolvedRequestAuth::ApiKey {
        place: ApiKeyPlace::Query,
        name,
        ..
    } = &resolved.auth
    {
        pairs.push(format!("{name}={MASK}"));
    }
    out.url = with_query(&resolved.url, &pairs);
    let mut secrets: Vec<String> = resolved
        .secret_refs()
        .into_iter()
        .map(|s| s.name.clone())
        .collect();
    secrets.sort();
    secrets.dedup();
    out.secrets = secrets;
    let parsed = match url::Url::parse(&out.url.replace(MASK, "x")) {
        Ok(u) => u,
        Err(e) => {
            out.state = PreviewState::Error(Problem::InvalidUrl(e.to_string()));
            return out;
        }
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        out.state = PreviewState::Error(Problem::InvalidUrl(format!("{}:", parsed.scheme())));
        return out;
    }
    let host = parsed.host_str().unwrap_or_default();
    if parsed.scheme() == "http" && !out.secrets.is_empty() && !LOCAL_HOSTS.contains(&host) {
        out.plain_http_host = Some(host.to_owned());
    }
    out.state = PreviewState::Ok;
    out
}

/// `template` with its plain variables resolved; `None` when a name is missing, secret or
/// malformed.
pub fn plain_text(
    config: &ConfigFile,
    project_id: Option<&str>,
    environment_id: Option<&str>,
    template: &str,
) -> Option<String> {
    let project = project_id.and_then(|id| config.project(id));
    let environment = project.and_then(|p| environment_id.and_then(|id| p.environment(id)));
    let layers = Layers::of(config, project, environment);
    crate::vars::parse_capped(template, usize::MAX)
        .ok()?
        .into_iter()
        .map(|segment| match segment {
            crate::vars::Segment::Literal(text) => Some(text),
            crate::vars::Segment::Reference(name) => layers
                .lookup(name)
                .filter(|(_, v)| v.kind == crate::config::VariableKind::Plain)
                .map(|(_, v)| v.value.clone().unwrap_or_default()),
        })
        .collect()
}

/// What a reference of a value resolves to, for the value cell's hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceHint {
    pub name: String,
    /// `None` for a secret or a missing name.
    pub value: Option<String>,
    pub secret: bool,
    /// `None` when no layer defines it.
    pub level: Option<crate::vars::Level>,
}

/// Each distinct reference of `template`, resolved with the scope's layers.
pub fn reference_hints(
    config: &ConfigFile,
    project_id: Option<&str>,
    environment_id: Option<&str>,
    template: &str,
) -> Vec<ReferenceHint> {
    let project = project_id.and_then(|id| config.project(id));
    let environment = project.and_then(|p| environment_id.and_then(|id| p.environment(id)));
    let layers = Layers::of(config, project, environment);
    let mut out: Vec<ReferenceHint> = Vec::new();
    for segment in crate::vars::parse_capped(template, usize::MAX).unwrap_or_default() {
        let crate::vars::Segment::Reference(name) = segment else {
            continue;
        };
        if out.iter().any(|h| h.name == name) {
            continue;
        }
        let found = layers.lookup(name);
        let secret = found
            .as_ref()
            .is_some_and(|(_, v)| v.kind == crate::config::VariableKind::Secret);
        out.push(ReferenceHint {
            name: name.to_owned(),
            value: found
                .as_ref()
                .filter(|_| !secret)
                .map(|(_, v)| v.value.clone().unwrap_or_default()),
            secret,
            level: found.map(|(l, _)| l),
        });
    }
    out
}

#[cfg(test)]
#[path = "requests_tests.rs"]
mod tests;
