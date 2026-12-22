//! A Postman Collection v2.x JSON file (or a Postman environment file) as a collection tree.

use std::collections::HashSet;

use secrecy::SecretString;
use serde_json::Value;

use super::names::{Collector, body_looks_secret, is_sensitive_name, literal, sanitize_var, slug};
use super::{
    CredentialSource, ImportError, Imported, ImportedVariable, MAX_FOLDER_DEPTH, MAX_POSTMAN_BYTES,
    NoticeKind, VarState,
};
use crate::config::model::{
    HttpMethod, Part, PartKind, RequestAuth, RequestBody, RequestDefinition, Row,
};
use crate::config::validate::{MAX_NODES, MAX_PLAIN_VALUE_CHARS, MAX_VARIABLES};
use crate::config::{TreeNode, Variable, VariableKind};

/// `{{name}}` references longer than this are text.
const MAX_REF_CHARS: usize = 128;

#[derive(Clone)]
enum Auth {
    Inherit,
    None,
    Bearer(String),
    Basic(String, String),
    Unsupported(String),
}

struct Walk {
    c: Collector,
    /// Names (as written in templates) used where only a secret may be.
    secret_refs: HashSet<String>,
    refs: HashSet<String>,
    nodes: usize,
}

fn str_of<'v>(v: &'v Value, key: &str) -> Option<&'v str> {
    v.get(key).and_then(Value::as_str)
}

fn list_of<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn method_of(name: &str) -> Option<HttpMethod> {
    Some(match name.trim().to_ascii_uppercase().as_str() {
        "" | "GET" => HttpMethod::Get,
        "POST" => HttpMethod::Post,
        "PUT" => HttpMethod::Put,
        "PATCH" => HttpMethod::Patch,
        "DELETE" => HttpMethod::Delete,
        "HEAD" => HttpMethod::Head,
        "OPTIONS" => HttpMethod::Options,
        _ => return None,
    })
}

/// Where `}}` closes a reference that opens at the start of `after`: looked for within the
/// longest reference only, so a long text of `{{` costs a pass, not a pass per `{{`.
fn close_at(after: &str) -> Option<usize> {
    let mut cut = after.len().min(MAX_REF_CHARS + 2);
    while !after.is_char_boundary(cut) {
        cut -= 1;
    }
    after[..cut].find("}}")
}

/// A Postman text as a template: `{{name}}` becomes `${name}`, every other `$` is doubled.
/// Dynamic variables (`{{$guid}}`) stay as text and are reported.
fn convert(w: &mut Walk, text: &str, place: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("{{") {
        out.push_str(&literal(&rest[..at]));
        let after = &rest[at + 2..];
        let end = close_at(after);
        let Some(end) = end else {
            out.push_str(&literal("{{"));
            rest = after;
            continue;
        };
        let inner = after[..end].trim();
        if inner.is_empty() || inner.contains(['{', '}']) {
            out.push_str(&literal(&rest[at..at + 2 + end + 2]));
        } else if inner.starts_with('$') {
            w.c.notice(NoticeKind::DynamicVariable, place, inner);
            out.push_str(&literal(&rest[at..at + 2 + end + 2]));
        } else {
            let name = sanitize_var(inner);
            w.refs.insert(name.clone());
            out.push_str(&format!("${{{name}}}"));
        }
        rest = &after[end + 2..];
    }
    out.push_str(&literal(rest));
    out
}

/// Whole text is one `{{name}}`: the sanitized name.
fn sole_ref(text: &str) -> Option<String> {
    let inner = text.trim().strip_prefix("{{")?.strip_suffix("}}")?.trim();
    (!inner.is_empty() && !inner.contains(['{', '}']) && !inner.starts_with('$'))
        .then(|| sanitize_var(inner))
}

/// A credential field: a single reference to a secret variable, or a literal moved into one.
/// `None` when the text cannot be a single reference.
fn secret_field(
    w: &mut Walk,
    text: &str,
    base: &str,
    source: CredentialSource,
    field: &str,
    place: &str,
) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(name) = sole_ref(text) {
        w.refs.insert(name.clone());
        w.secret_refs.insert(name.clone());
        return Some(format!("${{{name}}}"));
    }
    if text.contains("{{") {
        w.c.notice(NoticeKind::UnsupportedAuth, place, "mixed");
        return None;
    }
    let var = w.c.secret_literal(base, text, source, field, place);
    Some(format!("${{{var}}}"))
}

/// A header, query, form or part value; a sensitive name makes it secret.
fn value_of(
    w: &mut Walk,
    name: &str,
    value: &str,
    source: CredentialSource,
    place: &str,
) -> String {
    if !is_sensitive_name(name) || value.is_empty() {
        return convert(w, value, place);
    }
    if value.contains("{{") {
        let converted = convert(w, value, place);
        let mut rest = value;
        while let Some(at) = rest.find("{{") {
            let after = &rest[at + 2..];
            let Some(end) = close_at(after) else {
                break;
            };
            if let Some(n) = sole_ref(&rest[at..at + 2 + end + 2]) {
                w.secret_refs.insert(n);
            }
            rest = &after[end + 2..];
        }
        return converted;
    }
    let var = w.c.secret_literal(&slug(name), value, source, name, place);
    format!("${{{var}}}")
}

fn auth_field(auth: &Value, kind: &str, key: &str) -> Option<String> {
    let block = auth.get(kind)?;
    match block {
        Value::Array(items) => items
            .iter()
            .find(|i| str_of(i, "key") == Some(key))
            .and_then(|i| i.get("value"))
            .map(value_text),
        Value::Object(_) => block.get(key).map(value_text),
        _ => None,
    }
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn read_auth(v: &Value) -> Auth {
    let Some(auth) = v.get("auth").filter(|a| a.is_object()) else {
        return Auth::Inherit;
    };
    match str_of(auth, "type").unwrap_or("") {
        "noauth" => Auth::None,
        "inherit" => Auth::Inherit,
        "bearer" => Auth::Bearer(auth_field(auth, "bearer", "token").unwrap_or_default()),
        "basic" => Auth::Basic(
            auth_field(auth, "basic", "username").unwrap_or_default(),
            auth_field(auth, "basic", "password").unwrap_or_default(),
        ),
        other => Auth::Unsupported(other.to_owned()),
    }
}

fn scripts(w: &mut Walk, v: &Value, place: &str) {
    for event in list_of(v, "event") {
        let lines = event
            .get("script")
            .and_then(|s| s.get("exec"))
            .map(|e| match e {
                Value::Array(a) => a
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|l| !l.trim().is_empty()),
                Value::String(s) => !s.trim().is_empty(),
                _ => false,
            })
            .unwrap_or(false);
        if !lines {
            continue;
        }
        let kind = match str_of(event, "listen") {
            Some("prerequest") => NoticeKind::PreRequestScript,
            Some("test") => NoticeKind::TestScript,
            _ => continue,
        };
        w.c.notice(kind, place, "");
    }
}

fn row_pairs(items: &[Value]) -> Vec<(String, String, bool)> {
    items
        .iter()
        .filter_map(|i| {
            let key = str_of(i, "key")?.to_owned();
            Some((
                key,
                i.get("value").map(value_text).unwrap_or_default(),
                !flag(i, "disabled"),
            ))
        })
        .collect()
}

/// The URL template without its query, and the query rows.
fn read_url(w: &mut Walk, request: &Value, place: &str) -> (String, Vec<Row>) {
    let url = request.get("url");
    let (raw, object): (String, Option<&Value>) = match url {
        Some(Value::String(s)) => (s.clone(), None),
        Some(v @ Value::Object(_)) => (str_of(v, "raw").unwrap_or("").to_owned(), Some(v)),
        _ => (String::new(), None),
    };
    let mut base = raw.split('#').next().unwrap_or("").to_owned();
    let mut raw_query = String::new();
    if let Some((b, q)) = base.clone().split_once('?') {
        base = b.to_owned();
        raw_query = q.to_owned();
    }
    if base.trim().is_empty()
        && let Some(o) = object
    {
        let host = match o.get("host") {
            Some(Value::Array(h)) => h
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("."),
            Some(Value::String(h)) => h.clone(),
            _ => String::new(),
        };
        let path = match o.get("path") {
            Some(Value::Array(p)) => p
                .iter()
                .map(|s| match s {
                    Value::String(s) => s.clone(),
                    other => str_of(other, "value").unwrap_or("").to_owned(),
                })
                .collect::<Vec<_>>()
                .join("/"),
            Some(Value::String(p)) => p.clone(),
            _ => String::new(),
        };
        if !host.is_empty() {
            let scheme = str_of(o, "protocol").unwrap_or("https");
            base = format!("{scheme}://{host}");
            if !path.is_empty() {
                base.push('/');
                base.push_str(path.trim_start_matches('/'));
            }
        }
    }
    // Path variables (`:id`) take their value when the file gives one.
    if let Some(o) = object {
        for var in list_of(o, "variable") {
            let (Some(key), Some(value)) = (str_of(var, "key"), var.get("value").map(value_text))
            else {
                continue;
            };
            if key.is_empty() || value.is_empty() {
                continue;
            }
            base = base
                .split('/')
                .map(|seg| {
                    if seg.strip_prefix(':') == Some(key) {
                        value.clone()
                    } else {
                        seg.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
        }
    }
    let rows: Vec<(String, String, bool)> = match object.and_then(|o| o.get("query")) {
        Some(Value::Array(items)) => row_pairs(items),
        _ => raw_query
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| match p.split_once('=') {
                Some((n, v)) => (n.to_owned(), v.to_owned(), true),
                None => (p.to_owned(), String::new(), true),
            })
            .collect(),
    };
    let query = rows
        .into_iter()
        .map(|(n, v, enabled)| Row {
            value: value_of(w, &n, &v, CredentialSource::Query, place),
            name: convert(w, &n, place),
            enabled,
        })
        .collect();
    (convert(w, &base, place), query)
}

fn read_request(
    w: &mut Walk,
    item: &Value,
    inherited: &Auth,
    place: &str,
) -> Option<RequestDefinition> {
    let request = item.get("request")?;
    // A request given as just a URL string.
    let string_url;
    let request = if let Value::String(s) = request {
        string_url = serde_json::json!({ "method": "GET", "url": s });
        &string_url
    } else {
        request
    };
    let Some(method) = method_of(str_of(request, "method").unwrap_or("GET")) else {
        w.c.notice(
            NoticeKind::UnsupportedMethod,
            place,
            str_of(request, "method").unwrap_or(""),
        );
        return None;
    };
    scripts(w, item, place);
    let (url, query) = read_url(w, request, place);

    // Auth: the request's own, else the nearest folder's or the collection's.
    let mut auth_src = match read_auth(request) {
        Auth::Inherit => inherited.clone(),
        other => other,
    };
    let mut auth = RequestAuth::None;
    // Headers; a literal Authorization header becomes the request's auth when it has none.
    let mut headers: Vec<Row> = Vec::new();
    let mut content_type: Option<String> = None;
    for (name, value, enabled) in row_pairs(list_of(request, "header")) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            continue;
        }
        match name.to_ascii_lowercase().as_str() {
            "content-length" | "transfer-encoding" => {
                w.c.notice(NoticeKind::IgnoredHeader, place, &name);
                continue;
            }
            "content-type" if enabled => {
                content_type = Some(value);
                continue;
            }
            "authorization" if enabled && matches!(auth_src, Auth::None | Auth::Inherit) => {
                let (scheme, rest) = value.trim().split_once(' ').unwrap_or((value.trim(), ""));
                if scheme.eq_ignore_ascii_case("bearer") && !rest.trim().is_empty() {
                    auth_src = Auth::Bearer(rest.trim().to_owned());
                    continue;
                }
            }
            _ => {}
        }
        headers.push(Row {
            value: value_of(w, &name, &value, CredentialSource::Header, place),
            name: convert(w, &name, place),
            enabled,
        });
    }
    match auth_src {
        Auth::Inherit | Auth::None => {}
        Auth::Bearer(token) => {
            let token = secret_field(
                w,
                &token,
                "bearer_token",
                CredentialSource::Bearer,
                "",
                place,
            );
            auth = RequestAuth::Bearer { token };
        }
        Auth::Basic(user, pass) => {
            let username = convert(w, &user, place);
            let password = secret_field(
                w,
                &pass,
                "basic_password",
                CredentialSource::BasicPassword,
                "",
                place,
            );
            auth = RequestAuth::Basic { username, password };
        }
        Auth::Unsupported(kind) => w.c.notice(NoticeKind::UnsupportedAuth, place, &kind),
    }

    let body = read_body(w, request, content_type.as_deref(), place);
    if matches!(body, RequestBody::None)
        && let Some(ct) = content_type
    {
        headers.push(Row {
            name: "Content-Type".to_owned(),
            value: convert(w, &ct, place),
            enabled: true,
        });
    }
    Some(RequestDefinition {
        method,
        url,
        query,
        headers,
        body,
        auth,
        ..Default::default()
    })
}

fn raw_content_type(language: Option<&str>) -> &'static str {
    match language {
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("html") => "text/html",
        Some("javascript") => "application/javascript",
        _ => "text/plain",
    }
}

fn read_body(
    w: &mut Walk,
    request: &Value,
    content_type: Option<&str>,
    place: &str,
) -> RequestBody {
    let Some(body) = request.get("body").filter(|b| b.is_object()) else {
        return RequestBody::None;
    };
    match str_of(body, "mode").unwrap_or("") {
        "raw" => {
            let text = str_of(body, "raw").unwrap_or("");
            if text.is_empty() {
                return RequestBody::None;
            }
            let language = body
                .get("options")
                .and_then(|o| o.get("raw"))
                .and_then(|r| str_of(r, "language"));
            let converted = convert(w, text, place);
            if body_looks_secret(text) {
                w.c.notice(NoticeKind::PossibleSecretInBody, place, "");
            }
            let json = language == Some("json")
                || content_type.is_some_and(|c| c.to_ascii_lowercase().contains("json"));
            if json && serde_json::from_str::<Value>(&converted.replace("$$", "$")).is_ok() {
                return RequestBody::Json { text: converted };
            }
            let ct = match content_type {
                Some(c) => convert(w, c, place),
                None => raw_content_type(language).to_owned(),
            };
            RequestBody::Raw {
                text: converted,
                content_type: ct,
            }
        }
        "urlencoded" => RequestBody::Form {
            fields: row_pairs(list_of(body, "urlencoded"))
                .into_iter()
                .map(|(n, v, enabled)| Row {
                    value: value_of(w, &n, &v, CredentialSource::Form, place),
                    name: convert(w, &n, place),
                    enabled,
                })
                .collect(),
        },
        "formdata" => {
            let mut parts = Vec::new();
            for p in list_of(body, "formdata") {
                let Some(name) = str_of(p, "key") else {
                    continue;
                };
                if str_of(p, "type") == Some("file") {
                    w.c.notice(NoticeKind::FilePart, place, name);
                    continue;
                }
                let value = p.get("value").map(value_text).unwrap_or_default();
                parts.push(Part {
                    kind: PartKind::Text,
                    value: value_of(w, name, &value, CredentialSource::Part, place),
                    name: convert(w, name, place),
                    enabled: !flag(p, "disabled"),
                });
            }
            if parts.is_empty() {
                RequestBody::None
            } else {
                RequestBody::Multipart { parts }
            }
        }
        "file" => {
            w.c.notice(NoticeKind::FileBody, place, "");
            RequestBody::None
        }
        "" => RequestBody::None,
        other => {
            w.c.notice(NoticeKind::UnsupportedBody, place, other);
            RequestBody::None
        }
    }
}

fn walk(
    w: &mut Walk,
    items: &[Value],
    inherited: &Auth,
    path: &mut Vec<String>,
    depth: usize,
) -> Result<Vec<TreeNode>, ImportError> {
    let mut out = Vec::new();
    for item in items {
        w.nodes += 1;
        if w.nodes > MAX_NODES {
            return Err(ImportError::TooManyItems);
        }
        let name = str_of(item, "name").unwrap_or("").trim().to_owned();
        let name = if name.is_empty() {
            "Untitled".to_owned()
        } else {
            name.chars().take(100).collect()
        };
        path.push(name.clone());
        let place = path.join(" / ");
        if item.get("item").is_some_and(Value::is_array) {
            if depth >= MAX_FOLDER_DEPTH {
                w.c.notice(NoticeKind::TooDeep, &place, "");
            } else {
                scripts(w, item, &place);
                let own = match read_auth(item) {
                    Auth::Inherit => inherited.clone(),
                    other => other,
                };
                let children = walk(w, list_of(item, "item"), &own, path, depth + 1)?;
                w.c.out.folders += 1;
                out.push(TreeNode::Folder { name, children });
            }
        } else if item.get("request").is_some()
            && let Some(definition) = read_request(w, item, inherited, &place)
        {
            if crate::config::validate::request_definition(&definition).is_ok() {
                w.c.out.requests += 1;
                out.push(TreeNode::Request { name, definition });
            } else {
                w.c.notice(NoticeKind::InvalidRequest, &place, "");
            }
        }
        path.pop();
    }
    Ok(out)
}

struct Declared {
    name: String,
    value: String,
    secret_type: bool,
}

fn declared(items: &[Value], key_field: &str) -> Vec<Declared> {
    items
        .iter()
        .filter(|v| {
            !flag(v, "disabled") && v.get("enabled").and_then(Value::as_bool) != Some(false)
        })
        .filter_map(|v| {
            let name = str_of(v, key_field).or_else(|| str_of(v, "id"))?;
            if name.trim().is_empty() {
                return None;
            }
            Some(Declared {
                name: sanitize_var(name),
                value: v.get("value").map(value_text).unwrap_or_default(),
                secret_type: str_of(v, "type") == Some("secret"),
            })
        })
        .collect()
}

fn add_variables(w: &mut Walk, list: Vec<Declared>) {
    let mut seen: Vec<String> = w.c.out.variables.iter().map(|v| v.name.clone()).collect();
    let room = MAX_VARIABLES.saturating_sub(w.c.existing.len());
    let mut added = 0;
    for d in list {
        if seen.iter().any(|s| s.eq_ignore_ascii_case(&d.name)) {
            w.c.notice(NoticeKind::VariableDuplicate, "", &d.name);
            continue;
        }
        seen.push(d.name.clone());
        let kind = if d.secret_type || w.secret_refs.contains(&d.name) || is_sensitive_name(&d.name)
        {
            VariableKind::Secret
        } else {
            VariableKind::Plain
        };
        let existing =
            w.c.existing
                .iter()
                .find(|v| v.name.eq_ignore_ascii_case(&d.name))
                .map(|v| v.kind);
        let state = match existing {
            None => VarState::New,
            Some(k) if k == kind => VarState::Exists,
            Some(_) => {
                w.c.notice(NoticeKind::VariableConflict, "", &d.name);
                VarState::Conflict
            }
        };
        if state == VarState::New {
            if added >= room {
                w.c.notice(NoticeKind::VariableDropped, "", &d.name);
                continue;
            }
            added += 1;
        }
        let (value, secret) = match (kind, state) {
            (VariableKind::Plain, VarState::New) => {
                if d.value.chars().count() > MAX_PLAIN_VALUE_CHARS {
                    w.c.notice(NoticeKind::VariableDropped, "", &d.name);
                    added -= 1;
                    continue;
                }
                (Some(d.value), None)
            }
            (VariableKind::Secret, VarState::New) if !d.value.is_empty() => {
                (None, Some(SecretString::from(d.value)))
            }
            _ => (None, None),
        };
        w.c.out.variables.push(ImportedVariable {
            name: d.name,
            kind,
            value,
            secret,
            state,
            place: String::new(),
            source: CredentialSource::Variable,
            field: String::new(),
        });
    }
}

pub fn parse_postman(bytes: &[u8], existing: &[Variable]) -> Result<Imported, ImportError> {
    if bytes.len() > MAX_POSTMAN_BYTES {
        return Err(ImportError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ImportError::NotJson)?;
    let text = text.trim_start_matches('\u{feff}');
    let root: Value = serde_json::from_str(text).map_err(|_| ImportError::NotJson)?;
    let Some(obj) = root.as_object() else {
        return Err(ImportError::NotPostman);
    };
    let mut w = Walk {
        c: Collector::new(existing),
        secret_refs: HashSet::new(),
        refs: HashSet::new(),
        nodes: 0,
    };

    // An environment export: variables only.
    if obj.get("item").is_none() && obj.get("values").is_some_and(Value::is_array) {
        let list = declared(list_of(&root, "values"), "key");
        add_variables(&mut w, list);
        return Ok(finish(w));
    }
    let items = obj
        .get("item")
        .and_then(Value::as_array)
        .ok_or(ImportError::NotPostman)?;
    if let Some(schema) = root.get("info").and_then(|i| str_of(i, "schema")) {
        if !schema.contains("collection/v2") {
            return Err(ImportError::UnsupportedVersion);
        }
    } else if root.get("info").is_none() {
        return Err(ImportError::NotPostman);
    }
    let name = root
        .get("info")
        .and_then(|i| str_of(i, "name"))
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or("Postman collection")
        .chars()
        .take(100)
        .collect::<String>();

    scripts(&mut w, &root, "");
    let top_auth = match read_auth(&root) {
        Auth::Inherit => Auth::None,
        other => other,
    };
    let mut path = vec![name.clone()];
    let children = walk(&mut w, items, &top_auth, &mut path, 1)?;
    w.c.out.folders += 1;
    w.c.out.tree = vec![TreeNode::Folder { name, children }];

    let list = declared(list_of(&root, "variable"), "key");
    add_variables(&mut w, list);
    Ok(finish(w))
}

fn finish(w: Walk) -> Imported {
    let Walk { mut c, refs, .. } = w;
    let defined: HashSet<&str> = c
        .out
        .variables
        .iter()
        .map(|v| v.name.as_str())
        .chain(c.existing.iter().map(|v| v.name.as_str()))
        .collect();
    let mut undefined: Vec<String> = refs
        .iter()
        .filter(|r| !defined.contains(r.as_str()))
        .cloned()
        .collect();
    undefined.sort();
    c.out.undefined = undefined;
    c.out
}
