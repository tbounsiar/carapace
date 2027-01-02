//! UI text. Every string goes through [`t`] or [`tf`] with its key from the shared translation
//! files (`i18n/<lang>/<area>.json`) and its English text, used when the key is missing.
//! Messages use the ICU subset the frontend uses: `{name}`, `{n, plural, ...}` with `#`, and
//! `{name, select, ...}`.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use carapace_core::config::Language;
use carapace_core::error::CommandError;
use carapace_core::native_text::{self, Lang};
use gpui_kit::component::input::InputState;
use gpui_kit::{App, Entity, SharedString, Window};

use crate::backend::BackendExt;

static FILES: &[(&str, &str, &str)] = include!(concat!(env!("OUT_DIR"), "/translations.rs"));

const LANGS: [(Lang, &str); 6] = [
    (Lang::En, "en"),
    (Lang::Fr, "fr"),
    (Lang::De, "de"),
    (Lang::Es, "es"),
    (Lang::PtBr, "pt-BR"),
    (Lang::ZhCn, "zh-CN"),
];

static CURRENT: AtomicU8 = AtomicU8::new(0);
static CATALOGS: [OnceLock<HashMap<String, String>>; 6] = [const { OnceLock::new() }; 6];

/// Reads the `language` setting. Call [`set_language`] when it changes, then refresh the windows.
pub fn init(cx: &App) {
    let language = cx
        .backend()
        .store
        .settings()
        .ok()
        .and_then(|s| s.language)
        .unwrap_or_default();
    set_language(language);
}

pub fn set_language(language: Language) {
    native_text::remember(Some(language));
    let lang = native_text::resolve(language, sys_locale::get_locale().as_deref());
    let index = LANGS.iter().position(|(l, _)| *l == lang).unwrap_or(0);
    CURRENT.store(index as u8, Ordering::Relaxed);
}

fn current() -> usize {
    usize::from(CURRENT.load(Ordering::Relaxed))
}

fn catalog(index: usize) -> &'static HashMap<String, String> {
    CATALOGS[index].get_or_init(|| {
        let code = LANGS[index].1;
        let mut map = HashMap::new();
        for (lang, area, json) in FILES {
            if *lang != code {
                continue;
            }
            match serde_json::from_str::<serde_json::Value>(json) {
                Ok(value) => flatten(area, &value, &mut map),
                Err(e) => log::warn!("translations {code}/{area}: {e}"),
            }
        }
        map
    })
}

/// The text of `key` in a language other than the one shown, which the tests share.
#[cfg(test)]
pub fn text_for_tests(lang: &str, key: &str) -> SharedString {
    let index = LANGS.iter().position(|(_, code)| *code == lang).unwrap();
    catalog(index)[key].clone().into()
}

fn flatten(prefix: &str, value: &serde_json::Value, out: &mut HashMap<String, String>) {
    match value {
        serde_json::Value::Object(fields) => {
            for (name, value) in fields {
                flatten(&format!("{prefix}.{name}"), value, out);
            }
        }
        serde_json::Value::String(text) => {
            out.insert(prefix.to_owned(), text.clone());
        }
        _ => {}
    }
}

fn lookup(key: &str) -> Option<&'static str> {
    catalog(current()).get(key).map(String::as_str)
}

pub fn t(key: &'static str, english: &'static str) -> SharedString {
    match lookup(key) {
        Some(text) if !text.contains(['{', '#']) => SharedString::new_static(text),
        Some(text) => format(text, &[], lang_of(current())).into(),
        None => SharedString::new_static(english),
    }
}

/// [`t`] with `args` for the message's placeholders (`{name}`, plural counts, select values).
pub fn tf(key: &'static str, english: &'static str, args: &[(&str, &str)]) -> SharedString {
    let text = lookup(key).unwrap_or(english);
    format(text, args, lang_of(current())).into()
}

/// The text of a backend error in the current language: its key and params when the
/// translation exists, else the English message it carries. Starts with a capital, unless it
/// starts with a value such as a host name or a path, which keeps its spelling.
pub fn error_text(error: &CommandError) -> SharedString {
    let Some(text) = error.key.and_then(lookup) else {
        return sentence(&error.message).into();
    };
    message_text(text, &error.params, &error.message, true).into()
}

/// Params that hold a word of the message ("host", "hostname"), not a value of the user.
const WORD_PARAMS: [&str; 3] = ["what", "field", "kind"];

/// `text` filled with `params`. `english`: the message in English. `whole`: the result stands
/// on its own, so it starts like a sentence.
fn message_text(
    text: &str,
    params: &serde_json::Map<String, serde_json::Value>,
    english: &str,
    whole: bool,
) -> String {
    let lang = lang_of(current());
    let filled: Vec<(&str, String)> = params
        .iter()
        .map(|(name, value)| {
            // A message that starts with another one: that one starts the sentence.
            let first = whole && text.starts_with(&format!("{{{name}}}"));
            (name.as_str(), param_text(value, english, first))
        })
        .collect();
    let args: Vec<(&str, &str)> = filled.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let out = format(text, &args, lang);
    if whole && starts_with_words(text, &args, lang) {
        capitalized(&out)
    } else {
        out
    }
}

/// A param as text. The core nests messages (`{ key?, params?, message }`, or a list of them)
/// inside others: each is translated too. `whole`: as in [`message_text`].
fn param_text(value: &serde_json::Value, english: &str, whole: bool) -> String {
    use serde_json::{Map, Value};
    match value {
        Value::String(s) => s.clone(),
        Value::Object(fields) if fields.contains_key("message") => {
            let message = fields["message"].as_str().unwrap_or_default();
            let none = Map::new();
            let params = fields.get("params").and_then(Value::as_object);
            match fields.get("key").and_then(Value::as_str).and_then(lookup) {
                Some(text) => message_text(text, params.unwrap_or(&none), message, whole),
                None if whole => sentence(message),
                None => message.to_owned(),
            }
        }
        Value::Array(items) => {
            // One per line when the English has it so (the problems of a data file).
            let lines = english.contains('\n');
            items
                .iter()
                .enumerate()
                .map(|(i, v)| param_text(v, english, whole && (i == 0 || lines)))
                .collect::<Vec<_>>()
                .join(if lines { "\n" } else { "; " })
        }
        other => other.to_string(),
    }
}

/// Whether `text`, once filled, starts with words of its own rather than with a value.
fn starts_with_words(text: &str, args: &[(&str, &str)], lang: Lang) -> bool {
    if !text.starts_with(['{', '#']) {
        return true;
    }
    let Some(len) = group_len(text) else {
        return false;
    };
    let inner = &text[1..len - 1];
    match chosen_branch(inner, args, lang) {
        Some((body, _)) => starts_with_words(body, args, lang),
        None => WORD_PARAMS.contains(&inner.trim()),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// `message` with its first word capitalized: backend messages are lowercase ("the ssh client
/// was not found"). Only a plain word followed by a space changes, so a message that starts
/// with a file name or a value keeps it as it is.
fn sentence(message: &str) -> String {
    let first = message.split(' ').next().unwrap_or_default();
    let plain_word = message.len() > first.len()
        && first.chars().next().is_some_and(char::is_lowercase)
        && first.chars().all(char::is_alphabetic);
    if plain_word {
        capitalized(message)
    } else {
        message.to_owned()
    }
}

/// Sets `text` as the placeholder of `input` when it differs. An input keeps the placeholder it
/// was made with, so views call this from `render` to follow a language switch.
pub fn sync_placeholder(
    input: &Entity<InputState>,
    text: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    if *input.read(cx).presentation().placeholder() != text {
        input.update(cx, |state, cx| state.set_placeholder(text, window, cx));
    }
}

fn lang_of(index: usize) -> Lang {
    LANGS[index].0
}

/// The CLDR plural category for `n` (the translations only use `one` and `other`).
fn plural_category(lang: Lang, n: f64) -> &'static str {
    let one = match lang {
        Lang::En | Lang::De | Lang::Es => n == 1.0,
        Lang::Fr | Lang::PtBr => n.trunc() == 0.0 || n.trunc() == 1.0,
        Lang::ZhCn => false,
    };
    if one { "one" } else { "other" }
}

fn format(text: &str, args: &[(&str, &str)], lang: Lang) -> String {
    let mut out = String::new();
    render(text, args, lang, None, &mut out);
    out
}

fn arg<'a>(args: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    args.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// Writes `text` with its placeholders filled. `count`: what `#` stands for inside a plural
/// branch.
fn render<'a>(
    text: &'a str,
    args: &[(&str, &'a str)],
    lang: Lang,
    count: Option<&'a str>,
    out: &mut String,
) {
    let mut rest = text;
    while let Some(start) = rest.find(['{', '#', '\'']) {
        out.push_str(&rest[..start]);
        if let Some(quoted) = rest[start..].strip_prefix('\'') {
            // ICU quoting: `'{name}'` is the text "{name}". Any other apostrophe is itself.
            let end = quoted.find('\'').filter(|_| quoted.starts_with(['{', '}']));
            match end {
                Some(end) => {
                    out.push_str(&quoted[..end]);
                    rest = &quoted[end + 1..];
                }
                None => {
                    out.push('\'');
                    rest = quoted;
                }
            }
            continue;
        }
        if rest[start..].starts_with('#') {
            out.push_str(count.unwrap_or("#"));
            rest = &rest[start + 1..];
            continue;
        }
        let Some(len) = group_len(&rest[start..]) else {
            out.push_str(&rest[start..]);
            return;
        };
        placeholder(&rest[start + 1..start + len - 1], args, lang, count, out);
        rest = &rest[start + len..];
    }
    out.push_str(rest);
}

/// The length of the `{...}` group `s` starts with, braces included.
fn group_len(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn placeholder<'a>(
    inner: &'a str,
    args: &[(&str, &'a str)],
    lang: Lang,
    count: Option<&'a str>,
    out: &mut String,
) {
    let mut parts = inner.splitn(3, ',');
    let name = parts.next().unwrap_or_default().trim();
    if parts.count() < 2 {
        match arg(args, name) {
            Some(v) => out.push_str(v),
            None => {
                out.push('{');
                out.push_str(inner);
                out.push('}');
            }
        }
        return;
    }
    if let Some((body, plural)) = chosen_branch(inner, args, lang) {
        render(body, args, lang, plural.or(count), out);
    }
}

/// The branch a `name, plural, ...` or `name, select, ...` placeholder takes, with the count of
/// a plural.
fn chosen_branch<'a>(
    inner: &'a str,
    args: &[(&str, &'a str)],
    lang: Lang,
) -> Option<(&'a str, Option<&'a str>)> {
    let mut parts = inner.splitn(3, ',');
    let name = parts.next().unwrap_or_default().trim();
    let (kind, branches) = (parts.next()?, parse_branches(parts.next()?));
    let value = arg(args, name).unwrap_or_default().trim();
    if kind.trim() == "plural" {
        let n: f64 = value.parse().unwrap_or(0.0);
        branch(&branches, &format!("={value}"))
            .or_else(|| branch(&branches, plural_category(lang, n)))
            .or_else(|| branch(&branches, "other"))
            .map(|b| (b, Some(value)))
    } else {
        branch(&branches, value)
            .or_else(|| branch(&branches, "other"))
            .map(|b| (b, None))
    }
}

fn branch<'a>(branches: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    branches.iter().find(|(n, _)| *n == name).map(|(_, b)| *b)
}

/// `one {# host} other {# hosts}` -> `[("one", "# host"), ("other", "# hosts")]`.
fn parse_branches(s: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(open) = rest.find('{') {
        let name = rest[..open].trim();
        let Some(len) = group_len(&rest[open..]) else {
            break;
        };
        out.push((name, &rest[open + 1..open + len - 1]));
        rest = &rest[open + len..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_named_placeholders() {
        assert_eq!(
            format(
                "Open {name} on {host}",
                &[("name", "a"), ("host", "b")],
                Lang::En
            ),
            "Open a on b"
        );
        assert_eq!(format("{missing} x", &[], Lang::En), "{missing} x");
        assert_eq!(format("unclosed {x", &[], Lang::En), "unclosed {x");
    }

    #[test]
    fn plural_follows_the_language_rules() {
        let text = "{count, plural, one {# host} other {# hosts}}";
        assert_eq!(format(text, &[("count", "1")], Lang::En), "1 host");
        assert_eq!(format(text, &[("count", "0")], Lang::En), "0 hosts");
        assert_eq!(format(text, &[("count", "0")], Lang::Fr), "0 host");
        assert_eq!(format(text, &[("count", "1")], Lang::ZhCn), "1 hosts");
        let exact = "{n, plural, =0 {none} one {one} other {#}}";
        assert_eq!(format(exact, &[("n", "0")], Lang::En), "none");
        assert_eq!(format(exact, &[("n", "7")], Lang::En), "7");
    }

    #[test]
    fn select_and_nested_plural() {
        let text =
            "{kind, select, host {{count, plural, one {# host} other {# hosts}}} other {items}}";
        assert_eq!(
            format(text, &[("kind", "host"), ("count", "2")], Lang::En),
            "2 hosts"
        );
        assert_eq!(format(text, &[("kind", "x")], Lang::En), "items");
    }

    #[test]
    fn every_language_has_the_english_keys() {
        let en = catalog(0);
        assert!(en.contains_key("sidebar.filter"));
        assert!(en.keys().any(|k| k.starts_with("errors.ssh.")));
        for (index, (_, code)) in LANGS.iter().enumerate().skip(1) {
            let other = catalog(index);
            let missing: Vec<_> = en.keys().filter(|k| !other.contains_key(*k)).collect();
            assert!(missing.is_empty(), "{code}: {missing:?}");
        }
    }

    #[gpui_kit::test]
    fn a_placeholder_follows_the_text_it_is_synced_to(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let mut input = None;
        let handle = cx.add_window(|window, cx| {
            let state = gpui_kit::AppContext::new(cx, |cx| {
                InputState::new(window, cx).placeholder("Filter")
            });
            input = Some(state.clone());
            gpui_kit::base::Root::new(state, window, cx)
        });
        let input = input.unwrap();
        handle
            .update(cx, |_, window, cx| {
                sync_placeholder(&input, "Filtern".into(), window, cx);
            })
            .unwrap();
        cx.read(|cx| assert_eq!(input.read(cx).presentation().placeholder(), "Filtern"));
    }

    #[test]
    fn errors_without_a_translation_keep_their_message() {
        let mut error = CommandError::new("x", "fallback text");
        assert_eq!(error_text(&error), "Fallback text");
        error.key = Some("does.not.exist");
        assert_eq!(error_text(&error), "Fallback text");
    }

    #[test]
    fn quoted_braces_are_text() {
        let text = "{field} has a malformed $'{...}' reference, it's not $'{name}'";
        assert_eq!(
            format(text, &[("field", "port"), ("name", "x")], Lang::En),
            "port has a malformed ${...} reference, it's not ${name}"
        );
    }

    /// The text of an error made the way the core makes it.
    fn core_error(text: carapace_core::text::Text) -> SharedString {
        error_text(&CommandError::new("x", text))
    }

    #[test]
    fn errors_start_with_a_capital_but_keep_the_users_values() {
        use carapace_core::text;
        assert_eq!(
            core_error(text!(
                "errors.files.notConnected",
                "the host is not connected"
            )),
            "The host is not connected"
        );
        assert_eq!(
            core_error(text!(
                "errors.config.notFound",
                "{what} not found",
                what = "host"
            )),
            "Host not found"
        );
        assert_eq!(
            core_error(text!(
                "errors.http.viaNotConnected",
                "{host} is not connected.",
                host = "web-1"
            )),
            "web-1 is not connected."
        );
        assert_eq!(
            core_error(text!(
                "errors.http.missingVariablesNone",
                "{names} is not defined",
                names = "token",
                count = 1
            )),
            "token is not defined"
        );
    }

    #[test]
    fn nested_errors_are_translated_not_shown_as_json() {
        use carapace_core::text;
        use carapace_core::text::{Text, param};
        let port = || {
            text!(
                "errors.config.portRange",
                "port must be between {min} and {max}",
                min = 1,
                max = 65535
            )
        };
        assert_eq!(
            core_error(Text::new(
                "errors.config.invalidFields",
                "port must be between 1 and 65535; the rest is fine".into(),
                vec![("errors", param(&[port(), Text::plain("the rest is fine")]))],
            )),
            "Port must be between 1 and 65535; the rest is fine"
        );
        let who = text!(
            "errors.dataTransfer.itemNamed",
            "{kind} “{name}”",
            kind = "host",
            name = "web"
        );
        assert_eq!(
            core_error(text!(
                "errors.dataTransfer.itemError",
                "{who}: {error}.",
                who = who,
                error = port()
            )),
            "Host “web”: port must be between 1 and 65535."
        );
    }

    #[test]
    fn a_backend_message_reads_as_a_sentence() {
        assert_eq!(
            sentence("the ssh client was not found; install OpenSSH"),
            "The ssh client was not found; install OpenSSH"
        );
        assert_eq!(sentence("Already capitalized"), "Already capitalized");
        assert_eq!(
            sentence("notes.txt: permission denied"),
            "notes.txt: permission denied"
        );
        assert_eq!(sentence("api_token has no value"), "api_token has no value");
        assert_eq!(sentence("timeout"), "timeout");
        assert_eq!(sentence("échec de connexion"), "Échec de connexion");
        assert_eq!(sentence(""), "");
    }

    /// Every key used in the code exists in the English file with the same English text, so a
    /// missing key cannot stay English in every language unnoticed and the fallback and the
    /// translations never drift apart.
    #[test]
    fn call_sites_match_the_english_file() {
        let en = catalog(0);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![root];
        let mut wrong = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                for (key, english) in call_sites(&source) {
                    let Some(english) = english else {
                        wrong.push(format!("{}: {key} is not a plain literal", path.display()));
                        continue;
                    };
                    match en.get(key) {
                        None => wrong.push(format!("{}: {key} is missing", path.display())),
                        Some(text) if *text != english => {
                            wrong.push(format!("{}: {key}", path.display()));
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// `(key, english)` of every `t("key", "english"` and `tf("key", "english"` in `source`,
    /// including calls rustfmt wrapped over several lines. `english` is `None` when it is not a
    /// plain string literal this test can read (a raw string, an unknown escape).
    fn call_sites(source: &str) -> Vec<(&str, Option<String>)> {
        let mut out = Vec::new();
        for (at, _) in source.match_indices('(') {
            let name = source[..at]
                .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()
                .unwrap_or_default();
            if name != "t" && name != "tf" {
                continue;
            }
            let Some(rest) = source[at + 1..].trim_start().strip_prefix('"') else {
                continue;
            };
            let Some(end) = rest.find('"') else { continue };
            let key = &rest[..end];
            let is_key = key.contains('.')
                && key
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'));
            if !is_key {
                continue;
            }
            let Some(after) = rest[end + 1..].trim_start().strip_prefix(',') else {
                continue;
            };
            let english = after
                .trim_start()
                .strip_prefix('"')
                .and_then(|after| unescape(literal(after)));
            out.push((key, english));
        }
        out
    }

    #[test]
    fn call_sites_finds_wrapped_calls() {
        // Written with `T`/`TF` so the catalog check above, which scans this file, skips it.
        let source = r#"
            let a = T("one.k", "One");
            let b = TF(
                "two.k",
                "Two {n}",
                &[("n", n)],
            );
            let c = i18n::T(
                "three.k", "Three");
            let d = TF("four.k", "Line\u{a0}one \
                            two\n\"quoted\"");
            let e = T("five.k", r"raw");
            let g = T("six.k", "bad \q escape");
            let h = format("not.a.call", "No");
            let f = sT("not.mine", "No");
        "#
        .replace("TF(", "tf(")
        .replace("T(", "t(");
        assert_eq!(
            call_sites(&source),
            vec![
                ("one.k", Some("One".to_string())),
                ("two.k", Some("Two {n}".to_string())),
                ("three.k", Some("Three".to_string())),
                ("four.k", Some("Line\u{a0}one two\n\"quoted\"".to_string())),
                ("five.k", None),
                ("six.k", None),
            ]
        );
    }

    /// The body of the string literal `s` starts inside (up to its closing quote).
    fn literal(s: &str) -> &str {
        let mut escaped = false;
        for (i, c) in s.char_indices() {
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => return &s[..i],
                _ => escaped = false,
            }
        }
        s
    }

    /// The text of a Rust string literal body, `None` for an escape it does not know.
    fn unescape(body: &str) -> Option<String> {
        let mut out = String::new();
        let mut chars = body.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '0' => out.push('\0'),
                c @ ('\\' | '"' | '\'') => out.push(c),
                '\n' | '\r' => while chars.next_if(|c| c.is_whitespace()).is_some() {},
                'x' => {
                    let hex: String = chars.by_ref().take(2).collect();
                    out.push(char::from(u8::from_str_radix(&hex, 16).ok()?));
                }
                'u' => {
                    chars.next_if_eq(&'{')?;
                    let hex: String = chars.by_ref().take_while(|c| *c != '}').collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                _ => return None,
            }
        }
        Some(out)
    }
}
