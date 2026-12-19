use super::*;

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
    let text = "<!doctype html><html><head><title>T</title></head><body><div><p>Hello <b>you</b></p><ul><li>one</li><li>two</li></ul></div></body></html>";
    let out = pretty(TextFormat::Html, text).unwrap();
    assert!(out.lines().count() > 3, "{out}");
    assert!(out.contains("<!doctype html>"), "{out}");
    assert!(out.contains("Hello <b>you</b>"), "{out}");
    assert!(only_whitespace_added(text, &out, false));
}

#[test]
fn html_keeps_scripts_pre_and_references() {
    let text = "<html><body><pre>  a\n   b</pre><script>if(a){b()}</script><p class=\"${cls}\">${name}</p></body></html>";
    let out = format_template(TextFormat::Html, text).unwrap();
    assert!(out.contains("<pre>  a\n   b</pre>"), "{out}");
    assert!(out.contains("if(a){b()}"), "{out}");
    assert!(out.contains("class=\"${cls}\""), "{out}");
    assert!(out.contains("${name}"), "{out}");
}

#[test]
fn css_is_formatted_without_changing_tokens() {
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
    for text in ["<div", "<div></span>", "<a href=\"x>y</a>"] {
        assert_eq!(pretty(TextFormat::Html, text), None, "{text}");
    }
    // markup_fmt closes the comment; the guard refuses the added `-->`.
    assert!(markup::html("<!-- x").is_some());
    assert_eq!(pretty(TextFormat::Html, "<!-- x"), None);
}
