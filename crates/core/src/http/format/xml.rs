//! XML: one element per line, indented with two spaces. Tags, attributes, comments and
//! text are copied from the source as written; only whitespace between elements changes.
//! An element holding text (mixed content included), nothing but whitespace, or marked
//! `xml:space="preserve"` is copied whole, since its whitespace may matter.

use quick_xml::Reader;
use quick_xml::events::Event;

use super::PRETTY_CAP;

const MAX_OUTPUT: usize = 4 * PRETTY_CAP;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Open,
    Close,
    Empty,
    /// Text that is only XML whitespace.
    Space,
    /// Text, CDATA or an entity reference.
    Text,
    /// Declaration, processing instruction, comment, doctype.
    Other,
}

struct Item {
    kind: Kind,
    start: usize,
    end: usize,
    /// For `Open`: index of the matching `Close`.
    close: usize,
    has_text: bool,
    has_children: bool,
    /// `xml:space="preserve"` on the element: its whitespace is content.
    preserve: bool,
}

fn is_xml_space(text: &str) -> bool {
    text.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
}

/// `None` when the text is not one well-formed XML document.
pub(super) fn pretty(text: &str) -> Option<String> {
    let items = scan(text)?;
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut depth = 0usize;
    let mut first = true;
    let mut i = 0;
    while i < items.len() {
        let it = &items[i];
        match it.kind {
            Kind::Space => {
                i += 1;
                continue;
            }
            Kind::Close => depth = depth.saturating_sub(1),
            _ => {}
        }
        // Deep nesting makes the indentation grow with the square of the depth.
        if out.len() > MAX_OUTPUT {
            return None;
        }
        if !first {
            out.push('\n');
        }
        first = false;
        out.extend(std::iter::repeat_n("  ", depth));
        if it.kind == Kind::Open && (it.has_text || !it.has_children || it.preserve) {
            out.push_str(&text[it.start..items[it.close].end]);
            i = it.close + 1;
            continue;
        }
        out.push_str(&text[it.start..it.end]);
        if it.kind == Kind::Open {
            depth += 1;
        }
        i += 1;
    }
    Some(out)
}

/// The events of the document with their byte spans in `text`.
fn scan(text: &str) -> Option<Vec<Item>> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().check_comments = true;
    let mut items: Vec<Item> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut roots = 0usize;
    let mut prev = 0usize;
    loop {
        let event = reader.read_event().ok()?;
        let end = usize::try_from(reader.buffer_position()).ok()?;
        let mut preserve = false;
        let kind = match &event {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => {
                for attr in e.attributes() {
                    let attr = attr.ok()?;
                    let (key, value): (&str, &str) = (attr.key.as_ref(), &attr.value);
                    preserve |= key == "xml:space" && value.trim_ascii() == "preserve";
                }
                if matches!(event, Event::Start(_)) {
                    Kind::Open
                } else {
                    Kind::Empty
                }
            }
            Event::End(_) => Kind::Close,
            Event::Text(_) if is_xml_space(text.get(prev..end)?) => Kind::Space,
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) => Kind::Text,
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => Kind::Other,
        };
        let parent = stack.last().copied();
        match kind {
            Kind::Open | Kind::Empty => {
                if parent.is_none() {
                    roots += 1;
                }
            }
            Kind::Close => {
                let open = stack.pop()?;
                items[open].close = items.len();
            }
            Kind::Text => items[parent?].has_text = true,
            _ => {}
        }
        if matches!(kind, Kind::Open | Kind::Empty | Kind::Other)
            && let Some(p) = parent
        {
            items[p].has_children = true;
        }
        if kind == Kind::Open {
            stack.push(items.len());
        }
        items.push(Item {
            kind,
            start: prev,
            end,
            close: 0,
            has_text: false,
            has_children: false,
            preserve,
        });
        prev = end;
    }
    (stack.is_empty() && roots == 1 && prev == text.len()).then_some(items)
}
