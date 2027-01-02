//! The text of a saved command: cleaning, and its `{{name}}` references. `${name}` is shell
//! syntax and stays as it is, unlike in every other template.

use std::collections::HashSet;

use crate::vars::{MAX_NAME_CHARS, is_valid_name};

/// Characters that show nothing, or change how the text around them reads. Zero-width joiners
/// and variation selectors stay: scripts and emoji need them, and dropping them shows.
fn is_hidden(c: char) -> bool {
    matches!(c,
        // C0 (tab and line breaks are handled before), DEL and C1, as a paste drops them.
        '\0'..='\u{1f}' | '\u{7f}'..='\u{9f}'
        // Bidirectional controls.
        | '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        // Invisible formatting: soft hyphen, zero-width spaces, interlinear marks, tags.
        | '\u{ad}' | '\u{180e}' | '\u{200b}' | '\u{2060}'..='\u{2065}' | '\u{206a}'..='\u{206f}'
        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// The text as it is saved, shown and sent: every line break is an LF (U+2028 and U+2029
/// included, since they show as one), hidden characters are gone, and so are blanks at the end.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            '\u{2028}' | '\u{2029}' => out.push('\n'),
            '\t' | '\n' => out.push(c),
            c if is_hidden(c) => {}
            c => out.push(c),
        }
    }
    out.truncate(out.trim_end_matches([' ', '\t', '\n']).len());
    out
}

/// Whether a value leaves nothing to see in a command.
pub(super) fn is_blank(value: &str) -> bool {
    value.chars().all(|c| c.is_whitespace() || is_hidden(c))
}

/// One line of cleaned text, trimmed: a name or a description.
pub(crate) fn clean_line(text: &str) -> String {
    clean(text).replace(['\n', '\t'], " ").trim().to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Segment<'a> {
    Literal(&'a str),
    Reference(&'a str),
    /// The name in an escaped `{{name}}`, and that text.
    Escaped(&'a str, &'a str),
}

/// The valid name `text` starts with, when `close` follows it.
pub(super) fn leading_name<'a>(text: &'a str, close: &str) -> Option<&'a str> {
    let end = text
        .bytes()
        .take(MAX_NAME_CHARS + 1)
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        .count();
    let name = &text[..end];
    (is_valid_name(name) && text[end..].starts_with(close)).then_some(name)
}

/// `{{name}}` is a reference and `\{{name}}` the text `{{name}}`. In the backslashes right
/// before one, each pair stands for one backslash and a single one left escapes. Anything else
/// is literal, backslashes included, so there is no malformed case. Names are read up to their
/// length limit, which keeps this linear.
pub(super) fn segments(text: &str) -> Vec<Segment<'_>> {
    let mut out = Vec::new();
    let mut literal = 0;
    let mut at = 0;
    while let Some(found) = text[at..].find("{{") {
        let open = at + found;
        let Some(name) = leading_name(&text[open + 2..], "}}") else {
            at = open + 1;
            continue;
        };
        let end = open + 2 + name.len() + 2;
        let run = text.as_bytes()[literal..open]
            .iter()
            .rev()
            .take_while(|b| **b == b'\\')
            .count();
        let before = &text[literal..open - run.div_ceil(2)];
        if !before.is_empty() {
            out.push(Segment::Literal(before));
        }
        out.push(if run % 2 == 1 {
            Segment::Escaped(name, &text[open..end])
        } else {
            Segment::Reference(name)
        });
        literal = end;
        at = end;
    }
    if literal < text.len() {
        out.push(Segment::Literal(&text[literal..]));
    }
    out
}

/// The distinct names `text` refers to, in order.
pub fn references(text: &str) -> Vec<&str> {
    let mut seen = HashSet::new();
    segments(text)
        .into_iter()
        .filter_map(|s| match s {
            Segment::Reference(name) if seen.insert(name) => Some(name),
            _ => None,
        })
        .collect()
}
