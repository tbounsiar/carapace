//! JSON: re-indented with two spaces, keys and numbers kept as written.

use super::{PRETTY_CAP, Refusal, is_name_char};

pub(super) fn pretty(text: &str) -> Option<String> {
    if text.len() > PRETTY_CAP || text.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(text).ok()?;
    Some(reindent(text))
}

/// Re-indents valid JSON with two spaces, keys and numbers kept as written.
fn reindent(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => in_string = false,
                _ => escaped = false,
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                while chars.peek().is_some_and(|n| n.is_whitespace()) {
                    chars.next();
                }
                if chars.peek().is_some_and(|n| matches!(n, '}' | ']')) {
                    out.push(chars.next().unwrap_or(' '));
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                newline(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    out
}

/// Replaces each `${name}` outside a JSON string with what `with` returns for its index and
/// name, and gives the names in order. `$$` stays as written: it is a literal `$`, so
/// `$${a}` holds no reference.
fn swap_references(text: &str, with: impl Fn(usize, &str) -> String) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut names = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if in_string {
            out.push(c);
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => in_string = false,
                _ => escaped = false,
            }
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if let Some(after) = rest.strip_prefix("$$") {
            out.push_str("$$");
            rest = after;
            continue;
        } else if let Some(after) = rest.strip_prefix("${")
            && let Some(end) = after.find('}')
            && end > 0
            && after[..end].chars().all(is_name_char)
        {
            let name = &after[..end];
            out.push_str(&with(names.len(), name));
            names.push(name.to_owned());
            rest = &after[end + 1..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    (out, names)
}

/// The 1-based line of the first JSON syntax error, references taken as values; `None` when
/// it parses or is blank.
pub fn json_error_line(text: &str) -> Option<usize> {
    if text.trim().is_empty() {
        return None;
    }
    let (replaced, _) = swap_references(text, |_, _| "0".into());
    match serde_json::from_str::<serde_json::Value>(&replaced) {
        Ok(_) => None,
        Err(e) => Some(e.line().max(1)),
    }
}

/// A request body formatted with two spaces, its references kept unquoted where they were.
pub fn format_json_template(text: &str) -> Result<String, Refusal> {
    let marker = |i: usize| format!("\"__carapace_ref_{i}__\"");
    let (replaced, names) = swap_references(text, |i, _| marker(i));
    let mut pretty = pretty(&replaced).ok_or(Refusal::Invalid)?;
    for (i, name) in names.iter().enumerate() {
        let m = marker(i);
        // A body that already holds the marker text cannot be put back safely.
        if pretty.matches(&m).count() != 1 {
            return Err(Refusal::Unsafe);
        }
        pretty = pretty.replacen(&m, &format!("${{{name}}}"), 1);
    }
    Ok(pretty)
}
