use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, Prefix};

use uuid::Uuid;

use super::model::{
    AuthMethod, CommandInput, ConfigFile, HostInput, Node, Project, Template, TunnelInput,
    Variable, VariableKind,
};
use super::store::ConfigError;
use crate::text;
use crate::text::Text;
use crate::vars::{self, Segment};

pub const MAX_NAME_CHARS: usize = 100;
pub const MAX_VARIABLES: usize = 200;
pub const MAX_PLAIN_VALUE_CHARS: usize = 4096;
pub const MAX_NODES: usize = 5000;
pub const MAX_DEPTH: usize = 32;
pub const MAX_ENVIRONMENTS: usize = 50;
pub(crate) const MAX_HOSTNAME_CHARS: usize = 253;

fn invalid(msg: Text) -> ConfigError {
    ConfigError::InvalidInput(msg)
}

pub(crate) fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

pub(crate) fn name(raw: &str) -> Result<String, ConfigError> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if !(1..=MAX_NAME_CHARS).contains(&len) {
        return Err(invalid(text!(
            "errors.config.nameLength",
            "name must be 1 to {max} characters",
            max = MAX_NAME_CHARS
        )));
    }
    Ok(trimmed.to_string())
}

pub fn key_name(raw: &str) -> Result<String, ConfigError> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if !(1..=64).contains(&len) {
        return Err(invalid(text!(
            "errors.config.keyNameLength",
            "key name must be 1 to {max} characters",
            max = 64
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(invalid(text!(
            "errors.config.keyNameControl",
            "key name must not contain control characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// `field` is "hostname" or "username".
fn token(value: &str, max: usize, field: &'static str) -> Result<(), Text> {
    let len = value.chars().count();
    if len == 0 || len > max {
        return Err(text!(
            "errors.config.fieldLength",
            "{field} must be 1 to {max} characters",
            field = field,
            max = max
        ));
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(text!(
            "errors.config.fieldWhitespace",
            "{field} must not contain whitespace or control characters",
            field = field
        ));
    }
    Ok(())
}

pub fn is_local_absolute(path: &str) -> bool {
    if path.starts_with("\\") || path.starts_with("//") {
        return false;
    }
    let p = Path::new(path);
    if let Some(Component::Prefix(prefix)) = p.components().next()
        && !matches!(prefix.kind(), Prefix::Disk(_))
    {
        return false;
    }
    p.is_absolute()
}

/// The checks below apply to resolved values; messages never quote the value.
pub(crate) fn hostname(value: &str) -> Result<(), Text> {
    token(value, MAX_HOSTNAME_CHARS, "hostname")?;
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
    {
        return Err(text!(
            "errors.config.hostnameCharacters",
            "hostname may only contain letters, digits, '.', '-' and ':'"
        ));
    }
    Ok(())
}

pub(crate) fn port(value: &str) -> Result<u16, Text> {
    let digits = !value.is_empty() && value.len() <= 5 && value.bytes().all(|b| b.is_ascii_digit());
    digits
        .then(|| value.parse::<u16>().ok())
        .flatten()
        .filter(|p| *p != 0)
        .ok_or_else(|| {
            text!(
                "errors.config.portRange",
                "port must be between {min} and {max}",
                min = 1,
                max = 65535
            )
        })
}

pub(crate) fn username(value: &str) -> Result<(), Text> {
    token(value, 64, "username")
}

pub(crate) fn key_path(value: &str) -> Result<(), Text> {
    if value.chars().count() > 4096 || value.chars().any(char::is_control) {
        return Err(text!("errors.config.keyPathInvalid", "key path is invalid"));
    }
    let local = match value.strip_prefix("~/") {
        Some(rest) => crate::fsutil::is_home_relative(rest),
        None => is_local_absolute(value),
    };
    if !local {
        return Err(text!(
            "errors.config.keyPathNotLocal",
            "key path must be absolute or start with ~/"
        ));
    }
    Ok(())
}

/// Parses a plain-field template; without references it must already be a valid value.
fn plain_field(
    template: &str,
    label: &'static str,
    check: impl Fn(&str) -> Result<(), Text>,
) -> Result<(), ConfigError> {
    let segments = vars::parse(template).map_err(|e| invalid(e.of_field(label)))?;
    if vars::has_references(&segments) {
        return Ok(());
    }
    let literal: String = segments
        .iter()
        .map(|s| match s {
            Segment::Literal(l) => l.as_str(),
            Segment::Reference(_) => "",
        })
        .collect();
    check(&literal).map_err(invalid)
}

/// The error of a secret field ("password" or "passphrase") that is not one reference.
pub(crate) fn not_a_secret_reference(field: &'static str) -> Text {
    text!(
        "errors.config.secretFieldReference",
        "{field} must be empty or a single ${{name}} reference to a secret variable",
        field = field
    )
}

fn secret_field(template: &Option<Template>, field: &'static str) -> Result<(), ConfigError> {
    match template {
        Some(t) if vars::single_reference(t).is_none() => {
            Err(invalid(not_a_secret_reference(field)))
        }
        _ => Ok(()),
    }
}

/// Also checked by the variable commands before a name is quoted in a message.
pub fn invalid_variable_name() -> Text {
    text!(
        "errors.config.variableName",
        "variable names start with a letter or '_' and contain only letters, digits, '_', '.' and '-' ({max} characters at most)",
        max = vars::MAX_NAME_CHARS
    )
}

pub struct ValidHost {
    pub name: String,
    pub hostname: Template,
    pub port: Template,
    pub username: Template,
    pub auth: AuthMethod,
    pub jump_host_id: Option<String>,
}

pub fn host(input: &HostInput) -> Result<ValidHost, ConfigError> {
    let name = name(&input.name)?;
    plain_field(&input.hostname, "hostname", hostname)?;
    plain_field(&input.port, "port", |v| port(v).map(|_| ()))?;
    plain_field(&input.username, "username", username)?;
    match &input.auth {
        AuthMethod::Password { password } => secret_field(password, "password")?,
        AuthMethod::Key {
            key_path: path,
            passphrase,
        } => {
            plain_field(path, "key path", key_path)?;
            secret_field(passphrase, "passphrase")?;
        }
        AuthMethod::Agent => {}
    }
    Ok(ValidHost {
        name,
        hostname: input.hostname.clone(),
        port: input.port.clone(),
        username: input.username.clone(),
        auth: input.auth.clone(),
        jump_host_id: input.jump_host_id.clone(),
    })
}

/// At most this many saved tunnels per host.
pub const MAX_TUNNELS: usize = 32;
pub const MAX_TUNNEL_LABEL_CHARS: usize = 64;

/// A tunnel's label: trimmed, empty is none.
fn tunnel_label(raw: Option<&str>) -> Result<Option<String>, ConfigError> {
    let Some(label) = raw.map(str::trim).filter(|l| !l.is_empty()) else {
        return Ok(None);
    };
    if label.chars().count() > MAX_TUNNEL_LABEL_CHARS || label.chars().any(char::is_control) {
        return Err(invalid(text!(
            "errors.config.tunnelLabel",
            "a tunnel label must be 1 to {max} characters without control characters",
            max = MAX_TUNNEL_LABEL_CHARS
        )));
    }
    Ok(Some(label.to_owned()))
}

fn tunnel_count(n: usize) -> Result<(), ConfigError> {
    if n > MAX_TUNNELS {
        return Err(invalid(text!(
            "errors.config.tooManyTunnels",
            "a host holds at most {max} tunnels",
            max = MAX_TUNNELS
        )));
    }
    Ok(())
}

fn local_port(port: u16) -> Result<(), ConfigError> {
    if port == 0 {
        return Err(invalid(text!(
            "errors.config.portRange",
            "port must be between {min} and {max}",
            min = 1,
            max = 65535
        )));
    }
    Ok(())
}

fn tunnel_ports_unique(ports: impl Iterator<Item = u16>) -> Result<(), ConfigError> {
    let mut seen = HashSet::new();
    for port in ports {
        if !seen.insert(port) {
            return Err(invalid(text!(
                "errors.config.tunnelPortTwice",
                "local port {port} is used by two tunnels of this host",
                port = port
            )));
        }
    }
    Ok(())
}

/// The tunnels of a host as edited, with their labels trimmed. Ids are assigned by the store.
pub fn tunnels(input: &[TunnelInput]) -> Result<Vec<TunnelInput>, ConfigError> {
    tunnel_count(input.len())?;
    let mut out = Vec::with_capacity(input.len());
    for t in input {
        local_port(t.local_port)?;
        plain_field(&t.remote_host, "remote host", hostname)?;
        plain_field(&t.remote_port, "remote port", |v| port(v).map(|_| ()))?;
        if let Some(id) = &t.id
            && !is_canonical_id(id)
        {
            return Err(invalid(text!(
                "errors.config.structureIdNotCanonical",
                "an id is not a canonical UUID"
            )));
        }
        out.push(TunnelInput {
            label: tunnel_label(t.label.as_deref())?,
            ..t.clone()
        });
    }
    tunnel_ports_unique(out.iter().map(|t| t.local_port))?;
    Ok(out)
}

/// The saved tunnels of a loaded or imported host: the same rules as an edit, and ids canonical
/// and unique within the host.
pub fn saved_tunnels(host: &crate::config::model::Host) -> Result<(), ConfigError> {
    let inputs: Vec<TunnelInput> = host
        .tunnels
        .iter()
        .map(|t| TunnelInput {
            id: Some(t.id.clone()),
            label: t.label.clone(),
            local_port: t.local_port,
            remote_host: t.remote_host.clone(),
            remote_port: t.remote_port.clone(),
            start_at_connect: t.start_at_connect,
        })
        .collect();
    let checked = tunnels(&inputs)?;
    // A stored label must already be in edited form: trimmed and not blank.
    if checked
        .iter()
        .zip(&host.tunnels)
        .any(|(c, t)| c.label != t.label)
    {
        return Err(invalid(text!(
            "errors.config.tunnelLabel",
            "a tunnel label must be 1 to {max} characters without control characters",
            max = MAX_TUNNEL_LABEL_CHARS
        )));
    }
    let mut ids = HashSet::new();
    if let Some(t) = host.tunnels.iter().find(|t| !ids.insert(t.id.as_str())) {
        return Err(invalid(text!(
            "errors.config.structureIdTwice",
            "id {id} is used twice",
            id = t.id.as_str()
        )));
    }
    Ok(())
}

/// Limits of a stored request definition.
pub const MAX_URL_CHARS: usize = 8192;
pub const MAX_ROWS: usize = 100;
pub const MAX_ROW_CHARS: usize = 8192;
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
pub const MIN_TIMEOUT_SECS: u32 = 1;
pub const MAX_TIMEOUT_SECS: u32 = 300;

/// `field` is a code the translations select on: url, query, headers, body, contentType, form,
/// multipart, username, apiKeyName.
fn request_template(template: &str, field: &'static str, max: usize) -> Result<(), ConfigError> {
    vars::parse_capped(template, max).map(|_| ()).map_err(|e| {
        invalid(match e {
            vars::TemplateError::TooLong => text!(
                "errors.config.requestTooLong",
                "{field} is longer than {max} characters",
                field = field,
                max = max
            ),
            vars::TemplateError::Malformed => text!(
                "errors.config.requestTemplate",
                "{field} has a malformed ${{...}} reference (write $$ for a literal $)",
                field = field
            ),
        })
    })
}

fn request_rows<'a>(
    rows: impl ExactSizeIterator<Item = (&'a str, &'a str)>,
    field: &'static str,
) -> Result<(), ConfigError> {
    if rows.len() > MAX_ROWS {
        return Err(invalid(text!(
            "errors.config.requestTooManyRows",
            "{field} holds at most {max} rows",
            field = field,
            max = MAX_ROWS
        )));
    }
    for (i, (name, value)) in rows.enumerate() {
        let row = i + 1;
        for t in [name, value] {
            vars::parse_capped(t, MAX_ROW_CHARS).map_err(|e| {
                invalid(match e {
                    vars::TemplateError::TooLong => text!(
                        "errors.config.requestRowTooLong",
                        "{field} row {row} is longer than {max} characters",
                        field = field,
                        row = row,
                        max = MAX_ROW_CHARS
                    ),
                    vars::TemplateError::Malformed => text!(
                        "errors.config.requestRowTemplate",
                        "{field} row {row} has a malformed ${{...}} reference (write $$ for a literal $)",
                        field = field,
                        row = row
                    ),
                })
            })?;
        }
    }
    Ok(())
}

fn pairs(rows: &[crate::config::model::Row]) -> Vec<(&str, &str)> {
    rows.iter()
        .map(|r| (r.name.as_str(), r.value.as_str()))
        .collect()
}

fn body_text(text: &str) -> Result<(), ConfigError> {
    if text.len() > MAX_BODY_BYTES {
        return Err(invalid(text!(
            "errors.config.requestBodyTooLarge",
            "the body is larger than {max} bytes",
            max = MAX_BODY_BYTES
        )));
    }
    request_template(text, "body", MAX_BODY_BYTES)
}

/// The limits and syntax of a request definition, as stored. Secret fields must be a single
/// reference; which kind of variable a reference names is checked at send, where the winning
/// layer is known.
pub fn request_definition(d: &crate::config::model::RequestDefinition) -> Result<(), ConfigError> {
    use crate::config::model::{RequestAuth, RequestBody};
    request_template(&d.url, "url", MAX_URL_CHARS)?;
    request_rows(pairs(&d.query).into_iter(), "query")?;
    request_rows(pairs(&d.headers).into_iter(), "headers")?;
    match &d.body {
        RequestBody::None => {}
        RequestBody::Raw { text, content_type } => {
            body_text(text)?;
            request_template(content_type, "contentType", vars::MAX_TEMPLATE_CHARS)?;
        }
        RequestBody::Json { text } => body_text(text)?,
        RequestBody::Form { fields } => request_rows(pairs(fields).into_iter(), "form")?,
        RequestBody::Multipart { parts } => request_rows(
            parts
                .iter()
                .map(|p| (p.name.as_str(), p.value.as_str()))
                .collect::<Vec<_>>()
                .into_iter(),
            "multipart",
        )?,
    }
    match &d.auth {
        RequestAuth::None => {}
        RequestAuth::Basic { username, password } => {
            request_template(username, "username", vars::MAX_TEMPLATE_CHARS)?;
            secret_field(password, "password")?;
        }
        RequestAuth::Bearer { token } => secret_field(token, "token")?,
        RequestAuth::ApiKey { name, value, .. } => {
            request_template(name, "apiKeyName", vars::MAX_TEMPLATE_CHARS)?;
            secret_field(value, "value")?;
        }
    }
    if d.via_host_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        return Err(invalid(text!(
            "errors.config.viaHostBlank",
            "the host to send through is blank"
        )));
    }
    let t = d.settings.timeout_secs;
    if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&t) {
        return Err(invalid(text!(
            "errors.config.requestTimeout",
            "timeout must be between {min} and {max} seconds",
            min = MIN_TIMEOUT_SECS,
            max = MAX_TIMEOUT_SECS
        )));
    }
    Ok(())
}

pub const MAX_COMMAND_CHARS: usize = 8192;
pub const MAX_COMMAND_DESCRIPTION_CHARS: usize = 500;

/// A command as it is stored: cleaned, then checked.
pub(crate) fn command(input: &CommandInput) -> Result<CommandInput, ConfigError> {
    let clean = CommandInput {
        name: name(&crate::commands::clean_line(&input.name))?,
        text: crate::commands::clean(&input.text),
        description: input
            .description
            .as_deref()
            .map(crate::commands::clean_line)
            .filter(|d| !d.is_empty()),
    };
    command_limits(&clean.text, clean.description.as_deref())?;
    Ok(clean)
}

/// The limits of cleaned texts.
pub(crate) fn command_limits(text: &str, description: Option<&str>) -> Result<(), ConfigError> {
    if !(1..=MAX_COMMAND_CHARS).contains(&text.chars().count()) {
        return Err(invalid(text!(
            "errors.config.commandText",
            "the command is empty or longer than {max} characters",
            max = MAX_COMMAND_CHARS
        )));
    }
    if description.is_some_and(|d| d.chars().count() > MAX_COMMAND_DESCRIPTION_CHARS) {
        return Err(invalid(text!(
            "errors.config.commandDescription",
            "the description is longer than {max} characters",
            max = MAX_COMMAND_DESCRIPTION_CHARS
        )));
    }
    Ok(())
}

/// A command shows on screen and stays in the history of the shell, so it takes no secret.
pub(crate) fn command_secrets(
    cfg: &ConfigFile,
    project_id: Option<&str>,
    text: &str,
) -> Result<(), ConfigError> {
    let names = crate::commands::check(cfg, project_id, text).secret;
    if names.is_empty() {
        return Ok(());
    }
    Err(invalid(text!(
        "errors.config.commandSecret",
        "secret variables cannot be used in a command: {names}",
        names = names.join(", ")
    )))
}

/// Normalizes a whole scope: plain values default to "", secrets never carry a value.
pub(crate) fn variables(list: &[Variable]) -> Result<Vec<Variable>, ConfigError> {
    if list.len() > MAX_VARIABLES {
        return Err(invalid(text!(
            "errors.config.tooManyVariables",
            "a scope holds at most {max} variables",
            max = MAX_VARIABLES
        )));
    }
    let mut out: Vec<Variable> = Vec::with_capacity(list.len());
    for v in list {
        if !vars::is_valid_name(&v.name) {
            return Err(invalid(invalid_variable_name()));
        }
        if out.iter().any(|o| same_name(&o.name, &v.name)) {
            return Err(invalid(text!(
                "errors.config.variableTwice",
                "variable {name} is defined twice",
                name = v.name.as_str()
            )));
        }
        let value = match v.kind {
            VariableKind::Plain => {
                let value = v.value.clone().unwrap_or_default();
                if value.chars().count() > MAX_PLAIN_VALUE_CHARS {
                    return Err(invalid(text!(
                        "errors.config.valueTooLong",
                        "the value of {name} is longer than {max} characters",
                        name = v.name.as_str(),
                        max = MAX_PLAIN_VALUE_CHARS
                    )));
                }
                Some(value)
            }
            VariableKind::Secret => {
                if v.value.is_some() {
                    return Err(invalid(text!(
                        "errors.config.secretWithValue",
                        "secret variable {name} cannot have a plain value",
                        name = v.name.as_str()
                    )));
                }
                None
            }
        };
        out.push(Variable {
            name: v.name.clone(),
            kind: v.kind,
            value,
        });
    }
    Ok(out)
}

/// Lowercase hyphenated only: keychain accounts are built from ids, and some keychains compare
/// them case-insensitively.
pub(crate) fn is_canonical_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id)
}

/// Collections from `id` up to the scope root, `id` included when it is a collection.
/// `None` when a parent is missing, is not a collection, or the chain is longer than
/// `MAX_DEPTH` (which also stops a loop).
pub(crate) fn collection_chain<'a>(
    by_id: &HashMap<&str, &'a Node>,
    id: Option<&str>,
) -> Option<Vec<&'a Node>> {
    let mut out = Vec::new();
    let mut next = id;
    while let Some(id) = next {
        let node = *by_id.get(id)?;
        if !node.is_collection() || out.len() >= MAX_DEPTH {
            return None;
        }
        out.push(node);
        next = node.parent_id();
    }
    Some(out)
}

/// The environments of one project: count, names (as stored by the mutations: trimmed, 1..=100
/// chars, unique case-insensitively), variables, and an active id among its own.
fn environments(p: &Project) -> Result<(), Text> {
    let invalid = || {
        text!(
            "errors.config.structureEnvironments",
            "project {id} has invalid environments",
            id = p.id.as_str()
        )
    };
    if p.environments.len() > MAX_ENVIRONMENTS {
        return Err(invalid());
    }
    for (i, e) in p.environments.iter().enumerate() {
        let named = name(&e.name).is_ok_and(|n| n == e.name);
        if !named
            || p.environments[..i]
                .iter()
                .any(|o| same_name(&o.name, &e.name))
            || variables(&e.variables).is_err()
        {
            return Err(invalid());
        }
    }
    if p.active_environment_id
        .as_deref()
        .is_some_and(|a| p.environment(a).is_none())
    {
        return Err(invalid());
    }
    Ok(())
}

/// Structural invariants of a data file, limits included; name rules are checked by the
/// mutations. Linear in the number of nodes (chains are at most `MAX_DEPTH` long).
pub(crate) fn structure(cfg: &ConfigFile) -> Result<(), Text> {
    if cfg.nodes.len() > MAX_NODES {
        return Err(text!(
            "errors.config.structureTooManyNodes",
            "more than {max} nodes",
            max = MAX_NODES
        ));
    }
    let mut ids = HashSet::new();
    let mut add = |id: &str| -> Result<(), Text> {
        if !is_canonical_id(id) {
            return Err(text!(
                "errors.config.structureIdNotCanonical",
                "an id is not a canonical UUID"
            ));
        }
        if !ids.insert(id.to_string()) {
            return Err(text!(
                "errors.config.structureIdTwice",
                "id {id} is used twice",
                id = id
            ));
        }
        Ok(())
    };
    for p in &cfg.projects {
        add(&p.id)?;
    }
    // Environment ids share the id space: a crafted file must not make one project's active
    // environment resolve to another project's, nor alias keychain accounts.
    for p in &cfg.projects {
        for e in &p.environments {
            add(&e.id)?;
        }
    }
    for p in &cfg.projects {
        environments(p)?;
    }
    let projects: HashSet<&str> = cfg.projects.iter().map(|p| p.id.as_str()).collect();
    for n in &cfg.nodes {
        add(n.id())?;
        if let Some(h) = n.as_host() {
            saved_tunnels(h).map_err(|e| crate::text::Localized::text(&e))?;
        }
        if let Some(c) = n.as_command() {
            command_limits(&c.text, c.description.as_deref())
                .map_err(|e| crate::text::Localized::text(&e))?;
        }
    }
    let by_id: HashMap<&str, &Node> = cfg.nodes.iter().map(|n| (n.id(), n)).collect();
    let invalid_parent = |id: &str| {
        text!(
            "errors.config.structureInvalidParent",
            "node {id} has an invalid parent",
            id = id
        )
    };
    for n in &cfg.nodes {
        if let Some(p) = n.project_id()
            && !projects.contains(p)
        {
            return Err(text!(
                "errors.config.structureMissingProject",
                "node {id} refers to a missing project",
                id = n.id()
            ));
        }
        let Some(parent) = n.parent_id() else {
            continue;
        };
        let chain = collection_chain(&by_id, Some(parent)).ok_or_else(|| invalid_parent(n.id()))?;
        if chain
            .iter()
            .any(|c| c.project_id() != n.project_id() || c.id() == n.id())
        {
            return Err(invalid_parent(n.id()));
        }
        if n.is_collection() && chain.len() >= MAX_DEPTH {
            return Err(text!(
                "errors.config.structureTooDeep",
                "collection {id} is nested too deep",
                id = n.id()
            ));
        }
    }
    Ok(())
}

/// The host a request in `project_id` is sent through: a host of that same scope.
pub(crate) fn via_host(
    cfg: &crate::config::ConfigFile,
    project_id: Option<&str>,
    host_id: &str,
) -> Result<(), ConfigError> {
    let host = cfg.host(host_id).ok_or(ConfigError::NotFound("host"))?;
    if host.project_id.as_deref() != project_id {
        return Err(invalid(text!(
            "errors.config.viaHostScope",
            "a request can only be sent through a host of its own project"
        )));
    }
    Ok(())
}
