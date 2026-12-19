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
    // Scripts and styles inside the page stay as written.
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

/// A rough nesting depth of HTML: open tags minus close tags, void and self-closed tags
/// left out. Unclosed `<p>` or `<li>` only make it larger.
pub(super) fn html_depth(text: &str) -> usize {
    let (mut depth, mut max) = (0usize, 0usize);
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('/') {
            depth = depth.saturating_sub(1);
            rest = after;
            continue;
        }
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>()
            .to_ascii_lowercase();
        if name.is_empty() || VOID.contains(&name.as_str()) {
            continue;
        }
        let self_closed = rest.find('>').is_some_and(|end| rest[..end].ends_with('/'));
        if !self_closed {
            depth += 1;
            max = max.max(depth);
        }
    }
    max
}

/// The deepest `{` nesting of CSS.
pub(super) fn css_depth(text: &str) -> usize {
    let (mut depth, mut max) = (0usize, 0usize);
    for c in text.chars() {
        match c {
            '{' => {
                depth += 1;
                max = max.max(depth);
            }
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}
