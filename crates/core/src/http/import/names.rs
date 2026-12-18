//! Shared pieces of the two parsers: templates, variable names, what counts as sensitive.

use secrecy::{ExposeSecret, SecretString};

use super::{
    CredentialSource, Imported, ImportedVariable, MAX_NOTICES, Notice, NoticeKind, VarState,
};
use crate::config::{Variable, VariableKind};
use crate::vars::MAX_NAME_CHARS;

/// Text as a template: every `$` is doubled, so it reaches the server as it was written.
pub(super) fn literal(text: &str) -> String {
    text.replace('$', "$$")
}

/// A valid variable name from any text.
pub(super) fn sanitize_var(raw: &str) -> String {
    let mut out: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_NAME_CHARS)
        .collect();
    if !out
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
    {
        out.insert(0, '_');
        out.truncate(MAX_NAME_CHARS);
    }
    out
}

/// `X-Api-Key` -> `x_api_key`.
pub(super) fn slug(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let out = out.trim_matches('_');
    if out.is_empty() {
        "secret".to_owned()
    } else {
        sanitize_var(out)
    }
}

/// Names whose values are credentials. A match turns a literal value into a secret variable.
/// Separators and case do not matter: `Ocp-Apim-Subscription-Key`, `app_key`, `x_pwd`.
pub(super) fn is_sensitive_name(name: &str) -> bool {
    const ENDS: [&str; 5] = ["key", "pass", "pwd", "secret", "token"];
    const HAS: [&str; 10] = [
        "jwt",
        "session",
        "auth",
        "credential",
        "password",
        "passwd",
        "passphrase",
        "cookie",
        "signature",
        "bearer",
    ];
    let flat: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    flat == "sig" || ENDS.iter().any(|e| flat.ends_with(e)) || HAS.iter().any(|h| flat.contains(h))
}

/// A body text that looks like it holds a credential, for a warning only.
pub(super) fn body_looks_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "password", "secret", "token", "api_key", "apikey", "api-key",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

/// `%XX` and `+` decoded as in a form; text that is not valid UTF-8 afterwards is returned as
/// it was.
pub(super) fn decode_form(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len()
                && hex(bytes[i + 1]).is_some()
                && hex(bytes[i + 2]).is_some() =>
            {
                out.push(hex(bytes[i + 1]).unwrap_or(0) * 16 + hex(bytes[i + 2]).unwrap_or(0));
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Splits `a=1&b=2` into decoded pairs; empty pieces are dropped.
pub(super) fn pairs(text: &str) -> Vec<(String, String)> {
    text.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((n, v)) => (decode_form(n), decode_form(v)),
            None => (decode_form(p), String::new()),
        })
        .collect()
}

/// The notices, variables and names collected while a parser runs.
pub(super) struct Collector {
    pub(super) existing: Vec<Variable>,
    pub(super) out: Imported,
}

impl Collector {
    pub(super) fn new(existing: &[Variable]) -> Self {
        Self {
            existing: existing.to_vec(),
            out: Imported::default(),
        }
    }

    pub(super) fn notice(&mut self, kind: NoticeKind, place: &str, detail: &str) {
        if self.out.notices.len() >= MAX_NOTICES {
            self.out.notices_more += 1;
            return;
        }
        self.out.notices.push(Notice {
            kind,
            place: place.to_owned(),
            detail: detail.to_owned(),
        });
    }

    fn taken(&self, name: &str) -> bool {
        let same = |n: &str| n.eq_ignore_ascii_case(name);
        self.existing.iter().any(|v| same(&v.name))
            || self.out.variables.iter().any(|v| same(&v.name))
    }

    /// A secret variable for a literal credential, named after `base`. The same literal under
    /// the same base name reuses its variable.
    pub(super) fn secret_literal(
        &mut self,
        base: &str,
        value: &str,
        source: CredentialSource,
        field: &str,
        place: &str,
    ) -> String {
        let base = sanitize_var(base);
        for v in &self.out.variables {
            if v.kind == VariableKind::Secret
                && v.source == source
                && v.field == field
                && v.name.starts_with(&base)
                && v.secret
                    .as_ref()
                    .is_some_and(|s| s.expose_secret() == value)
            {
                return v.name.clone();
            }
        }
        let mut name = base.clone();
        let mut n = 2;
        while self.taken(&name) {
            let suffix = format!("_{n}");
            let keep = MAX_NAME_CHARS.saturating_sub(suffix.len());
            name = format!("{}{suffix}", base.chars().take(keep).collect::<String>());
            n += 1;
        }
        self.out.variables.push(ImportedVariable {
            name: name.clone(),
            kind: VariableKind::Secret,
            value: None,
            secret: Some(SecretString::from(value.to_owned())),
            state: VarState::New,
            place: place.to_owned(),
            source,
            field: field.to_owned(),
        });
        name
    }
}
