use std::fmt;

use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroizing;

pub const MASK: &str = "••••••";
/// Shorter values are masked where Rust put them, but not searched for in what the server
/// sends: they would hide unrelated text.
pub const MIN_SEARCHED_CHARS: usize = 4;

struct Pattern {
    text: Zeroizing<String>,
    /// `text` with the hex digits of its `%XX` and `\uXXXX` escapes in upper case, when it
    /// has any: matched against the text folded the same way.
    folded: Option<Zeroizing<String>>,
    name: String,
}

/// Hides the secret values a request sent wherever they come back: raw, percent-encoded
/// (form, `url` query and path sets, partial and full encodings), JSON-escaped and, for
/// Basic, the Base64 of `user:password`. Escapes match in any case.
#[derive(Default)]
pub struct Redactor {
    patterns: Vec<Pattern>,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Redactor({} patterns)", self.patterns.len())
    }
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// What the `url` crate leaves alone in a query (`special` adds `'`) or a path.
fn url_query(b: u8, special: bool) -> bool {
    !(b < 0x20 || b == 0x7f || matches!(b, b' ' | b'"' | b'#' | b'<' | b'>'))
        && !(special && b == b'\'')
}

fn url_path(b: u8) -> bool {
    url_query(b, false) && !matches!(b, b'`' | b'?' | b'{' | b'}')
}

/// Bytes outside `keep` (and every non-ASCII byte) as `%XX`; `plus` writes a space as `+`.
fn encode(raw: &str, keep: impl Fn(u8) -> bool, plus: bool) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(raw.len() * 3));
    for b in raw.bytes() {
        if plus && b == b' ' {
            out.push('+');
        } else if b.is_ascii() && keep(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 15)] as char);
        }
    }
    out
}

fn push_unicode(out: &mut String, unit: u16) {
    out.push_str("\\u");
    for shift in [12, 8, 4, 0] {
        out.push(HEX[usize::from((unit >> shift) & 15)] as char);
    }
}

/// A JSON string body: `"` and `\` escaped, controls as `\n`-style or `\u00XX`; `slash`
/// writes `/` as `\/`, `ascii` every non-ASCII character as `\uXXXX` (surrogate pairs past
/// the BMP).
fn json(raw: &str, slash: bool, ascii: bool) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(raw.len() * 6));
    for c in raw.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' if slash => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => push_unicode(&mut out, c as u16),
            c if ascii && !c.is_ascii() => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    push_unicode(&mut out, *u);
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Upper-cases the hex digits of every `%XX` and `\uXXXX`. Only ASCII letters change, so
/// byte offsets stay the same as in `text`.
fn fold(text: &str) -> Option<Zeroizing<String>> {
    let b = text.as_bytes();
    let mut out = Zeroizing::new(b.to_vec());
    let mut i = 0;
    while i < b.len() {
        let digits = if b[i] == b'%' {
            2
        } else if b[i] == b'\\' && b.get(i + 1) == Some(&b'u') {
            4
        } else {
            i += 1;
            continue;
        };
        let start = i + if digits == 2 { 1 } else { 2 };
        let end = start + digits;
        if end <= b.len() && b[start..end].iter().all(u8::is_ascii_hexdigit) {
            for x in &mut out[start..end] {
                x.make_ascii_uppercase();
            }
            i = end;
        } else {
            i += 1;
        }
    }
    String::from_utf8(std::mem::take(&mut *out))
        .ok()
        .map(Zeroizing::new)
}

fn has_escape(text: &str) -> bool {
    text.contains('%') || text.contains("\\u")
}

/// Sorted, non-overlapping ranges.
#[derive(Default)]
struct Ranges(Vec<(usize, usize)>);

impl Ranges {
    fn contains(&self, (s, e): (usize, usize)) -> bool {
        let i = self.0.partition_point(|r| r.0 <= s);
        i > 0 && self.0[i - 1].1 >= e
    }

    fn merge(&mut self, mut more: Vec<(usize, usize)>) {
        more.append(&mut self.0);
        more.sort_unstable();
        for (s, e) in more {
            match self.0.last_mut() {
                Some(last) if s < last.1 => last.1 = last.1.max(e),
                _ => self.0.push((s, e)),
            }
        }
    }
}

impl Redactor {
    fn add(&mut self, name: &str, text: Zeroizing<String>) {
        if text.is_empty() || self.patterns.iter().any(|p| *p.text == *text) {
            return;
        }
        let folded = if has_escape(&text) { fold(&text) } else { None };
        self.patterns.push(Pattern {
            text,
            folded,
            name: name.to_owned(),
        });
    }

    /// A secret value the request sends.
    pub fn secret(&mut self, name: &str, value: &SecretString) {
        let raw = value.expose_secret();
        if raw.chars().count() < MIN_SEARCHED_CHARS {
            return;
        }
        let form = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_');
        let component = |b: u8| unreserved(b) || matches!(b, b'!' | b'\'' | b'(' | b')' | b'*');
        let encoded = [
            encode(raw, form, true),
            encode(raw, form, false),
            encode(raw, unreserved, false),
            encode(raw, |b| unreserved(b) || b == b'/', false),
            encode(raw, component, false),
            encode(raw, |b| url_query(b, false), false),
            encode(raw, |b| url_query(b, true), false),
            encode(raw, url_path, false),
            encode(raw, |b| url_path(b) && !matches!(b, b'/' | b'%'), false),
            encode(
                raw,
                |b| url_path(b) && !matches!(b, b'/' | b'%' | b'\\'),
                false,
            ),
        ];
        self.add(name, Zeroizing::new(raw.to_owned()));
        for (slash, ascii) in [(false, false), (true, false), (false, true), (true, true)] {
            self.add(name, json(raw, slash, ascii));
        }
        for e in encoded {
            if e.contains('/') {
                self.add(name, json(&e, true, false));
            }
            self.add(name, e);
        }
        self.sort();
    }

    /// The Base64 of a Basic `user:password` pair, under the password's name.
    pub fn basic(&mut self, name: &str, encoded: Zeroizing<String>) {
        self.add(name, encoded);
        self.sort();
    }

    fn sort(&mut self) {
        // Longest first: a value that contains another is masked whole.
        self.patterns
            .sort_by_key(|p| std::cmp::Reverse(p.text.len()));
    }

    /// The ranges of `text` holding a pattern, and the names of the patterns met outside a
    /// longer one. Each pattern is one substring search over `text` (and over its folded
    /// copy when the pattern has escapes): linear in the text for each pattern.
    fn ranges(&self, text: &str) -> (Ranges, Vec<String>) {
        let mut covered = Ranges::default();
        let mut found: Vec<String> = Vec::new();
        let folded = if self.patterns.iter().any(|p| p.folded.is_some()) && has_escape(text) {
            fold(text)
        } else {
            None
        };
        for p in &self.patterns {
            let len = p.text.len();
            let mut hits: Vec<(usize, usize)> = text
                .match_indices(p.text.as_str())
                .map(|(i, _)| (i, i + len))
                .collect();
            if let (Some(f), Some(pf)) = (&folded, &p.folded) {
                hits.extend(f.match_indices(pf.as_str()).map(|(i, _)| (i, i + len)));
            }
            if hits.is_empty() {
                continue;
            }
            if hits.iter().any(|h| !covered.contains(*h)) && !found.contains(&p.name) {
                found.push(p.name.clone());
            }
            covered.merge(hits);
        }
        (covered, found)
    }

    /// Masks every pattern in `text`; returns the names found, in pattern order, once each.
    pub fn redact(&self, text: &mut String) -> Vec<String> {
        if self.patterns.is_empty() {
            return Vec::new();
        }
        let (covered, found) = self.ranges(text);
        if covered.0.is_empty() {
            return found;
        }
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for (s, e) in covered.0 {
            out.push_str(&text[at..s]);
            out.push_str(MASK);
            at = e;
        }
        out.push_str(&text[at..]);
        *text = out;
        found
    }

    /// `text` masked, and whether anything was.
    pub fn redacted(&self, text: &str) -> (String, Vec<String>) {
        let mut t = text.to_owned();
        let found = self.redact(&mut t);
        (t, found)
    }

    /// Moves a cut at byte `cut` of `text` past any pattern that crosses it, so a cut never
    /// leaves the start of a value behind unmasked.
    pub fn extend_cut(&self, text: &str, cut: usize) -> usize {
        let (covered, _) = self.ranges(text);
        covered
            .0
            .iter()
            .find(|(s, e)| *s < cut && cut < *e)
            .map_or(cut, |(_, e)| *e)
    }

    /// The longest pattern in bytes, so a cut never keeps part of a value unmasked.
    pub fn longest(&self) -> usize {
        self.patterns.first().map_or(0, |p| p.text.len())
    }
}

#[cfg(test)]
#[path = "redact_tests.rs"]
mod tests;
