//! The query typed in a request's URL, taken apart into Params rows.

use crate::config::model::{RequestDefinition, Row};
use crate::config::validate::{MAX_ROW_CHARS, MAX_ROWS};
use crate::vars::{Segment, parse_capped};

use super::import::is_sensitive_name;
use super::redact::MASK;

/// Why a query stays in the URL. `part` is ready to show: the value of a sensitive name is
/// masked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    NoValue { part: String },
    Invalid { part: String },
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuerySplit {
    /// The URL has no query.
    None,
    /// The URL without its query, and the query as rows: it moves whole or not at all.
    Moved {
        url: String,
        rows: Vec<Row>,
    },
    Kept(Kept),
}

/// Decodes one side of a pair. References stay references; a literal `$` is written `$$`, so
/// it never becomes one. `None` when an escape is not valid text, or not text a row can hold.
fn decode(template: &str) -> Option<String> {
    let mut out = String::with_capacity(template.len());
    for segment in parse_capped(template, usize::MAX).ok()? {
        let literal = match segment {
            Segment::Reference(name) => {
                out.push_str("${");
                out.push_str(name);
                out.push('}');
                continue;
            }
            Segment::Literal(l) => l,
        };
        let mut bytes = Vec::with_capacity(literal.len());
        let mut rest = literal.bytes();
        while let Some(b) = rest.next() {
            bytes.push(match b {
                // What servers read it as, and what Params writes as `%20`.
                b'+' => b' ',
                b'%' => {
                    let mut digit = || char::from(rest.next()?).to_digit(16);
                    u8::try_from(digit()? * 16 + digit()?).ok()?
                }
                b => b,
            });
        }
        let text = String::from_utf8(bytes).ok()?;
        if text.chars().any(char::is_control) {
            return None;
        }
        out.push_str(&text.replace('$', "$$"));
    }
    (out.chars().count() <= MAX_ROW_CHARS).then_some(out)
}

fn shown(part: &str) -> String {
    match part.split_once('=') {
        Some((name, value)) if !value.is_empty() => {
            let plain = decode(name).unwrap_or_else(|| name.to_owned());
            if is_sensitive_name(&plain) {
                format!("{name}={MASK}")
            } else {
                part.to_owned()
            }
        }
        _ => part.to_owned(),
    }
}

/// Splits the query off `url`, a template. `existing` is how many rows Params already holds.
pub fn split(url: &str, existing: usize) -> QuerySplit {
    let (head, fragment) = match url.find('#') {
        Some(i) => url.split_at(i),
        None => (url, ""),
    };
    let Some((base, query)) = head.split_once('?') else {
        return QuerySplit::None;
    };
    let parts: Vec<&str> = query.split('&').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return QuerySplit::None;
    }
    let mut rows = Vec::with_capacity(parts.len());
    for part in parts {
        let Some((name, value)) = part.split_once('=') else {
            return QuerySplit::Kept(Kept::NoValue {
                part: part.to_owned(),
            });
        };
        match (decode(name), decode(value)) {
            // A row with neither name nor value is not sent.
            (Some(name), Some(value)) if !(name.is_empty() && value.is_empty()) => rows.push(Row {
                name,
                value,
                enabled: true,
            }),
            _ => return QuerySplit::Kept(Kept::Invalid { part: shown(part) }),
        }
    }
    if existing + rows.len() > MAX_ROWS {
        return QuerySplit::Kept(Kept::Full);
    }
    QuerySplit::Moved {
        url: format!("{base}{fragment}"),
        rows,
    }
}

/// `draft` as it will be once its query has moved; unchanged when the query stays.
pub fn moved(mut draft: RequestDefinition) -> RequestDefinition {
    if let QuerySplit::Moved { url, rows } = split(&draft.url, draft.query.len()) {
        draft.url = url;
        draft.query.extend(rows);
    }
    draft
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(url: &str) -> (String, Vec<(String, String)>) {
        match split(url, 0) {
            QuerySplit::Moved { url, rows } => {
                assert!(rows.iter().all(|r| r.enabled));
                (url, rows.into_iter().map(|r| (r.name, r.value)).collect())
            }
            other => panic!("{url}: {other:?}"),
        }
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_query_becomes_rows_in_order_with_references_kept() {
        let (url, got) = rows("https://${host}/u?limit=10&key=${api_key}&limit=20#top");
        assert_eq!(url, "https://${host}/u#top");
        assert_eq!(
            got,
            pairs(&[("limit", "10"), ("key", "${api_key}"), ("limit", "20")])
        );
        let (url, got) = rows("https://h/?a=&=b&c=d=e&&f=1&");
        assert_eq!(url, "https://h/");
        assert_eq!(
            got,
            pairs(&[("a", ""), ("", "b"), ("c", "d=e"), ("f", "1")])
        );
    }

    #[test]
    fn values_are_decoded_and_a_dollar_never_becomes_a_reference() {
        let (_, got) = rows("https://h/?q=a%20b+c%2Bd&%C3%A9=%E2%82%AC&x=%24{name}&y=$5&z=$${n}");
        assert_eq!(
            got,
            pairs(&[
                ("q", "a b c+d"),
                ("é", "€"),
                ("x", "$${name}"),
                ("y", "$$5"),
                ("z", "$${n}"),
            ])
        );
    }

    #[test]
    fn a_query_that_cannot_move_whole_stays() {
        let kept = |url: &str, existing| match split(url, existing) {
            QuerySplit::Kept(k) => k,
            other => panic!("{url}: {other:?}"),
        };
        assert_eq!(
            kept("https://h/?a=1&debug", 0),
            Kept::NoValue {
                part: "debug".into()
            }
        );
        for bad in ["a=%zz", "a=%2", "a=%ff", "a=%0A", "a=${x", "a=%2${x}", "="] {
            assert_eq!(
                kept(&format!("https://h/?ok=1&{bad}"), 0),
                Kept::Invalid { part: bad.into() }
            );
        }
        assert_eq!(kept("https://h/?a=1&b=2", 99), Kept::Full);
        assert!(matches!(
            split("https://h/?a=1&b=2", 98),
            QuerySplit::Moved { .. }
        ));
    }

    #[test]
    fn a_reason_never_quotes_the_value_of_a_sensitive_name() {
        for part in ["api_key=s3cret%zz", "to%6ben=s3cret%zz"] {
            let QuerySplit::Kept(Kept::Invalid { part: shown }) =
                split(&format!("https://h/?{part}"), 0)
            else {
                panic!("moved");
            };
            assert!(shown.ends_with("=••••••"), "{shown}");
        }
    }

    #[test]
    fn no_query_is_nothing_to_move() {
        for url in [
            "",
            "https://h/a",
            "https://h/?",
            "https://h/?&",
            "https://h/#a?b=1",
        ] {
            assert_eq!(split(url, 0), QuerySplit::None, "{url}");
        }
    }
}
