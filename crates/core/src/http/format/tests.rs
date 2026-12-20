use super::*;

use std::sync::{Mutex, MutexGuard};

/// Tests that run the HTML or CSS formatter take turns: in parallel they would hit
/// `MAX_FORMATTERS`.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn content_types_pick_the_format() {
    let f = |c: &str| from_content_type(c);
    assert_eq!(f("application/json; charset=utf-8"), Some(TextFormat::Json));
    assert_eq!(f("application/problem+json"), Some(TextFormat::Json));
    assert_eq!(f("text/XML"), Some(TextFormat::Xml));
    assert_eq!(
        f("application/soap+xml; charset=utf-8"),
        Some(TextFormat::Xml)
    );
    assert_eq!(f("application/atom+xml"), Some(TextFormat::Xml));
    assert_eq!(f("application/rss+xml"), Some(TextFormat::Xml));
    assert_eq!(f("image/svg+xml"), Some(TextFormat::Xml));
    assert_eq!(f("text/html;charset=UTF-8"), Some(TextFormat::Html));
    assert_eq!(f("text/css"), Some(TextFormat::Css));
    assert_eq!(
        f("application/x-www-form-urlencoded"),
        Some(TextFormat::Form)
    );
    assert_eq!(f("application/yaml"), None);
    assert_eq!(f("text/javascript"), None);
    assert_eq!(f("text/plain"), None);
}

#[test]
fn sniffing_is_the_fallback() {
    assert_eq!(detect(None, "  {\"a\":1}"), Some(TextFormat::Json));
    assert_eq!(detect(Some("text/plain"), "[1]"), Some(TextFormat::Json));
    assert_eq!(
        detect(None, "<?xml version=\"1.0\"?><a/>"),
        Some(TextFormat::Xml)
    );
    assert_eq!(detect(None, "<!DOCTYPE html><p>x"), Some(TextFormat::Html));
    assert_eq!(
        detect(None, "\n<HTML><body></body></HTML>"),
        Some(TextFormat::Html)
    );
    assert_eq!(detect(Some("text/css"), "{"), Some(TextFormat::Css));
    assert_eq!(detect(None, "a=1&b=2"), None);
    assert_eq!(detect(None, "plain"), None);
}

#[test]
fn json_is_indented_and_invalid_json_left_alone() {
    assert_eq!(
        pretty(TextFormat::Json, "{\"a\":1}").unwrap(),
        "{\n  \"a\": 1\n}"
    );
    assert_eq!(pretty(TextFormat::Json, "not json"), None);
    assert_eq!(pretty(TextFormat::Json, "{\"a\":}"), None);
    assert_eq!(pretty(TextFormat::Json, "   "), None);
}

#[test]
fn json_templates_keep_their_references() {
    let text = "{\"id\":${id},\"name\":\"${name}\",\"n\":[${a.b}]}";
    assert_eq!(json_error_line(text), None);
    assert_eq!(
        format_template(TextFormat::Json, text).unwrap(),
        "{\n  \"id\": ${id},\n  \"name\": \"${name}\",\n  \"n\": [\n    ${a.b}\n  ]\n}"
    );
    assert_eq!(json_error_line("{\n\"a\": 1,\n}"), Some(3));
    assert_eq!(format_json_template("{\"a\": }"), None);
    assert_eq!(json_error_line("   "), None);
}

#[test]
fn xml_is_indented_with_text_and_markup_as_written() {
    let text = "<?xml version=\"1.0\"?><feed xmlns='urn:x'><!-- c --><entry id=\"1\"><title>A &amp; B</title><empty/><ws>  </ws></entry><p>mixed <b>bold</b> text</p></feed>";
    assert_eq!(
        pretty(TextFormat::Xml, text).unwrap(),
        "<?xml version=\"1.0\"?>\n<feed xmlns='urn:x'>\n  <!-- c -->\n  <entry id=\"1\">\n    <title>A &amp; B</title>\n    <empty/>\n    <ws>  </ws>\n  </entry>\n  <p>mixed <b>bold</b> text</p>\n</feed>"
    );
    let soap = "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\">\n<s:Body><r><![CDATA[<x>]]></r></s:Body></s:Envelope>";
    assert_eq!(
        pretty(TextFormat::Xml, soap).unwrap(),
        "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\">\n  <s:Body>\n    <r><![CDATA[<x>]]></r>\n  </s:Body>\n</s:Envelope>"
    );
}

#[test]
fn invalid_xml_is_left_alone() {
    for text in [
        "<a><b></a>",
        "<a>",
        "<a></a><b></b>",
        "text <a/>",
        "<a x=\"1\" x=\"2\"/>",
        "<a>&</a>",
        "<a><!-- -- --></a>",
        "</a>",
    ] {
        assert_eq!(pretty(TextFormat::Xml, text), None, "{text}");
    }
}

#[test]
fn xml_templates_keep_their_references() {
    let text = "<user id=\"${id}\"><name>${name}</name><${tag}/></user>";
    assert_eq!(
        format_template(TextFormat::Xml, text).unwrap(),
        "<user id=\"${id}\">\n  <name>${name}</name>\n  <${tag}/>\n</user>"
    );
    assert_eq!(format_template(TextFormat::Xml, "<a>${x}"), None);
}

#[test]
fn html_is_indented_without_changing_text() {
    let _turn = turn();
    let text = "<!doctype html><html><head><title>T</title></head><body><div><p>Hello <b>you</b></p><ul><li>one</li><li>two</li></ul></div></body></html>";
    let out = pretty(TextFormat::Html, text).unwrap();
    assert!(out.lines().count() > 3, "{out}");
    assert!(out.contains("<!doctype html>"), "{out}");
    assert!(out.contains("Hello <b>you</b>"), "{out}");
    assert!(only_whitespace_added(text, &out, false));
}

#[test]
fn html_keeps_scripts_pre_and_references() {
    let _turn = turn();
    let text = "<html><body><pre>  a\n   b</pre><script>if(a){b()}</script><p class=\"${cls}\">${name}</p></body></html>";
    let out = format_template(TextFormat::Html, text).unwrap();
    assert!(out.contains("<pre>  a\n   b</pre>"), "{out}");
    assert!(out.contains("if(a){b()}"), "{out}");
    assert!(out.contains("class=\"${cls}\""), "{out}");
    assert!(out.contains("${name}"), "{out}");
}

#[test]
fn css_is_formatted_without_changing_tokens() {
    let _turn = turn();
    let text = "a{color:#FFF;margin:0 auto}b,i{content:'x'}";
    let out = pretty(TextFormat::Css, text).unwrap();
    assert!(out.contains("#FFF"), "{out}");
    assert!(out.contains("'x'"), "{out}");
    assert!(out.lines().count() > 2, "{out}");
    assert!(only_whitespace_added(text, &out, true));
    assert_eq!(pretty(TextFormat::Css, "a{color:"), None);
}

#[test]
fn css_templates_keep_their_references() {
    let _turn = turn();
    let out = format_template(TextFormat::Css, "a{color:${color};width:10px}").unwrap();
    assert!(out.contains("color: ${color};"), "{out}");
}

#[test]
fn form_bodies_show_one_decoded_pair_per_line() {
    assert_eq!(
        pretty(TextFormat::Form, "a=1&name=J%C3%A9r%C3%B4me+D&empty=&flag").unwrap(),
        "a = 1\nname = Jérôme D\nempty = \nflag = "
    );
    assert_eq!(pretty(TextFormat::Form, "  "), None);
    assert_eq!(format_template(TextFormat::Form, "a=1"), None);
}

#[test]
fn bodies_over_the_cap_are_left_alone() {
    let _turn = turn();
    let big = format!("[{}0]", "0,".repeat(PRETTY_CAP / 2));
    assert!(big.len() > PRETTY_CAP);
    assert_eq!(pretty(TextFormat::Json, &big), None);
    let xml = format!("<a>{}</a>", "<b/>".repeat(PRETTY_CAP / 4));
    assert_eq!(pretty(TextFormat::Xml, &xml), None);
    let css = "a{b:c}".repeat(PRETTY_CAP / 6 + 1);
    assert_eq!(pretty(TextFormat::Css, &css), None);
    assert_eq!(format_template(TextFormat::Xml, &xml), None);
}

#[test]
fn the_guard_refuses_anything_but_added_whitespace() {
    assert!(only_whitespace_added("a{b:c}", "a {\n  b: c\n}\n", false));
    assert!(!only_whitespace_added("a{b:c}", "a {\n  b: c;\n}\n", false));
    assert!(only_whitespace_added("a{b:c}", "a {\n  b: c;\n}\n", true));
    assert!(!only_whitespace_added("a{b:c}", "a {\n  b: c;;\n}\n", true));
    assert!(!only_whitespace_added(
        "a{b:c d}",
        "a {\n  b: c; d\n}\n",
        true
    ));
    assert!(only_whitespace_added("a  b", "a\n  b", false));
    assert!(!only_whitespace_added("a b", "ab", false));
    assert!(!only_whitespace_added("'x'", "\"x\"", false));
    assert!(!only_whitespace_added("ab", "a", false));
    assert!(!only_whitespace_added("a", "ab", false));
}

#[test]
fn a_slow_or_failing_formatter_leaves_the_text_alone() {
    let _turn = turn();
    fn slow(_: &str) -> Option<String> {
        std::thread::sleep(PRETTY_TIMEOUT + Duration::from_millis(500));
        Some("late".into())
    }
    fn changes(_: &str) -> Option<String> {
        Some("other".into())
    }
    assert_eq!(guarded("x", slow, false), None);
    assert_eq!(guarded("x", changes, false), None);
}

#[test]
fn invalid_html_is_left_alone() {
    let _turn = turn();
    for text in ["<div", "<div></span>", "<a href=\"x>y</a>"] {
        assert_eq!(pretty(TextFormat::Html, text), None, "{text}");
    }
    // markup_fmt closes the comment; the guard refuses the added `-->`.
    assert!(markup::html("<!-- x").is_some());
    assert_eq!(pretty(TextFormat::Html, "<!-- x"), None);
}

#[test]
fn the_guard_refuses_whitespace_inside_words_and_strings() {
    assert!(!only_whitespace_added(".a.b{}", ".a .b {}", true));
    assert!(!only_whitespace_added("a{b:1px}", "a { b: 1 px; }", true));
    assert!(!only_whitespace_added(
        "a{content:\"x;y\"}",
        "a { content: \"x; y\"; }",
        true
    ));
    assert!(!only_whitespace_added(
        "a{content:\"x  y\"}",
        "a { content: \"x y\"; }",
        true
    ));
    assert!(!only_whitespace_added(
        "a{content:\"}\"}",
        "a { content: \";}\" }",
        true
    ));
    assert!(only_whitespace_added(
        "a{content:\"x  y\"}",
        "a {\n  content: \"x  y\";\n}",
        true
    ));
    assert!(only_whitespace_added(
        "<a><b/></a>",
        "<a>\n  <b/>\n</a>",
        false
    ));
    // A no-break space is text, not whitespace a formatter may drop.
    assert!(!only_whitespace_added(
        "<p>a\u{a0}b</p>",
        "<p>ab</p>",
        false
    ));
    assert!(!only_whitespace_added(
        "<p>a\u{a0}b</p>",
        "<p>a b</p>",
        false
    ));
}

#[test]
fn deep_nesting_is_left_alone_without_crashing() {
    let _turn = turn();
    let html = format!("{}x{}", "<div>".repeat(20_000), "</div>".repeat(20_000));
    assert!(markup::html_depth(&html) > 1000);
    assert_eq!(pretty(TextFormat::Html, &html), None);
    let css = format!("{}color:red{}", "a{".repeat(20_000), "}".repeat(20_000));
    assert_eq!(pretty(TextFormat::Css, &css), None);
    let json = format!("{}{}", "[".repeat(20_000), "]".repeat(20_000));
    assert_eq!(pretty(TextFormat::Json, &json), None);
    let xml = format!("{}{}", "<a>".repeat(20_000), "</a>".repeat(20_000));
    assert_eq!(pretty(TextFormat::Xml, &xml), None);
    let xml = format!("{}{}", "<a>".repeat(500), "</a>".repeat(500));
    assert!(pretty(TextFormat::Xml, &xml).is_some());
    // Void and self-closed tags do not count.
    assert_eq!(
        markup::html_depth("<div><br><img src=x><x-a/><p>t</p></div>"),
        2
    );
    let nested = format!("{}x{}", "<div>".repeat(300), "</div>".repeat(300));
    assert!(pretty(TextFormat::Html, &nested).is_some());
}

#[test]
fn what_only_looks_like_a_closing_tag_or_bracket_does_not_lower_the_depth() {
    let _turn = turn();
    let deep = |text: &str| markup::html_depth(text) > 1000;
    for html in [
        "<div title=\"</\">".repeat(60_000),
        "<div title='</div>'>".repeat(40_000),
        "<div a=b/>".repeat(60_000),
        "<div><!-- </div> -->".repeat(40_000),
        "<div><script></div></script>".repeat(30_000),
        "<div><pre><pre></pre></pre>".repeat(30_000),
        "<div><textarea></div></textarea>".repeat(30_000),
    ] {
        assert!(deep(&html), "{}", &html[..30]);
        assert_eq!(pretty(TextFormat::Html, &html), None);
    }
    for css in [
        "a{/*}*/".repeat(100_000),
        "a{b:\"}\";".repeat(60_000),
        "a{b:'}'".repeat(60_000),
        "a{b:url(})".repeat(60_000),
        "a{b:\\75rl(})".repeat(50_000),
        "a{\\}".repeat(100_000),
        ":is(".repeat(100_000),
    ] {
        assert!(markup::css_depth(&css) > 1000, "{}", &css[..20]);
        assert_eq!(pretty(TextFormat::Css, &css), None);
    }
    // What the parsers do read as closing still closes.
    assert_eq!(
        markup::html_depth("<div title=a></div><!-- x --><p></p>"),
        1
    );
    assert_eq!(markup::html_depth("<pre><pre>x</pre></pre><div></div>"), 1);
    assert_eq!(markup::css_depth("a{b:url(x)}c{d:\"{\"}"), 2);
}

#[test]
fn an_html_template_only_moves_whitespace_between_and_inside_tags() {
    assert!(same_html_text(
        "<div><p class=\"a  b\">a b</p></div>",
        "<div>\n  <p class=\"a  b\">a b</p>\n</div>\n"
    ));
    assert!(same_html_text("<br/><img  src=x>", "<br />\n<img src=x>"));
    // Text, attribute values, scripts and pre keep their own whitespace.
    assert!(!same_html_text("<p>a  b</p>", "<p>a b</p>"));
    assert!(!same_html_text("<p>a b</p>", "<p>\n  a\n  b\n</p>"));
    assert!(!same_html_text(
        "<p class=\"a  b\"></p>",
        "<p class=\"a b\"></p>"
    ));
    assert!(!same_html_text(
        "<script>let s = `a\n b`;</script>",
        "<script>\n  let s = `a\n   b`;\n</script>"
    ));
    assert!(same_html_text(
        "<script>a()</script>",
        "<script>\n  a()\n</script>"
    ));
    assert!(!same_html_text("<pre> x</pre>", "<pre>x</pre>"));
    assert!(!same_html_text(
        "<textarea>a\n</textarea>",
        "<textarea>a</textarea>"
    ));
}

#[test]
fn a_json_body_holding_the_marker_text_is_left_alone() {
    assert_eq!(
        format_template(TextFormat::Json, "[\"__carapace_ref_0__\", ${x}]"),
        None
    );
    assert_eq!(
        format_template(TextFormat::Xml, "<a>carapaceref0x ${x}</a>"),
        None
    );
}

#[test]
fn xml_space_preserve_keeps_the_element_whole() {
    let text = "<r><code xml:space=\"preserve\">\n  <l/>\n    <l/></code><a><b/></a></r>";
    assert_eq!(
        pretty(TextFormat::Xml, text).unwrap(),
        "<r>\n  <code xml:space=\"preserve\">\n  <l/>\n    <l/></code>\n  <a>\n    <b/>\n  </a>\n</r>"
    );
}
