//! HTML (`markup_fmt`) and CSS (`malva`). Both are set up to keep what they can as written
//! (whitespace-sensitive HTML, doctype and hex case untouched, the text's own quote style);
//! the caller still refuses any output that changes more than whitespace.

use std::borrow::Cow;

const WIDTH: usize = 100;

/// Whether the text uses more single than double quotes.
fn prefers_single(text: &str) -> bool {
    text.matches('\'').count() > text.matches('"').count()
}

pub(super) fn html(text: &str) -> Option<String> {
    use markup_fmt::config::{
        DoctypeKeywordCase, FormatOptions, LanguageOptions, LayoutOptions, Quotes,
        WhitespaceSensitivity,
    };
    let options = FormatOptions {
        layout: LayoutOptions {
            print_width: WIDTH,
            indent_width: 2,
            ..LayoutOptions::default()
        },
        language: LanguageOptions {
            quotes: if prefers_single(text) {
                Quotes::Single
            } else {
                Quotes::Double
            },
            whitespace_sensitivity: WhitespaceSensitivity::Css,
            doctype_keyword_case: DoctypeKeywordCase::Ignore,
            format_comments: false,
            ..LanguageOptions::default()
        },
    };
    // Scripts and styles are not reformatted; markup_fmt still re-indents their lines.
    markup_fmt::format_text(text, markup_fmt::Language::Html, &options, |code, _| {
        Ok(Cow::Borrowed(code))
    })
    .ok()
}

pub(super) fn css(text: &str) -> Option<String> {
    use malva::config::{
        AttrValueQuotes, FormatOptions, HexCase, LanguageOptions, LayoutOptions, Quotes,
    };
    let options = FormatOptions {
        layout: LayoutOptions {
            print_width: WIDTH,
            indent_width: 2,
            ..LayoutOptions::default()
        },
        language: LanguageOptions {
            hex_case: HexCase::Ignore,
            quotes: if prefers_single(text) {
                Quotes::PreferSingle
            } else {
                Quotes::PreferDouble
            },
            attr_value_quotes: AttrValueQuotes::Ignore,
            format_comments: false,
            ..LanguageOptions::default()
        },
    };
    malva::format_text(text, malva::Syntax::Css, &options).ok()
}

/// Elements HTML never closes.
const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Elements `markup_fmt` reads as one block of text up to their end tag.
const RAW: [&str; 4] = ["script", "style", "pre", "textarea"];

/// One piece of an HTML text, cut the way `markup_fmt` reads it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Piece<'a> {
    /// `<name ...>`; `open` is false for void and self-closed tags.
    Start {
        tag: &'a str,
        open: bool,
    },
    End(&'a str),
    /// A comment, doctype or CDATA section.
    Other(&'a str),
    Text(&'a str),
    /// The content of a `pre` or `textarea` element.
    Raw(&'a str),
    /// The content of a `script` or `style` element.
    Code(&'a str),
}

fn tag_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'\\') || b >= 0x80
}

/// The end of a start tag whose name ends at `at`, and whether it closes itself. Attribute
/// values are quoted only right after `=`, as in `markup_fmt`.
fn start_tag_end(b: &[u8], mut at: usize) -> (usize, bool) {
    let skip_ws = |at: &mut usize| {
        while b.get(*at).is_some_and(u8::is_ascii_whitespace) {
            *at += 1;
        }
    };
    loop {
        skip_ws(&mut at);
        match b.get(at) {
            None => return (b.len(), false),
            Some(b'>') => return (at + 1, false),
            Some(b'/') if b.get(at + 1) == Some(&b'>') => return (at + 2, true),
            Some(b'/') => at += 1,
            Some(_) => {
                let name = at;
                while b
                    .get(at)
                    .is_some_and(|c| !c.is_ascii_whitespace() && !b"\"'>/=".contains(c))
                {
                    at += 1;
                }
                if at == name {
                    at += 1;
                    continue;
                }
                skip_ws(&mut at);
                if b.get(at) != Some(&b'=') {
                    continue;
                }
                at += 1;
                skip_ws(&mut at);
                match b.get(at) {
                    Some(&q @ (b'"' | b'\'')) => {
                        at = b[at + 1..]
                            .iter()
                            .position(|&c| c == q)
                            .map_or(b.len(), |p| at + 1 + p + 1);
                    }
                    _ => {
                        while b
                            .get(at)
                            .is_some_and(|c| !c.is_ascii_whitespace() && !b"\"'=<>`".contains(c))
                        {
                            at += 1;
                        }
                    }
                }
            }
        }
    }
}

/// Where the content of raw element `name` ends: at its end tag, `pre` counting nested
/// `pre` tags as `markup_fmt` does.
fn raw_end(b: &[u8], mut at: usize, name: &str) -> usize {
    let nests = name == "pre";
    let mut nested = 0usize;
    while at < b.len() {
        if b[at] != b'<' {
            at += 1;
            continue;
        }
        let end_tag = b.get(at + 1) == Some(&b'/');
        let from = at + 1 + usize::from(end_tag);
        let rest = &b[from.min(b.len())..];
        let named = rest.len() >= name.len()
            && rest[..name.len()].eq_ignore_ascii_case(name.as_bytes())
            && rest
                .get(name.len())
                .is_none_or(|c| *c == b'>' || *c == b'/' || c.is_ascii_whitespace());
        if named && end_tag {
            if nested == 0 {
                return at;
            }
            nested -= 1;
        } else if named && nests {
            nested += 1;
        }
        at += 1;
    }
    b.len()
}

fn find(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    b.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// `text` cut into tags, text and raw element content.
pub(super) fn html_pieces(text: &str) -> Vec<Piece<'_>> {
    let b = text.as_bytes();
    let mut pieces = Vec::new();
    let (mut at, mut text_from) = (0, 0);
    while at < b.len() {
        if b[at] != b'<' {
            at += 1;
            continue;
        }
        let next = b.get(at + 1).copied();
        let (piece, end, raw) = if text[at..].starts_with("<!--") {
            let end = find(b, at + 4, b"-->").map_or(b.len(), |e| e + 3);
            (Piece::Other(&text[at..end]), end, None)
        } else if text[at..].starts_with("<![CDATA[") {
            let end = find(b, at + 9, b"]]>").map_or(b.len(), |e| e + 3);
            (Piece::Other(&text[at..end]), end, None)
        } else if b.len() >= at + 9
            && b[at + 2..at + 9].eq_ignore_ascii_case(b"doctype")
            && next == Some(b'!')
            && b.get(at + 9) != Some(&b'<')
        {
            let end = find(b, at, b">").map_or(b.len(), |e| e + 1);
            (Piece::Other(&text[at..end]), end, None)
        } else if next == Some(b'/') && b.get(at + 2).copied().is_some_and(tag_name_byte) {
            let end = find(b, at, b">").map_or(b.len(), |e| e + 1);
            (Piece::End(&text[at..end]), end, None)
        } else if next.is_some_and(tag_name_byte) {
            let mut name_end = at + 1;
            while b.get(name_end).copied().is_some_and(tag_name_byte) {
                name_end += 1;
            }
            let name = text[at + 1..name_end].to_ascii_lowercase();
            let (end, self_closed) = start_tag_end(b, name_end);
            let open = !self_closed && !VOID.contains(&name.as_str());
            let raw = (open && RAW.contains(&name.as_str())).then_some(name);
            (
                Piece::Start {
                    tag: &text[at..end],
                    open,
                },
                end,
                raw,
            )
        } else {
            at += 1;
            continue;
        };
        if text_from < at {
            pieces.push(Piece::Text(&text[text_from..at]));
        }
        pieces.push(piece);
        at = end;
        if let Some(name) = raw {
            let close = raw_end(b, at, &name);
            if close > at {
                let content = &text[at..close];
                pieces.push(if name == "pre" || name == "textarea" {
                    Piece::Raw(content)
                } else {
                    Piece::Code(content)
                });
            }
            at = close;
        }
        text_from = at;
    }
    if text_from < b.len() {
        pieces.push(Piece::Text(&text[text_from..]));
    }
    pieces
}

/// The deepest element nesting of HTML, read like `markup_fmt` reads it: quoted attribute
/// values, comments and raw element content hide what looks like tags. Unclosed `<p>` or
/// `<li>` only make it larger.
pub(super) fn html_depth(text: &str) -> usize {
    let (mut depth, mut max) = (0usize, 0usize);
    for piece in html_pieces(text) {
        match piece {
            Piece::Start { open: true, .. } => {
                depth += 1;
                max = max.max(depth);
            }
            Piece::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

/// The deepest `{`, `(` and `[` nesting of CSS. Closing brackets inside strings, comments,
/// escapes and unquoted `url(...)` do not count. Opening ones inside a `url(...)` do,
/// which only errs on the large side.
pub(super) fn css_depth(text: &str) -> usize {
    let b = text.as_bytes();
    let (mut depth, mut max) = (0usize, 0usize);
    let mut at = 0;
    while at < b.len() {
        match b[at] {
            b'\\' => at += 1,
            q @ (b'"' | b'\'') => {
                at += 1;
                while at < b.len() && b[at] != q {
                    at += if b[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'/' if b.get(at + 1) == Some(&b'*') => {
                at = find(b, at + 2, b"*/").map_or(b.len(), |e| e + 1);
            }
            b'(' if url_before(&b[..at]) => {
                depth += 1;
                max = max.max(depth);
                let mut inner = at + 1;
                while b.get(inner).is_some_and(u8::is_ascii_whitespace) {
                    inner += 1;
                }
                if !matches!(b.get(inner), Some(b'"' | b'\'')) {
                    // An unquoted url runs to the first `)`; only openers count inside.
                    at = inner;
                    while at < b.len() && b[at] != b')' {
                        match b[at] {
                            b'\\' => at += 1,
                            b'{' | b'(' | b'[' => {
                                depth += 1;
                                max = max.max(depth);
                            }
                            _ => {}
                        }
                        at += 1;
                    }
                    depth = depth.saturating_sub(1);
                }
            }
            b'{' | b'(' | b'[' => {
                depth += 1;
                max = max.max(depth);
            }
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        at += 1;
    }
    max
}

/// Whether the identifier ending `before` may name the `url` function. An escaped name
/// counts too, as it may spell `url`.
fn url_before(before: &[u8]) -> bool {
    let start = before
        .iter()
        .rposition(|c| {
            !(c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'\\') || *c >= 0x80)
        })
        .map_or(0, |p| p + 1);
    let name = &before[start..];
    name.eq_ignore_ascii_case(b"url") || name.contains(&b'\\')
}

/// The byte ranges of quoted attribute values in the start tags of `text`, quotes left out.
pub(super) fn html_attribute_values(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    for piece in html_pieces(text) {
        let Piece::Start { tag, .. } = piece else {
            continue;
        };
        let base = tag.as_ptr() as usize - text.as_ptr() as usize;
        let b = tag.as_bytes();
        let mut at = 0;
        let mut after_eq = false;
        while at < b.len() {
            match b[at] {
                q @ (b'"' | b'\'') if after_eq => {
                    let end = b[at + 1..]
                        .iter()
                        .position(|&c| c == q)
                        .map_or(b.len(), |p| at + 1 + p);
                    ranges.push(base + at + 1..base + end);
                    at = end;
                    after_eq = false;
                }
                b'=' => after_eq = true,
                c if c.is_ascii_whitespace() => {}
                _ => after_eq = false,
            }
            at += 1;
        }
    }
    ranges
}
