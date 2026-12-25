use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::time::Duration;

use carapace_core::config::model::{ApiKeyPlace, Request, RequestAuth, RequestDefinition};
use carapace_core::config::{Variable, VariableKind, VariableScope};
use carapace_core::secrets::VarKey;
use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use secrecy::SecretString;

use super::view::{ApiKeyNote, AuthKind, Phase, RequestView};
use crate::backend::Backend;
use crate::shell::workspace::TabItem as _;

const TOKEN: &str = "tok-value-7f3a";

/// Answers every request with its own head as the body, so a header the client sent comes
/// back in the response. `answer: false` accepts and never answers.
fn server(answer: bool) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            if !answer {
                held.push(s);
                continue;
            }
            let mut buf = [0u8; 8192];
            let n = s.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).into_owned();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{head}",
                head.len()
            );
            let _ = s.write_all(response.as_bytes());
        }
    });
    port
}

/// Answers every request with `body` as `content_type`.
fn fixed_server(content_type: &'static str, body: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 8192];
            let _ = s.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(response.as_bytes());
        }
    });
    port
}

fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
    for _ in 0..500 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out");
}

struct Fixture {
    _dir: tempfile::TempDir,
    home: std::path::PathBuf,
    view: Entity<RequestView>,
}

fn open(url: String, cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let (backend, _memory) = Backend::for_tests(home.clone());
    backend
        .store
        .set_variables(
            &VariableScope::Global,
            &[Variable {
                name: "tok".into(),
                kind: VariableKind::Secret,
                value: None,
            }],
        )
        .unwrap();
    backend
        .secrets
        .set_var(
            &VarKey::global("tok").unwrap(),
            &SecretString::from(TOKEN.to_owned()),
        )
        .unwrap();
    let definition = RequestDefinition {
        via_host_id: None,
        url,
        auth: RequestAuth::Bearer {
            token: Some("${tok}".into()),
        },
        ..RequestDefinition::default()
    };
    let request: Request = backend
        .store
        .create_request(None, None, "Echo", Some(&definition))
        .unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(backend);
        crate::model::init(cx);
        super::init(cx);
    });
    let (view, visual) = cx.add_window_view(|window, cx| RequestView::new(request, window, cx));
    // The model loads off the UI thread; the view reads names and variables from it.
    wait(visual, |cx| {
        cx.read(|cx| crate::model::AppModel::global(cx).read(cx).config.is_some())
    });
    (
        Fixture {
            _dir: dir,
            home,
            view,
        },
        visual,
    )
}

fn finished(view: &Entity<RequestView>, cx: &mut VisualTestContext) -> bool {
    view.read_with(cx, |v, _| !v.sending() && !matches!(v.phase, Phase::Idle))
}

#[gpui_kit::test]
fn a_secret_token_is_sent_but_never_shown(cx: &mut TestAppContext) {
    let port = server(true);
    let (f, cx) = open(format!("http://127.0.0.1:{port}/echo"), cx);
    cx.update(|window, cx| f.view.update(cx, |v, cx| v.send(window, cx)));
    wait(cx, |cx| finished(&f.view, cx));
    f.view.read_with(cx, |v, cx| {
        let Phase::Done(result) = &v.phase else {
            panic!("not done");
        };
        assert_eq!(result.status, 200);
        assert_eq!(result.redacted_names, ["tok"]);
        let body = v.shown_body().unwrap();
        assert!(body.contains("Bearer ••••••"), "{body}");
        assert!(!body.contains(TOKEN));
        let shown = v.response_body.read(cx).value();
        assert!(shown.contains("GET /echo"));
        assert!(!shown.contains(TOKEN));
        assert!(result.sent.headers.iter().all(|h| !h.value.contains(TOKEN)));
    });
}

#[gpui_kit::test]
fn edits_are_saved_without_any_secret_value(cx: &mut TestAppContext) {
    let (f, cx) = open("https://a.example/".into(), cx);
    cx.update(|window, cx| {
        f.view.update(cx, |v, cx| {
            assert!(!v.dirty(cx));
            v.url.update(cx, |i, cx| {
                i.set_value("https://b.example/${path}", window, cx)
            });
            v.set_method(carapace_core::config::model::HttpMethod::Post, cx);
            assert!(v.dirty(cx));
            assert!(v.tab_info(cx).title.ends_with('\u{2022}'));
            v.save(window, cx);
        })
    });
    wait(cx, |cx| {
        f.view
            .read_with(cx, |v, _| v.saved_once || v.save_error.is_some())
    });
    f.view.read_with(cx, |v, cx| {
        assert!(v.save_error.is_none());
        assert!(!v.dirty(cx));
        assert_eq!(v.tab_info(cx).title.as_ref(), "Echo");
    });
    let file = std::fs::read_to_string(f.home.join("data.json")).unwrap();
    assert!(file.contains("https://b.example/${path}"));
    assert!(!file.contains(TOKEN));
}

#[gpui_kit::test]
fn a_send_can_be_cancelled(cx: &mut TestAppContext) {
    let port = server(false);
    let (f, cx) = open(format!("http://127.0.0.1:{port}/"), cx);
    cx.update(|window, cx| f.view.update(cx, |v, cx| v.send(window, cx)));
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    f.view.read_with(cx, |v, _| assert!(v.sending()));
    f.view.update(cx, |v, cx| v.cancel(cx));
    wait(cx, |cx| finished(&f.view, cx));
    f.view
        .read_with(cx, |v, _| assert!(matches!(v.phase, Phase::Cancelled)));
}

#[gpui_kit::test]
fn a_missing_variable_fails_before_any_network_call(cx: &mut TestAppContext) {
    let (f, cx) = open("https://${nowhere}/".into(), cx);
    f.view.read_with(cx, |v, cx| {
        assert_eq!(
            v.preview(cx).state,
            carapace_core::http::requests::PreviewState::Missing(vec!["nowhere".into()])
        );
    });
    cx.update(|window, cx| f.view.update(cx, |v, cx| v.send(window, cx)));
    wait(cx, |cx| finished(&f.view, cx));
    f.view.read_with(cx, |v, _| match &v.phase {
        Phase::Failed(e) => assert_eq!(e.code, "missing_variables"),
        _ => panic!("expected a failure"),
    });
}

#[gpui_kit::test]
fn the_tab_closes_when_its_request_is_deleted(cx: &mut TestAppContext) {
    let (f, cx) = open("https://a.example/".into(), cx);
    let id = f.view.read_with(cx, |v, _| v.request_id.clone());
    cx.update(|window, cx| {
        crate::shell::workspace::init(cx);
        let request = crate::model::AppModel::global(cx)
            .read(cx)
            .node(&id)
            .and_then(carapace_core::config::Node::as_request)
            .cloned()
            .unwrap();
        super::open_request(request, window, cx);
    });
    let tabs = |cx: &mut VisualTestContext| {
        cx.read(|cx| {
            crate::shell::workspace::Workspace::global(cx)
                .read(cx)
                .tabs
                .len()
        })
    };
    assert_eq!(tabs(cx), 1);
    cx.update(|_, cx| {
        let store = crate::backend::BackendExt::backend(cx).store.clone();
        carapace_core::http::requests::delete(&store, &id).unwrap();
        crate::model::AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
    });
    wait(cx, |cx| tabs(cx) == 0);
}

#[gpui_kit::test]
fn an_open_request_follows_its_move_to_another_project(cx: &mut TestAppContext) {
    let (f, cx) = open("https://a.example/".into(), cx);
    let id = f.view.read_with(cx, |v, _| v.request_id.clone());
    let project = cx.update(|_, cx| {
        let store = crate::backend::BackendExt::backend(cx).store.clone();
        let project = store.create_project("Shop").unwrap();
        let collection = store
            .create_collection(Some(&project.id), None, "Storefront")
            .unwrap();
        store
            .move_node(&id, Some(&project.id), Some(&collection.id), |_| {})
            .unwrap();
        crate::model::AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
        project.id
    });
    wait(cx, |cx| {
        f.view
            .read_with(cx, |v, _| v.project_id.as_deref() == Some(project.as_str()))
    });
    let place = cx.read(|cx| {
        let model = crate::model::AppModel::global(cx).read(cx);
        let node = model.node(&id).unwrap();
        crate::manage::location::path(model, node.project_id(), node.parent_id())
    });
    assert_eq!(place, "Shop / Storefront");
}

#[gpui_kit::test]
fn an_xml_response_is_shown_indented_and_raw_on_demand(cx: &mut TestAppContext) {
    const XML: &str = "<a><b>x</b><c/></a>";
    let port = fixed_server("application/atom+xml", XML);
    let (f, cx) = open(format!("http://127.0.0.1:{port}/"), cx);
    cx.update(|window, cx| f.view.update(cx, |v, cx| v.send(window, cx)));
    wait(cx, |cx| finished(&f.view, cx));
    let pretty = "<a>\n  <b>x</b>\n  <c/>\n</a>";
    wait(cx, |cx| {
        f.view
            .read_with(cx, |v, cx| v.response_body.read(cx).value() == pretty)
    });
    f.view.read_with(cx, |v, _| {
        assert_eq!(v.shown_body().as_deref(), Some(pretty))
    });
    cx.update(|window, cx| f.view.update(cx, |v, cx| v.set_pretty(false, window, cx)));
    f.view.read_with(cx, |v, cx| {
        assert_eq!(v.shown_body().as_deref(), Some(XML));
        assert_eq!(v.response_body.read(cx).value(), XML);
    });
}

#[gpui_kit::test]
fn a_text_body_formats_by_its_content_type(cx: &mut TestAppContext) {
    use super::view::BodyKind;
    use carapace_core::http::format::{Refusal, TextFormat};
    let (f, cx) = open("https://a.example/".into(), cx);
    let set = |cx: &mut VisualTestContext, content_type: &'static str, body: &'static str| {
        cx.update(|window, cx| {
            f.view.update(cx, |v, cx| {
                v.set_body_kind(BodyKind::Raw, cx);
                v.content_type
                    .update(cx, |i, cx| i.set_value(content_type, window, cx));
                v.body_text
                    .update(cx, |e, cx| e.set_value(body, window, cx));
            })
        });
    };
    let format = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| f.view.update(cx, |v, cx| v.format_body(window, cx)));
        cx.run_until_parked();
        f.view.read_with(cx, |v, cx| {
            (v.body_text.read(cx).value().to_string(), v.format_failed)
        })
    };

    set(cx, "text/xml", "<r id=\"${id}\"><n>${name}</n></r>");
    assert_eq!(
        format(cx),
        ("<r id=\"${id}\">\n  <n>${name}</n>\n</r>".into(), None)
    );

    set(cx, "application/xml", "<r><n></r>");
    assert_eq!(
        format(cx),
        (
            "<r><n></r>".into(),
            Some((TextFormat::Xml, Refusal::Invalid))
        )
    );
    set(cx, "text/html", "<p>a  b</p>");
    assert_eq!(
        format(cx),
        (
            "<p>a  b</p>".into(),
            Some((TextFormat::Html, Refusal::Unsafe))
        )
    );
    // The next edit clears the warning.
    set(cx, "application/xml", "<r/>");
    f.view
        .read_with(cx, |v, _| assert_eq!(v.format_failed, None));

    set(cx, "application/x-www-form-urlencoded", "a=1&b=2");
    assert_eq!(format(cx), ("a=1&b=2".into(), None));
    set(cx, "", "{\"a\":1}");
    assert_eq!(format(cx), ("{\n  \"a\": 1\n}".into(), None));
    // The default `text/plain` reads the body like a blank content type.
    set(cx, "text/plain", "<r><a/></r>");
    assert_eq!(format(cx), ("<r>\n  <a/>\n</r>".into(), None));
}

fn api_key(place: ApiKeyPlace, name: &str, value: Option<&str>) -> RequestAuth {
    RequestAuth::ApiKey {
        place,
        name: name.into(),
        value: value.map(str::to_owned),
    }
}

#[gpui_kit::test]
fn an_api_key_keeps_a_typed_name_when_its_place_changes(cx: &mut TestAppContext) {
    let (f, cx) = open("https://a.example/".into(), cx);
    let auth = |cx: &mut VisualTestContext| f.view.read_with(cx, |v, cx| v.draft(cx).auth);
    let place = |cx: &mut VisualTestContext, place| {
        cx.update(|window, cx| {
            f.view
                .update(cx, |v, cx| v.set_api_key_place(place, window, cx))
        })
    };
    f.view
        .update(cx, |v, cx| v.set_auth_kind(AuthKind::ApiKey, cx));
    assert_eq!(auth(cx), api_key(ApiKeyPlace::Header, "X-API-Key", None));
    place(cx, ApiKeyPlace::Query);
    assert_eq!(auth(cx), api_key(ApiKeyPlace::Query, "api_key", None));
    place(cx, ApiKeyPlace::Header);
    assert_eq!(auth(cx), api_key(ApiKeyPlace::Header, "X-API-Key", None));
    cx.update(|window, cx| {
        f.view.update(cx, |v, cx| {
            v.api_key_name
                .update(cx, |i, cx| i.set_value("X-Mine", window, cx));
            v.api_key_value
                .update(cx, |i, cx| i.set_value(" ${tok} ", window, cx));
        })
    });
    place(cx, ApiKeyPlace::Query);
    assert_eq!(
        auth(cx),
        api_key(ApiKeyPlace::Query, "X-Mine", Some("${tok}"))
    );
}

#[gpui_kit::test]
fn an_api_key_says_how_it_is_sent_or_what_replaces_it(cx: &mut TestAppContext) {
    let port = server(true);
    let (f, cx) = open(format!("http://127.0.0.1:{port}/"), cx);
    let note = |cx: &mut VisualTestContext| f.view.read_with(cx, |v, cx| v.api_key_note(cx));
    cx.update(|window, cx| {
        f.view.update(cx, |v, cx| {
            v.set_auth_kind(AuthKind::ApiKey, cx);
            assert_eq!(v.api_key_note(cx), None, "no value yet");
            v.api_key_value
                .update(cx, |i, cx| i.set_value("${tok}", window, cx));
        })
    });
    assert_eq!(
        note(cx),
        Some(ApiKeyNote::SentAs("X-API-Key: ••••••".into()))
    );
    cx.update(|window, cx| f.view.update(cx, |v, cx| v.send(window, cx)));
    wait(cx, |cx| finished(&f.view, cx));
    f.view.read_with(cx, |v, _| {
        let body = v.shown_body().unwrap();
        assert!(body.contains("••••••") && !body.contains(TOKEN), "{body}");
        assert!(!body.to_lowercase().contains("authorization"), "{body}");
    });
    cx.update(|window, cx| {
        f.view.update(cx, |v, cx| {
            v.headers.update(cx, |rows, cx| {
                rows.add(window, cx);
                let key = rows.rows[0].key.clone();
                key.update(cx, |i, cx| i.set_value("x-api-key", window, cx));
            })
        })
    });
    assert_eq!(note(cx), Some(ApiKeyNote::Replaced("X-API-Key".into())));
}
