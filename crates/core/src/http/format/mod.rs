//! Pretty-printing of HTTP bodies by format. A formatter only moves whitespace between
//! tokens; anything it cannot parse, or that would change more than whitespace, comes back
//! as `None` and is shown as received.

mod json;
mod markup;
mod xml;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub use json::{format_json_template, json_error_line};

/// Bodies over this size are shown as received, never reformatted.
pub const PRETTY_CAP: usize = 1024 * 1024;
/// A formatter still running after this gives up and the text stays as received.
pub const PRETTY_TIMEOUT: Duration = Duration::from_secs(2);
/// HTML and CSS nested deeper than this are not formatted: both formatters recurse.
const MAX_DEPTH: usize = 1000;
/// Stack of a formatter thread, enough for [`MAX_DEPTH`] levels in a debug build. Reserved,
/// not committed, until used.
const FORMATTER_STACK: usize = 256 * 1024 * 1024;
/// Formatter threads at once, abandoned ones included: an abandoned thread runs to its end.
const MAX_FORMATTERS: usize = 4;
/// Formatter threads still running, process-wide because a thread outlives the call that
/// gave up on it. A thread frees its slot when its formatter returns; one that never did
/// would keep it for the session (none is known to: input is capped and nesting checked).
static FORMATTERS: AtomicUsize = AtomicUsize::new(0);

/// Why a body was left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// It does not parse as the format.
    Invalid,
    /// Formatting would change more than whitespace.
    Unsafe,
    /// Too large, nested too deeply, too slow, or other bodies are still formatting.
    GaveUp,
}

/// What the whitespace check knows about the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Plain,
    /// Strings are kept character for character, and a `;` may close a block.
    Css,
    /// Quoted attribute values are kept character for character.
    Html,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Json,
    Xml,
    Html,
    Css,
    /// `application/x-www-form-urlencoded`: decoded for display, never written back.
    Form,
}

impl TextFormat {
    /// The name shown to the user; not translated.
    pub fn name(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Html => "HTML",
            Self::Css => "CSS",
            Self::Form => "form",
        }
    }

    /// Whether a request body in this format can be formatted in place.
    pub fn editable(self) -> bool {
        self != Self::Form
    }
}

/// The format of a body: its content type first, then the text itself.
pub fn detect(content_type: Option<&str>, text: &str) -> Option<TextFormat> {
    content_type
        .and_then(from_content_type)
        .or_else(|| sniff(text))
}

/// The format a content type names (`application/problem+json`, `image/svg+xml`...).
/// YAML and JavaScript have none: no maintained formatter keeps their content intact.
pub fn from_content_type(content_type: &str) -> Option<TextFormat> {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match essence.as_str() {
        "application/json" | "text/json" => Some(TextFormat::Json),
        "application/xml" | "text/xml" => Some(TextFormat::Xml),
        "text/html" => Some(TextFormat::Html),
        "text/css" => Some(TextFormat::Css),
        "application/x-www-form-urlencoded" => Some(TextFormat::Form),
        e if e.ends_with("+json") => Some(TextFormat::Json),
        e if e.ends_with("+xml") => Some(TextFormat::Xml),
        _ => None,
    }
}

/// A format guessed from the first characters: JSON, HTML or XML. The formatter still has
/// to parse the whole text, so a wrong guess shows the text as received.
pub fn sniff(text: &str) -> Option<TextFormat> {
    let start = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    if start.starts_with(['{', '[']) {
        return Some(TextFormat::Json);
    }
    if !start.starts_with('<') {
        return None;
    }
    let head: String = start
        .chars()
        .take(64)
        .collect::<String>()
        .to_ascii_lowercase();
    let html = head.starts_with("<!doctype html") || head.starts_with("<html");
    Some(if html {
        TextFormat::Html
    } else {
        TextFormat::Xml
    })
}

/// `text` formatted for display, or `None` when it is blank, over [`PRETTY_CAP`], does not
/// parse, or takes longer than [`PRETTY_TIMEOUT`].
pub fn pretty(format: TextFormat, text: &str) -> Option<String> {
    try_pretty(format, text).ok()
}

fn try_pretty(format: TextFormat, text: &str) -> Result<String, Refusal> {
    if text.len() > PRETTY_CAP {
        return Err(Refusal::GaveUp);
    }
    if text.trim().is_empty() {
        return Err(Refusal::Invalid);
    }
    match format {
        TextFormat::Json => json::pretty(text).ok_or(Refusal::Invalid),
        TextFormat::Xml => checked(text, xml::pretty(text), Mode::Plain),
        TextFormat::Form => form(text).ok_or(Refusal::Invalid),
        TextFormat::Html if markup::html_depth(text) <= MAX_DEPTH => {
            guarded(text, markup::html, Mode::Html)
        }
        TextFormat::Css if markup::css_depth(text) <= MAX_DEPTH => {
            guarded(text, markup::css, Mode::Css)
        }
        TextFormat::Html | TextFormat::Css => Err(Refusal::GaveUp),
    }
}

/// A request body formatted in place, `${name}` references kept as written.
pub fn format_template(format: TextFormat, text: &str) -> Result<String, Refusal> {
    match format {
        TextFormat::Json => format_json_template(text),
        TextFormat::Form => Err(Refusal::Invalid),
        _ => {
            let (marked, names) = mark_references(text);
            let pretty = try_pretty(format, &marked)?;
            if format == TextFormat::Html && !same_html_text(&marked, &pretty) {
                return Err(Refusal::Unsafe);
            }
            unmark_references(&pretty, &names).ok_or(Refusal::Unsafe)
        }
    }
}

fn checked(input: &str, output: Option<String>, mode: Mode) -> Result<String, Refusal> {
    let output = output.ok_or(Refusal::Invalid)?;
    if only_whitespace_added(input, &output, mode) {
        Ok(output)
    } else {
        Err(Refusal::Unsafe)
    }
}

/// Third-party formatters run on their own thread, with a large stack and a depth limit
/// checked before: a slow one is abandoned after [`PRETTY_TIMEOUT`], and a panic in one only
/// loses that result. While [`MAX_FORMATTERS`] are still running, the text stays as received.
/// The calling thread waits for the result, at most [`PRETTY_TIMEOUT`].
fn guarded(text: &str, format: fn(&str) -> Option<String>, mode: Mode) -> Result<String, Refusal> {
    if FORMATTERS.fetch_add(1, Ordering::SeqCst) >= MAX_FORMATTERS {
        FORMATTERS.fetch_sub(1, Ordering::SeqCst);
        log::warn!("body left unformatted: {MAX_FORMATTERS} formatters still running");
        return Err(Refusal::GaveUp);
    }
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            FORMATTERS.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let running = Running;
    let (tx, rx) = mpsc::channel();
    let owned = text.to_owned();
    let spawned = thread::Builder::new()
        .name("pretty".into())
        .stack_size(FORMATTER_STACK)
        .spawn(move || {
            let _running = running;
            let _ = tx.send(checked(&owned, format(&owned), mode));
        });
    // On a failed spawn the closure, and `running` with it, is dropped.
    spawned.map_err(|_| Refusal::GaveUp)?;
    match rx.recv_timeout(PRETTY_TIMEOUT) {
        Ok(out) => out,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            log::warn!(
                "body left unformatted: formatting took over {} s",
                PRETTY_TIMEOUT.as_secs()
            );
            Err(Refusal::GaveUp)
        }
        // The formatter panicked.
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Refusal::Invalid),
    }
}

/// An HTML request body is sent as written, so formatting it in place may only move
/// whitespace between tags and inside them: text, scripts and styles keep their inner
/// whitespace, and the content of `pre` and `textarea` stays byte for byte.
fn same_html_text(input: &str, output: &str) -> bool {
    fn shape(text: &str) -> Vec<String> {
        use markup::Piece;
        markup::html_pieces(text)
            .into_iter()
            .filter_map(|piece| match piece {
                Piece::Start { tag, .. } | Piece::End(tag) => Some(tag_shape(tag)),
                Piece::Other(raw) | Piece::Raw(raw) => Some(raw.to_owned()),
                Piece::Text(t) | Piece::Code(t) => {
                    let t = t.trim_matches(is_gap);
                    (!t.is_empty()).then(|| t.to_owned())
                }
            })
            .collect()
    }
    shape(input) == shape(output)
}

/// A tag with its whitespace outside attribute values taken out.
fn tag_shape(tag: &str) -> String {
    let mut out = String::with_capacity(tag.len());
    let mut quote = None;
    let mut after_eq = false;
    for c in tag.chars() {
        match quote {
            Some(q) => {
                out.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if is_gap(c) => {}
            None => {
                if after_eq && (c == '"' || c == '\'') {
                    quote = Some(c);
                }
                after_eq = c == '=';
                out.push(c);
            }
        }
    }
    out
}

/// One decoded `name = value` per line.
fn form(text: &str) -> Option<String> {
    let text = text.trim();
    let lines: Vec<String> = url::form_urlencoded::parse(text.as_bytes())
        .map(|(name, value)| format!("{name} = {value}"))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn is_gap(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0c')
}

/// Characters a formatter may put whitespace next to.
fn is_break(c: char) -> bool {
    matches!(
        c,
        '{' | '}' | '(' | ')' | '[' | ']' | '<' | '>' | ':' | ';' | ',' | '/' | '+' | '~' | '!'
    )
}

/// The same characters but ASCII whitespace, every place where the input separated two
/// characters with whitespace still separated, and new whitespace only next to punctuation
/// (never inside a word, a number, a CSS string or a quoted HTML attribute value). In CSS
/// a `;` may also close the last declaration of a block (`a{b:c}` -> `a { b: c; }`),
/// which CSS reads the same.
pub(crate) fn only_whitespace_added(input: &str, output: &str, mode: Mode) -> bool {
    let css = mode == Mode::Css;
    let exact = if mode == Mode::Html {
        markup::html_attribute_values(input)
    } else {
        Vec::new()
    };
    let mut exact = exact.into_iter().peekable();
    let mut out = output.chars().peekable();
    let mut gap_in = false;
    let mut prev: Option<char> = None;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let skip_gaps = |out: &mut std::iter::Peekable<std::str::Chars<'_>>| {
        let mut gap = false;
        while out.next_if(|o| is_gap(*o)).is_some() {
            gap = true;
        }
        gap
    };
    for (i, c) in input.char_indices() {
        while exact.next_if(|r| r.end <= i).is_some() {}
        if exact.peek().is_some_and(|r| r.contains(&i)) {
            if out.next() != Some(c) {
                return false;
            }
            prev = Some(c);
            gap_in = false;
            continue;
        }
        if let Some(q) = quote {
            // Inside a CSS string: character for character.
            if out.next() != Some(c) {
                return false;
            }
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            prev = Some(c);
            continue;
        }
        if is_gap(c) {
            gap_in = true;
            continue;
        }
        let mut gap_out = skip_gaps(&mut out);
        let mut next = out.next();
        if css && c == '}' && next == Some(';') {
            gap_out = skip_gaps(&mut out);
            next = out.next();
        }
        if next != Some(c) {
            return false;
        }
        if let Some(p) = prev {
            if gap_in && !gap_out {
                return false;
            }
            if gap_out && !gap_in && !(is_break(p) || is_break(c)) {
                return false;
            }
        }
        if css && (c == '"' || c == '\'') {
            quote = Some(c);
        }
        prev = Some(c);
        gap_in = false;
    }
    out.all(is_gap)
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

fn marker(i: usize) -> String {
    format!("carapaceref{i}x")
}

/// Each `${name}` replaced by an identifier any of the formats accepts as a word; `$$`
/// stays as written.
fn mark_references(text: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        // `$$` is a literal `$`: `$${a}` holds no reference.
        if let Some(after) = rest[at..].strip_prefix("$$") {
            out.push_str("$$");
            rest = after;
            continue;
        }
        let Some(after) = rest[at..].strip_prefix("${") else {
            out.push('$');
            rest = &rest[at + 1..];
            continue;
        };
        match after.find('}') {
            Some(end) if end > 0 && after[..end].chars().all(is_name_char) => {
                out.push_str(&marker(names.len()));
                names.push(after[..end].to_owned());
                rest = &after[end + 1..];
            }
            _ => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    (out, names)
}

/// Puts each reference back; `None` when a marker is missing or was split.
fn unmark_references(text: &str, names: &[String]) -> Option<String> {
    let mut out = text.to_owned();
    for (i, name) in names.iter().enumerate().rev() {
        let m = marker(i);
        if out.matches(&m).count() != 1 {
            return None;
        }
        out = out.replacen(&m, &format!("${{{name}}}"), 1);
    }
    Some(out)
}

#[cfg(test)]
mod tests;
