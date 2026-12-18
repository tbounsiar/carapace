//! A pasted curl command (bash, Windows cmd and PowerShell quoting) as one request.

use super::names::{
    Collector, body_looks_secret, decode_form, is_sensitive_name, literal, pairs, slug,
};
use super::{CredentialSource, ImportError, Imported, MAX_CURL_BYTES, NoticeKind};
use crate::config::model::{
    HttpMethod, Part, PartKind, RequestAuth, RequestBody, RequestDefinition, Row,
};
use crate::config::validate::{MAX_TIMEOUT_SECS, MIN_TIMEOUT_SECS};
use crate::config::{TreeNode, Variable};

const MAX_TOKENS: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialect {
    Bash,
    Cmd,
    PowerShell,
}

fn detect(text: &str) -> Dialect {
    if text.contains("^\"") || text.contains("^\n") || text.contains("^\r\n") {
        Dialect::Cmd
    } else if text.contains("`\n")
        || text.contains("`\r\n")
        || text.contains("`\"")
        || text.trim_start().starts_with("curl.exe")
    {
        Dialect::PowerShell
    } else {
        Dialect::Bash
    }
}

/// cmd: a caret makes the next character literal and a caret before a line break joins lines.
fn unescape_cmd(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '^' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\r') => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            Some('\n') => out.push(' '),
            Some(next) => out.push(next),
            None => {}
        }
    }
    out
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

fn hex_digits(chars: &mut Chars<'_>, max: usize) -> char {
    let mut v = 0u32;
    for _ in 0..max {
        match chars.peek().and_then(|c| c.to_digit(16)) {
            Some(d) => {
                v = v * 16 + d;
                chars.next();
            }
            None => break,
        }
    }
    char::from_u32(v).unwrap_or('\u{fffd}')
}

/// The body of a bash `$'...'` string, after its opening quote.
fn ansi_c(chars: &mut Chars<'_>) -> Option<String> {
    let mut out = String::new();
    loop {
        match chars.next()? {
            '\'' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                'x' => out.push(hex_digits(chars, 2)),
                'u' => out.push(hex_digits(chars, 4)),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            },
            c => out.push(c),
        }
    }
}

fn skip_line_break(chars: &mut Chars<'_>) {
    if chars.peek() == Some(&'\n') {
        chars.next();
    }
}

fn tokenize(text: &str, dialect: Dialect) -> Result<Vec<String>, ImportError> {
    let text = if dialect == Dialect::Cmd {
        unescape_cmd(text)
    } else {
        text.to_owned()
    };
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut cur));
                    in_token = false;
                    if tokens.len() > MAX_TOKENS {
                        return Err(ImportError::TooLarge);
                    }
                }
            }
            '\'' => {
                in_token = true;
                loop {
                    match chars.next() {
                        None => return Err(ImportError::UnbalancedQuote),
                        Some('\'') => {
                            if dialect == Dialect::PowerShell && chars.peek() == Some(&'\'') {
                                chars.next();
                                cur.push('\'');
                            } else {
                                break;
                            }
                        }
                        Some(c) => cur.push(c),
                    }
                }
            }
            '"' => {
                in_token = true;
                loop {
                    match chars.next() {
                        None => return Err(ImportError::UnbalancedQuote),
                        Some('"') => {
                            if dialect == Dialect::PowerShell && chars.peek() == Some(&'"') {
                                chars.next();
                                cur.push('"');
                            } else {
                                break;
                            }
                        }
                        Some('\\') => match (dialect, chars.peek().copied()) {
                            (Dialect::PowerShell, _) => cur.push('\\'),
                            (_, Some('"')) => {
                                chars.next();
                                cur.push('"');
                            }
                            (Dialect::Bash, Some(next @ ('\\' | '$' | '`'))) => {
                                chars.next();
                                cur.push(next);
                            }
                            (Dialect::Bash, Some('\n')) => {
                                chars.next();
                            }
                            (Dialect::Bash, Some('\r')) => {
                                chars.next();
                                skip_line_break(&mut chars);
                            }
                            _ => cur.push('\\'),
                        },
                        Some('`') if dialect == Dialect::PowerShell => match chars.next() {
                            Some('n') => cur.push('\n'),
                            Some('t') => cur.push('\t'),
                            Some('r') => cur.push('\r'),
                            Some(other) => cur.push(other),
                            None => return Err(ImportError::UnbalancedQuote),
                        },
                        Some(c) => cur.push(c),
                    }
                }
            }
            '$' if dialect == Dialect::Bash && chars.peek() == Some(&'\'') => {
                chars.next();
                in_token = true;
                cur.push_str(&ansi_c(&mut chars).ok_or(ImportError::UnbalancedQuote)?);
            }
            '\\' if dialect == Dialect::Bash => match chars.next() {
                Some('\n') | None => {}
                Some('\r') => skip_line_break(&mut chars),
                Some(other) => {
                    in_token = true;
                    cur.push(other);
                }
            },
            '`' if dialect == Dialect::PowerShell => match chars.next() {
                Some('\n') | None => {}
                Some('\r') => skip_line_break(&mut chars),
                Some(other) => {
                    in_token = true;
                    cur.push(other);
                }
            },
            c => {
                in_token = true;
                cur.push(c);
            }
        }
    }
    if in_token {
        tokens.push(cur);
    }
    Ok(tokens)
}

/// Long options that take a value this import does not use: the value is skipped.
const SKIP_WITH_VALUE_LONG: &[&str] = &[
    "output",
    "proxy",
    "cert",
    "key",
    "cacert",
    "capath",
    "resolve",
    "connect-timeout",
    "retry",
    "retry-delay",
    "retry-max-time",
    "limit-rate",
    "upload-file",
    "write-out",
    "config",
    "range",
    "max-redirs",
    "interface",
    "proxy-user",
    "cert-type",
    "key-type",
    "pass",
    "dump-header",
    "trace",
    "trace-ascii",
    "connect-to",
    "max-filesize",
    "keepalive-time",
    "unix-socket",
    "cookie-jar",
    "continue-at",
    "ciphers",
    "tls-max",
    "proxy-header",
    "noproxy",
    "time-cond",
    "speed-limit",
    "speed-time",
    "dns-servers",
    "doh-url",
    "local-port",
    "quote",
    "request-target",
    "variable",
];

/// Short options that take a value this import does not use.
const SKIP_WITH_VALUE_SHORT: &[char] = &[
    'o', 'x', 'E', 'c', 'T', 'w', 'K', 'r', 'y', 'Y', 'z', 'C', 'Q', 'P', 't', 'U', 'D',
];

/// Options that take no value and change nothing this import keeps.
const QUIET_LONG: &[&str] = &[
    "location",
    "location-trusted",
    "compressed",
    "silent",
    "show-error",
    "verbose",
    "fail",
    "include",
    "globoff",
    "basic",
    "http1.0",
    "http1.1",
    "http2",
    "http2-prior-knowledge",
    "no-buffer",
    "progress-bar",
    "fail-with-body",
    "tcp-nodelay",
    "path-as-is",
    "ipv4",
    "ipv6",
    "no-keepalive",
    "raw",
    "remote-name",
    "remote-header-name",
    "no-progress-meter",
];

#[derive(Default)]
struct Opts {
    method: Option<String>,
    urls: Vec<String>,
    headers: Vec<String>,
    data: Vec<String>,
    data_urlencode: Vec<(String, String)>,
    forms: Vec<(String, String)>,
    user: Option<String>,
    bearer: Option<String>,
    cookie: Option<String>,
    get: bool,
    head: bool,
    json: bool,
    insecure: bool,
    timeout: Option<u32>,
    auth_unsupported: Option<String>,
    ignored: Vec<String>,
    files: bool,
    file_parts: usize,
}

fn seconds(value: Option<String>) -> Option<u32> {
    value
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0 && *s <= f64::from(MAX_TIMEOUT_SECS))
        .map(|s| s.ceil() as u32)
        .filter(|s| (MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(s))
}

impl Opts {
    fn add_data(&mut self, d: String) {
        if d.starts_with('@') {
            self.files = true;
        } else {
            self.data.push(d);
        }
    }

    fn add_form(&mut self, field: String, literal_value: bool) {
        match field.split_once('=') {
            Some((_, v)) if !literal_value && (v.starts_with('@') || v.starts_with('<')) => {
                self.file_parts += 1;
            }
            Some((n, v)) => {
                let v = if literal_value {
                    v
                } else {
                    v.split(";type=").next().unwrap_or(v)
                };
                self.forms.push((n.to_owned(), v.to_owned()));
            }
            None => {}
        }
    }

    fn add_urlencode(&mut self, d: String) {
        match d.split_once('=') {
            Some((n, v)) => self.data_urlencode.push((n.to_owned(), v.to_owned())),
            None if d.contains('@') => self.files = true,
            None => self.data_urlencode.push((String::new(), d)),
        }
    }
}

fn parse_options(tokens: &[String]) -> Opts {
    let mut o = Opts::default();
    let mut i = 1;
    while i < tokens.len() {
        let t = &tokens[i];
        if let Some(long) = t.strip_prefix("--").filter(|l| !l.is_empty()) {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (long, None),
            };
            let arg = |i: &mut usize| {
                inline.clone().or_else(|| {
                    *i += 1;
                    tokens.get(*i).cloned()
                })
            };
            match name {
                "request" => o.method = arg(&mut i),
                "url" => o.urls.extend(arg(&mut i)),
                "header" => o.headers.extend(arg(&mut i)),
                "data" | "data-binary" | "data-ascii" => {
                    if let Some(d) = arg(&mut i) {
                        o.add_data(d);
                    }
                }
                "data-raw" => o.data.extend(arg(&mut i)),
                "json" => {
                    o.json = true;
                    if let Some(d) = arg(&mut i) {
                        o.add_data(d);
                    }
                }
                "data-urlencode" => {
                    if let Some(d) = arg(&mut i) {
                        o.add_urlencode(d);
                    }
                }
                "user" => o.user = arg(&mut i),
                "form" | "form-string" => {
                    if let Some(f) = arg(&mut i) {
                        o.add_form(f, name == "form-string");
                    }
                }
                "oauth2-bearer" => o.bearer = arg(&mut i),
                "cookie" => o.cookie = arg(&mut i),
                "user-agent" => {
                    if let Some(v) = arg(&mut i) {
                        o.headers.push(format!("User-Agent: {v}"));
                    }
                }
                "referer" => {
                    if let Some(v) = arg(&mut i) {
                        o.headers.push(format!("Referer: {v}"));
                    }
                }
                "max-time" => o.timeout = seconds(arg(&mut i)),
                "get" => o.get = true,
                "head" => o.head = true,
                "insecure" => o.insecure = true,
                "digest" | "ntlm" | "negotiate" | "anyauth" => {
                    o.auth_unsupported = Some(name.to_owned());
                }
                "aws-sigv4" => {
                    arg(&mut i);
                    o.auth_unsupported = Some(name.to_owned());
                }
                n if QUIET_LONG.contains(&n) => {}
                n => {
                    if SKIP_WITH_VALUE_LONG.contains(&n) {
                        arg(&mut i);
                    }
                    o.ignored.push(format!("--{n}"));
                }
            }
            i += 1;
            continue;
        }
        if t.len() > 1 && t.starts_with('-') {
            let flags: Vec<char> = t[1..].chars().collect();
            let mut j = 0;
            while j < flags.len() {
                let f = flags[j];
                // The rest of the cluster is the value of a flag that takes one (`-XPOST`); only
                // those flags build it, so `-sssss...` is linear.
                let arg = |i: &mut usize| {
                    if j + 1 >= flags.len() {
                        *i += 1;
                        tokens.get(*i).cloned()
                    } else {
                        Some(flags[j + 1..].iter().collect::<String>())
                    }
                };
                match f {
                    'X' => {
                        o.method = arg(&mut i);
                        break;
                    }
                    'H' => {
                        o.headers.extend(arg(&mut i));
                        break;
                    }
                    'd' => {
                        if let Some(d) = arg(&mut i) {
                            o.add_data(d);
                        }
                        break;
                    }
                    'u' => {
                        o.user = arg(&mut i);
                        break;
                    }
                    'F' => {
                        if let Some(f) = arg(&mut i) {
                            o.add_form(f, false);
                        }
                        break;
                    }
                    'A' => {
                        if let Some(v) = arg(&mut i) {
                            o.headers.push(format!("User-Agent: {v}"));
                        }
                        break;
                    }
                    'e' => {
                        if let Some(v) = arg(&mut i) {
                            o.headers.push(format!("Referer: {v}"));
                        }
                        break;
                    }
                    'b' => {
                        o.cookie = arg(&mut i);
                        break;
                    }
                    'm' => {
                        o.timeout = seconds(arg(&mut i));
                        break;
                    }
                    'G' => o.get = true,
                    'I' => o.head = true,
                    'k' => o.insecure = true,
                    's' | 'S' | 'L' | 'v' | 'i' | 'f' | 'g' | '#' | 'N' | 'O' | 'J' | '4' | '6'
                    | '0' | '1' | '2' | '3' | 'q' | 'Z' | 'a' | 'B' | 'R' | 'n' | 'l' | 'p'
                    | 'j' | 'M' => {}
                    f if SKIP_WITH_VALUE_SHORT.contains(&f) => {
                        arg(&mut i);
                        o.ignored.push(format!("-{f}"));
                        break;
                    }
                    f => o.ignored.push(format!("-{f}")),
                }
                j += 1;
            }
            i += 1;
            continue;
        }
        o.urls.push(t.clone());
        i += 1;
    }
    o
}

struct Url {
    base: String,
    query: Vec<(String, String)>,
    user: Option<(String, Option<String>)>,
}

/// The URL without its query, fragment and user info; those are returned apart. A URL without
/// a scheme is `http://`, as curl reads it.
fn split_url(raw: &str) -> Url {
    let raw = raw.trim();
    let raw = raw.split('#').next().unwrap_or(raw);
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let (head, query) = match with_scheme.split_once('?') {
        Some((h, q)) => (h.to_owned(), pairs(q)),
        None => (with_scheme, Vec::new()),
    };
    let (scheme, rest) = head.split_once("://").unwrap_or(("http", &head));
    let (authority, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    let (user, host) = match authority.rsplit_once('@') {
        Some((info, host)) => {
            let user = match info.split_once(':') {
                Some((u, p)) => (decode_form(u), Some(decode_form(p))),
                None => (decode_form(info), None),
            };
            (Some(user), host)
        }
        None => (None, authority),
    };
    Url {
        base: format!("{scheme}://{host}{path}"),
        query,
        user,
    }
}

fn method_of(name: &str) -> Result<HttpMethod, ImportError> {
    Ok(match name.trim().to_ascii_uppercase().as_str() {
        "GET" => HttpMethod::Get,
        "POST" => HttpMethod::Post,
        "PUT" => HttpMethod::Put,
        "PATCH" => HttpMethod::Patch,
        "DELETE" => HttpMethod::Delete,
        "HEAD" => HttpMethod::Head,
        "OPTIONS" => HttpMethod::Options,
        other => return Err(ImportError::UnsupportedMethod(other.to_owned())),
    })
}

fn is_curl(first: Option<&String>) -> bool {
    first.is_some_and(|t| {
        let name = t
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(t)
            .to_ascii_lowercase();
        name == "curl" || name == "curl.exe"
    })
}

/// One row; a sensitive name with a value becomes a reference to a secret variable.
fn row(c: &mut Collector, name: &str, value: &str, source: CredentialSource) -> Row {
    let value = if !value.is_empty() && is_sensitive_name(name) {
        let var = c.secret_literal(&slug(name), value, source, name, "");
        format!("${{{var}}}")
    } else {
        literal(value)
    };
    Row {
        name: literal(name),
        value,
        enabled: true,
    }
}

fn reference(var: &str) -> String {
    format!("${{{var}}}")
}

fn basic(c: &mut Collector, user: &str, pass: Option<&str>) -> RequestAuth {
    RequestAuth::Basic {
        username: literal(user),
        password: pass.filter(|p| !p.is_empty()).map(|p| {
            reference(&c.secret_literal(
                "basic_password",
                p,
                CredentialSource::BasicPassword,
                "",
                "",
            ))
        }),
    }
}

pub fn parse_curl(input: &str, existing: &[Variable]) -> Result<Imported, ImportError> {
    if input.len() > MAX_CURL_BYTES {
        return Err(ImportError::TooLarge);
    }
    let input = input.trim_start_matches('\u{feff}').trim();
    if input.is_empty() {
        return Err(ImportError::Empty);
    }
    let tokens = tokenize(input, detect(input))?;
    if !is_curl(tokens.first()) {
        return Err(ImportError::NotCurl);
    }
    let o = parse_options(&tokens);
    let first_url = o.urls.first().ok_or(ImportError::NoUrl)?;
    let url = split_url(first_url);
    let mut c = Collector::new(existing);

    let has_body = !o.data.is_empty() || !o.data_urlencode.is_empty() || !o.forms.is_empty();
    let method = match &o.method {
        Some(m) => method_of(m)?,
        None if o.head => HttpMethod::Head,
        None if (has_body && !o.get) || o.json => HttpMethod::Post,
        None => HttpMethod::Get,
    };

    if o.urls.len() > 1 {
        c.notice(NoticeKind::MultipleUrls, "", "");
    }
    if o.insecure {
        c.notice(NoticeKind::InsecureTls, "", "-k");
    }
    if let Some(a) = &o.auth_unsupported {
        c.notice(NoticeKind::UnsupportedAuth, "", a);
    }
    if o.files {
        c.notice(NoticeKind::FileBody, "", "");
    }
    for _ in 0..o.file_parts {
        c.notice(NoticeKind::FilePart, "", "");
    }
    for flag in &o.ignored {
        c.notice(NoticeKind::IgnoredOption, "", flag);
    }

    let mut query: Vec<Row> = url
        .query
        .iter()
        .map(|(n, v)| row(&mut c, n, v, CredentialSource::Query))
        .collect();

    // Auth: -u wins over --oauth2-bearer, then the URL's user info, then an Authorization header.
    let mut auth = RequestAuth::None;
    if o.auth_unsupported.is_none() {
        if let Some(u) = &o.user {
            let (name, pass) = match u.split_once(':') {
                Some((n, p)) => (n, Some(p)),
                None => (u.as_str(), None),
            };
            auth = basic(&mut c, name, pass);
        } else if let Some(t) = o.bearer.as_deref().filter(|t| !t.is_empty()) {
            let var = c.secret_literal("bearer_token", t, CredentialSource::Bearer, "", "");
            auth = RequestAuth::Bearer {
                token: Some(reference(&var)),
            };
        } else if let Some((name, pass)) = &url.user {
            auth = basic(&mut c, name, pass.as_deref());
        }
    }

    let mut headers: Vec<Row> = Vec::new();
    let mut content_type: Option<String> = None;
    for h in &o.headers {
        let Some((name, value)) = h.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() || value.is_empty() {
            continue;
        }
        match name.to_ascii_lowercase().as_str() {
            "content-length" | "transfer-encoding" => {
                c.notice(NoticeKind::IgnoredHeader, "", name);
                continue;
            }
            "content-type" => {
                content_type = Some(value.to_owned());
                continue;
            }
            "authorization" if auth == RequestAuth::None && o.auth_unsupported.is_none() => {
                let (scheme, rest) = value.split_once(' ').unwrap_or((value, ""));
                let rest = rest.trim();
                if scheme.eq_ignore_ascii_case("bearer") && !rest.is_empty() {
                    let var =
                        c.secret_literal("bearer_token", rest, CredentialSource::Bearer, "", "");
                    auth = RequestAuth::Bearer {
                        token: Some(reference(&var)),
                    };
                    continue;
                }
                if scheme.eq_ignore_ascii_case("basic")
                    && let Some(decoded) = data_encoding::BASE64
                        .decode(rest.as_bytes())
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                    && let Some((u, p)) = decoded.split_once(':')
                {
                    auth = basic(&mut c, u, Some(p));
                    continue;
                }
            }
            _ => {}
        }
        headers.push(row(&mut c, name, value, CredentialSource::Header));
    }
    if let Some(cookie) = o.cookie.as_deref().filter(|v| v.contains('=')) {
        let var = c.secret_literal("cookie", cookie, CredentialSource::Cookie, "Cookie", "");
        headers.push(Row {
            name: "Cookie".to_owned(),
            value: reference(&var),
            enabled: true,
        });
    }

    let mut data_rows: Vec<(String, String)> = o.data.iter().flat_map(|d| pairs(d)).collect();
    data_rows.extend(o.data_urlencode.iter().cloned());
    let raw_data = o.data.join("&");
    let ct_lower = content_type.as_deref().unwrap_or("").to_ascii_lowercase();
    let json_body = ct_lower.contains("json") || o.json;
    let body = if !o.forms.is_empty() {
        let parts = o
            .forms
            .iter()
            .map(|(n, v)| {
                let r = row(&mut c, n, v, CredentialSource::Part);
                Part {
                    kind: PartKind::Text,
                    name: r.name,
                    value: r.value,
                    enabled: true,
                }
            })
            .collect();
        RequestBody::Multipart { parts }
    } else if o.get && !data_rows.is_empty() {
        for (n, v) in &data_rows {
            let r = row(&mut c, n, v, CredentialSource::Query);
            query.push(r);
        }
        RequestBody::None
    } else if !has_body {
        RequestBody::None
    } else if json_body && o.data_urlencode.is_empty() {
        if body_looks_secret(&raw_data) {
            c.notice(NoticeKind::PossibleSecretInBody, "", "");
        }
        if serde_json::from_str::<serde_json::Value>(&raw_data).is_ok() {
            RequestBody::Json {
                text: literal(&raw_data),
            }
        } else {
            RequestBody::Raw {
                text: literal(&raw_data),
                content_type: literal(content_type.as_deref().unwrap_or("application/json")),
            }
        }
    } else if (content_type.is_none() || ct_lower.contains("x-www-form-urlencoded"))
        && !raw_data.trim_start().starts_with(['{', '['])
        && !data_rows.is_empty()
        && o.data
            .iter()
            .flat_map(|d| d.split('&'))
            .filter(|p| !p.is_empty())
            .all(|p| p.contains('='))
    {
        let fields = data_rows
            .iter()
            .map(|(n, v)| row(&mut c, n, v, CredentialSource::Form))
            .collect();
        RequestBody::Form { fields }
    } else {
        if body_looks_secret(&raw_data) {
            c.notice(NoticeKind::PossibleSecretInBody, "", "");
        }
        RequestBody::Raw {
            text: literal(&raw_data),
            content_type: literal(
                content_type
                    .as_deref()
                    .unwrap_or("application/x-www-form-urlencoded"),
            ),
        }
    };
    // Every body kind sets its own content type; one without a body keeps the header.
    if matches!(body, RequestBody::None)
        && let Some(ct) = &content_type
    {
        headers.push(Row {
            name: "Content-Type".to_owned(),
            value: literal(ct),
            enabled: true,
        });
    }
    if o.json {
        headers.push(Row {
            name: "Accept".to_owned(),
            value: "application/json".to_owned(),
            enabled: true,
        });
    }

    let mut definition = RequestDefinition {
        method,
        url: literal(&url.base),
        query,
        headers,
        body,
        auth,
        ..Default::default()
    };
    if let Some(timeout) = o.timeout {
        definition.settings.timeout_secs = timeout;
    }
    crate::config::validate::request_definition(&definition)
        .map_err(|_| ImportError::InvalidRequest)?;

    let shown = url
        .base
        .split_once("://")
        .map_or(url.base.as_str(), |(_, rest)| rest);
    let name: String = format!("{} {shown}", method.as_str())
        .chars()
        .take(100)
        .collect();
    c.out.requests = 1;
    c.out.tree = vec![TreeNode::Request { name, definition }];
    Ok(c.out)
}
