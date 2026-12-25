use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use carapace_core::config::model::{
    ApiKeyPlace, HttpMethod, Part, PartKind, Request, RequestAuth, RequestBody, RequestDefinition,
    RequestSettings, Row,
};
use carapace_core::config::{EnvironmentKind, HistoryMode, SettingsPatch};
use carapace_core::http::history::History;
use carapace_core::secrets::MemoryBackend;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, Focusable as _, TestAppContext, px, size,
};

use super::settings::UsageLine;
use super::{Entry, HistoryView, Listing, Opened, when};
use crate::backend::{Backend, BackendExt as _};
use crate::http::view::{AuthKind, BodyKind, Phase, RequestView, ResponseTab};
use crate::model::AppModel;

/// Answers every request with a JSON body and a session cookie.
fn server() -> u16 {
    const BODY: &str = r#"{"access_token":"tok-from-server"}"#;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 8192];
            let n = s.read(&mut buf).unwrap_or(0);
            if buf[..n].windows(5).any(|w| w == b"/slow") {
                std::thread::sleep(Duration::from_millis(1500));
            }
            let response = format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nSet-Cookie: sid=cookie-9f\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                BODY.len()
            );
            let _ = s.write_all(response.as_bytes());
        }
    });
    port
}

/// A port nothing listens on.
fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct Fixture {
    dir: tempfile::TempDir,
    keychain: Arc<MemoryBackend>,
    request: Request,
    project: String,
    /// "Dev" and "Prod" of the project.
    environments: [String; 2],
    view: Entity<RequestView>,
    window: AnyWindowHandle,
}

impl Fixture {
    fn new(port: u16, cx: &mut TestAppContext) -> Self {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (backend, keychain) = Backend::for_tests(dir.path().to_path_buf());
        let project = backend.store.create_project("Shop").unwrap().id;
        let environments = [
            ("Dev", EnvironmentKind::Development),
            ("Prod", EnvironmentKind::Production),
        ]
        .map(|(name, kind)| {
            backend
                .store
                .create_environment(&project, name, kind)
                .unwrap()
                .id
        });
        let definition = RequestDefinition {
            url: format!("http://127.0.0.1:{port}/users"),
            ..RequestDefinition::default()
        };
        let request = backend
            .store
            .create_request(Some(&project), None, "Users", Some(&definition))
            .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(backend);
            crate::settings::init(cx);
            crate::model::init(cx);
            crate::shell::workspace::init(cx);
            crate::http::init(cx);
        });
        let mut view = None;
        let shown = request.clone();
        let window = cx.open_window(size(px(900.), px(900.)), |window, cx| {
            let request = cx.new(|cx| RequestView::new(shown, window, cx));
            view = Some(request.clone());
            Root::new(request, window, cx)
        });
        let f = Self {
            dir,
            keychain,
            request,
            project,
            environments,
            view: view.unwrap(),
            window: window.into(),
        };
        f.wait(cx, "the model", |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).config.is_some())
        });
        f
    }

    fn wait(
        &self,
        cx: &mut TestAppContext,
        what: &str,
        done: impl Fn(&mut TestAppContext) -> bool,
    ) {
        for _ in 0..800 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    /// Whether a Kit element shows. Plain elements are not seen by the test queries: tests
    /// name the buttons next to them.
    fn shows(&self, id: &'static str, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, w, cx| {
            w.render_frame(cx);
            w.try_find(id).is_some()
        })
        .unwrap()
    }

    fn wait_for(&self, id: &'static str, cx: &mut TestAppContext) {
        self.wait(cx, id, |cx| self.shows(id, cx));
    }

    fn wait_gone(&self, id: &'static str, cx: &mut TestAppContext) {
        self.wait(cx, id, |cx| !self.shows(id, cx));
        // A dialog closed from the keyboard gives the focus back once it has faded out.
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }

    fn focused(&self, id: &'static str, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, w, cx| {
            w.render_frame(cx);
            w.find(id).focused() == Some(true)
        })
        .unwrap()
    }

    fn click(&self, id: &'static str, cx: &mut TestAppContext) {
        self.wait_for(id, cx);
        cx.update_window(self.window, |_, w, cx| w.click(id, cx))
            .unwrap();
        cx.run_until_parked();
    }

    fn press(&self, key: &str, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, w, cx| {
            w.render_frame(cx);
            w.press(key, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn label(&self, id: &'static str, cx: &mut TestAppContext) -> String {
        cx.update_window(self.window, |_, w, cx| {
            w.render_frame(cx);
            w.find(id).label().unwrap_or_default().to_owned()
        })
        .unwrap()
    }

    fn in_history<T>(
        &self,
        cx: &mut TestAppContext,
        read: impl FnOnce(&HistoryView, &gpui_kit::App) -> T,
    ) -> Option<T> {
        self.view
            .read_with(cx, |v, cx| v.history.as_ref().map(|h| read(h.read(cx), cx)))
    }

    /// Opens the selected entry and waits for its contents.
    fn open_entry(&self, cx: &mut TestAppContext) {
        self.press("enter", cx);
        self.wait(cx, "the entry", |cx| {
            self.in_history(cx, |h, _| {
                matches!(
                    &h.entry,
                    Some(Entry {
                        detail: Opened::Ready(_),
                        ..
                    })
                )
            }) == Some(true)
        });
    }

    fn wait_empty(&self, cx: &mut TestAppContext) {
        self.wait(cx, "an empty list", |cx| {
            self.in_history(
                cx,
                |h, _| matches!(&h.list, Listing::Ready(rows) if rows.is_empty()),
            ) == Some(true)
        });
        assert!(!self.shows("history-clear", cx));
    }

    fn not_recorded(&self, cx: &mut TestAppContext) -> Option<String> {
        self.view
            .read_with(cx, |v, _| v.not_recorded.as_ref().map(|t| t.to_string()))
    }

    fn activate(&self, environment: usize, cx: &mut TestAppContext) {
        let id = self.environments[environment].clone();
        cx.update(|cx| {
            cx.backend()
                .store
                .set_active_environment(&self.project, Some(&id))
                .unwrap();
            AppModel::global(cx).update(cx, |m, cx| m.reload(cx));
        });
        self.wait(cx, "the environment", |cx| {
            self.view.read_with(cx, |v, cx| {
                v.environment(cx).is_some_and(|(now, _)| now == id)
            })
        });
    }

    fn history(&self, cx: &mut TestAppContext) -> Arc<History> {
        cx.read(|cx| cx.backend().history.clone())
    }

    fn entries(&self, cx: &mut TestAppContext) -> usize {
        self.history(cx).list(&self.request.id).unwrap().len()
    }

    /// Sends, and waits for the response and its entry.
    fn send(&self, cx: &mut TestAppContext) {
        let before = self.entries(cx);
        self.start_send(cx);
        self.wait(cx, "the entry", |cx| self.entries(cx) == before + 1);
        cx.run_until_parked();
    }

    fn start_send(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, w, cx| {
            self.view.update(cx, |v, cx| v.send(w, cx));
        })
        .unwrap();
        self.wait(cx, "the response", |cx| {
            self.view
                .read_with(cx, |v, _| !v.sending() && !matches!(v.phase, Phase::Idle))
        });
    }

    fn set_method(&self, method: HttpMethod, cx: &mut TestAppContext) {
        self.view.update(cx, |v, cx| v.set_method(method, cx));
        cx.run_until_parked();
    }

    fn method(&self, cx: &mut TestAppContext) -> HttpMethod {
        self.view.read_with(cx, |v, cx| v.draft(cx).method)
    }

    fn set_mode(&self, mode: HistoryMode, cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::settings::update(
                SettingsPatch {
                    request_history: Some(mode),
                    ..Default::default()
                },
                cx,
            )
        });
        self.wait(cx, "the setting", |cx| {
            cx.read(|cx| super::mode(cx) == mode)
        });
    }
}

#[gpui_kit::test]
fn a_send_is_listed_and_opens_with_the_keyboard(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.click("resp-history", cx);
    f.wait_empty(cx);
    f.press("escape", cx);
    f.wait_gone("history-back", cx);
    assert!(f.focused("resp-history", cx));

    f.activate(1, cx);
    f.send(cx);
    f.click("resp-history", cx);
    f.wait_for("history-delete-0", cx);
    let row = f.history(cx).list(&f.request.id).unwrap().remove(0);
    let spoken = super::render::spoken(&row);
    assert!(
        spoken.starts_with("201 Created, GET, http://127.0.0.1:"),
        "{spoken}"
    );
    assert!(spoken.contains(&when(row.at)), "{spoken}");
    assert!(spoken.ends_with("in Prod, production"), "{spoken}");
    assert_eq!(
        f.label("history-delete-0", cx),
        format!("Delete entry, {}", when(row.at))
    );

    f.open_entry(cx);
    // Bodies are off: the entry opens on what was sent.
    assert_eq!(
        f.in_history(cx, |h, _| h.entry.as_ref().unwrap().tab),
        Some(ResponseTab::Request)
    );
    assert!(!f.shows("resp-copy", cx));
    f.press("escape", cx);
    f.wait_for("history-clear", cx);
    f.press("escape", cx);
    f.wait_gone("history-back", cx);
    assert!(f.focused("resp-history", cx));
}

#[gpui_kit::test]
fn a_stored_body_shows_pretty_and_its_cookie_does_not(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.set_mode(HistoryMode::WithBodies, cx);
    f.send(cx);
    f.click("resp-history", cx);
    f.wait_for("history-delete-0", cx);
    f.open_entry(cx);
    f.wait_for("resp-copy", cx);
    let body = |cx: &mut TestAppContext| {
        f.in_history(cx, |h, cx| h.body.read(cx).value().to_string())
            .unwrap()
    };
    f.wait(cx, "the formatted body", |cx| body(cx).contains('\n'));
    f.click("resp-pretty", cx);
    assert_eq!(body(cx), r#"{"access_token":"tok-from-server"}"#);
    let id = f.history(cx).list(&f.request.id).unwrap()[0].id.clone();
    let detail = f.history(cx).detail(&id).unwrap();
    assert!(!format!("{detail:?}").contains("cookie-9f"));
}

#[gpui_kit::test]
fn restore_asks_before_it_replaces_changes_and_can_be_undone(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.activate(1, cx);
    f.set_method(HttpMethod::Post, cx);
    f.send(cx);
    f.activate(0, cx);
    f.set_method(HttpMethod::Put, cx);

    f.click("resp-history", cx);
    f.wait_for("history-delete-0", cx);
    f.open_entry(cx);
    f.click("history-restore", cx);
    f.wait_for("history-confirm-cancel", cx);
    assert!(f.focused("history-confirm-cancel", cx));
    f.press("enter", cx);
    f.wait_gone("history-confirm", cx);
    assert_eq!(f.method(cx), HttpMethod::Put);

    f.click("history-restore", cx);
    f.click("history-confirm", cx);
    f.wait_for("req-restored-undo", cx);
    assert_eq!(f.method(cx), HttpMethod::Post);
    let note = f.view.read_with(cx, |v, cx| v.restored_note(cx).unwrap());
    assert!(
        note.ends_with("restored, not saved. It was sent in Prod; Send now uses Dev."),
        "{note}"
    );
    // Only Save changes the saved request.
    f.view.read_with(cx, |v, cx| {
        assert_eq!(v.saved.method, HttpMethod::Get);
        assert!(v.dirty(cx));
    });

    f.click("req-restored-undo", cx);
    f.wait_gone("req-restored-undo", cx);
    assert_eq!(f.method(cx), HttpMethod::Put);
}

#[gpui_kit::test]
fn the_restored_line_goes_at_the_next_edit(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.set_method(HttpMethod::Post, cx);
    f.send(cx);
    f.set_method(HttpMethod::Get, cx);
    f.click("resp-history", cx);
    f.wait_for("history-delete-0", cx);
    f.open_entry(cx);
    // Nothing unsaved: no question.
    f.click("history-restore", cx);
    f.wait_for("req-restored-undo", cx);
    assert_eq!(f.method(cx), HttpMethod::Post);
    f.set_method(HttpMethod::Delete, cx);
    assert!(!f.shows("req-restored-undo", cx));
    f.set_method(HttpMethod::Post, cx);
    assert!(!f.shows("req-restored-undo", cx));
}

#[gpui_kit::test]
fn restore_brings_every_kind_of_request_and_undo_every_field(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    let row = |name: &str, value: &str, enabled| Row {
        name: name.into(),
        value: value.into(),
        enabled,
    };
    let rows = vec![row("a", "1", true), row("b", "${x}", false)];
    let bodies = [
        RequestBody::None,
        RequestBody::Raw {
            text: "plain".into(),
            content_type: "text/csv".into(),
        },
        RequestBody::Json {
            text: "{\"a\": 1}".into(),
        },
        RequestBody::Form {
            fields: rows.clone(),
        },
        RequestBody::Multipart {
            parts: vec![Part {
                kind: PartKind::Text,
                name: "p".into(),
                value: "v".into(),
                enabled: false,
            }],
        },
    ];
    let auths = [
        RequestAuth::ApiKey {
            place: ApiKeyPlace::Query,
            name: "key".into(),
            value: Some("${k}".into()),
        },
        RequestAuth::Basic {
            username: "u".into(),
            password: Some("${p}".into()),
        },
        RequestAuth::Bearer {
            token: Some("${t}".into()),
        },
        RequestAuth::Basic {
            username: "u2".into(),
            password: None,
        },
        RequestAuth::None,
    ];
    // Text typed for a body and a token the request does not use any more.
    cx.update_window(f.window, |_, w, cx| {
        f.view.update(cx, |v, cx| {
            v.set_body_kind(BodyKind::Json, cx);
            v.body_text
                .update(cx, |e, cx| e.set_value("{\"long\": true}", w, cx));
            v.set_auth_kind(AuthKind::Bearer, cx);
            v.token.update(cx, |i, cx| i.set_value("${old}", w, cx));
            v.set_body_kind(BodyKind::None, cx);
            v.set_auth_kind(AuthKind::None, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    let before = f.view.read_with(cx, |v, cx| {
        assert!(!v.dirty(cx));
        v.draft(cx)
    });
    for (body, auth) in bodies.into_iter().zip(auths) {
        let sent = RequestDefinition {
            method: HttpMethod::Patch,
            url: "http://h.example/x?q=1".into(),
            query: rows.clone(),
            headers: rows.clone(),
            body,
            auth,
            settings: RequestSettings {
                follow_redirects: false,
                timeout_secs: 7,
            },
            via_host_id: Some("00000000-0000-4000-8000-000000000001".into()),
        };
        cx.update_window(f.window, |_, w, cx| {
            f.view
                .update(cx, |v, cx| v.restore(sent.clone(), 0, None, w, cx))
        })
        .unwrap();
        cx.run_until_parked();
        f.view.read_with(cx, |v, cx| assert_eq!(v.draft(cx), sent));
        f.click("req-restored-undo", cx);
        f.view.read_with(cx, |v, cx| {
            assert_eq!(v.draft(cx), before);
            assert_eq!(v.body_text.read(cx).value(), "{\"long\": true}");
            assert_eq!(v.token.read(cx).value(), "${old}");
        });
    }
}

#[gpui_kit::test]
fn deleting_and_clearing_ask_first(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    for _ in 0..3 {
        f.send(cx);
    }
    f.click("resp-history", cx);
    f.wait_for("history-delete-2", cx);
    f.press("down", cx);
    let ids = |cx: &mut TestAppContext| -> Vec<String> {
        let rows = f.history(cx).list(&f.request.id).unwrap();
        rows.into_iter().map(|r| r.id).collect()
    };
    let before = ids(cx);
    f.press("delete", cx);
    f.wait_for("history-confirm-cancel", cx);
    f.press("enter", cx);
    f.wait_gone("history-confirm", cx);
    assert_eq!(ids(cx), before);

    f.press("delete", cx);
    f.wait_for("history-confirm-cancel", cx);
    // Enter acts on the button that has the focus.
    f.press("tab", cx);
    f.press("enter", cx);
    f.wait_gone("history-delete-2", cx);
    assert_eq!(ids(cx), [before[0].clone(), before[2].clone()]);
    f.wait(cx, "the next entry selected", |cx| {
        f.in_history(cx, |h, _| h.selected_row().map(|r| r.id.clone()))
            == Some(Some(before[2].clone()))
    });

    f.click("history-clear", cx);
    f.click("history-confirm", cx);
    f.wait_empty(cx);
    assert_eq!(f.entries(cx), 0);
}

#[gpui_kit::test]
fn a_send_shows_its_response_and_a_late_one_joins_the_list(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.send(cx);
    f.click("resp-history", cx);
    f.wait_for("history-delete-0", cx);
    let slow = f
        .view
        .read_with(cx, |v, cx| v.draft(cx).url.replace("/users", "/slow"));
    cx.update_window(f.window, |_, w, cx| {
        f.view.update(cx, |v, cx| {
            v.url.update(cx, |i, cx| i.set_value(slow, w, cx));
        });
        let history = f.view.read(cx).history.clone().unwrap();
        history.focus_handle(cx).focus(w, cx);
    })
    .unwrap();
    f.press(
        if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        },
        cx,
    );
    f.wait_gone("history-back", cx);
    // Opened while the send runs: it stays, with the new entry on top.
    f.click("resp-history", cx);
    f.wait_for("history-delete-0", cx);
    assert!(f.view.read_with(cx, |v, _| v.sending()));
    assert!(!f.shows("history-delete-1", cx));
    f.wait_for("history-delete-1", cx);
    assert!(f.shows("history-back", cx));
}

#[gpui_kit::test]
fn a_failed_send_is_listed_with_its_reason(cx: &mut TestAppContext) {
    let f = Fixture::new(closed_port(), cx);
    f.send(cx);
    let rows = f.history(cx).list(&f.request.id).unwrap();
    let spoken = super::render::spoken(&rows[0]);
    assert!(
        spoken.starts_with("Failed, GET, ") && spoken.contains("Could not reach 127.0.0.1"),
        "{spoken}"
    );
}

#[gpui_kit::test]
fn a_late_delete_leaves_another_open_entry_alone(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.send(cx);
    f.send(cx);
    f.click("resp-history", cx);
    f.wait_for("history-delete-1", cx);
    f.open_entry(cx);
    let old = f.history(cx).list(&f.request.id).unwrap()[1].id.clone();
    let history = f.history(cx);
    cx.update_window(f.window, |_, w, cx| {
        let view = f.view.read(cx).history.clone().unwrap();
        view.update(cx, |h, cx| {
            let id = old.clone();
            h.change(
                Some(old),
                move || history.delete(&id),
                || "Entry not deleted".into(),
                w,
                cx,
            )
        });
    })
    .unwrap();
    f.wait(cx, "the shorter list", |cx| {
        f.in_history(cx, |h, _| h.rows().len()) == Some(1)
    });
    assert_eq!(f.in_history(cx, |h, _| h.entry.is_some()), Some(true));

    // Emptied from the settings: nothing of it stays on screen.
    let line = cx.new(UsageLine::new);
    cx.update_window(f.window, |_, w, cx| super::settings::clear_all(w, cx))
        .unwrap();
    f.wait_empty(cx);
    assert_eq!(f.in_history(cx, |h, _| h.entry.is_some()), Some(false));
    f.wait(cx, "the usage", |cx| {
        line.read_with(cx, |l, _| l.text() == "No entries")
    });
}

#[gpui_kit::test]
fn a_damaged_file_is_said_and_only_replaced_on_demand(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    let path = f.dir.path().join(carapace_core::http::history::FILE_NAME);
    let damaged = vec![7u8; 8192];
    std::fs::write(&path, &damaged).unwrap();
    f.start_send(cx);
    f.wait(cx, "the reason", |cx| f.not_recorded(cx).is_some());
    f.view
        .read_with(cx, |v, _| assert!(matches!(v.phase, Phase::Done(_))));
    assert_eq!(
        f.not_recorded(cx).unwrap(),
        "Not added to history: the history file cannot be read"
    );
    f.click("resp-history", cx);
    f.wait_for("history-retry", cx);
    f.click("history-start-new", cx);
    f.click("history-confirm-cancel", cx);
    f.wait_gone("history-confirm", cx);
    assert_eq!(std::fs::read(&path).unwrap(), damaged);

    f.click("history-start-new", cx);
    f.click("history-confirm", cx);
    f.wait_empty(cx);
    f.send(cx);
    assert_eq!(f.not_recorded(cx), None);
}

#[gpui_kit::test]
fn a_locked_keychain_is_said_and_retried(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.keychain.set_failing(true);
    f.start_send(cx);
    f.wait(cx, "the reason", |cx| f.not_recorded(cx).is_some());
    f.keychain.set_failing(false);
    f.send(cx);
    // The key stays in memory once read: another run of the app reads it again.
    cx.update(|cx| {
        let (home, secrets) = (f.dir.path().to_path_buf(), cx.backend().secrets.clone());
        let next = Arc::new(History::new(&home, secrets));
        cx.global_mut::<Backend>().history = next;
    });
    f.keychain.set_failing(true);
    f.click("resp-history", cx);
    f.wait_for("history-retry", cx);
    assert!(!f.shows("history-start-new", cx));
    f.keychain.set_failing(false);
    f.click("history-retry", cx);
    f.wait_for("history-delete-0", cx);
}

#[gpui_kit::test]
fn history_off_is_said_with_and_without_entries(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.set_mode(HistoryMode::Off, cx);
    f.start_send(cx);
    f.click("resp-history", cx);
    f.wait_for("history-open-settings", cx);
    assert_eq!(f.entries(cx), 0);
    f.press("escape", cx);

    f.set_mode(HistoryMode::WithoutBodies, cx);
    f.send(cx);
    f.set_mode(HistoryMode::Off, cx);
    f.click("resp-history", cx);
    f.wait_for("history-delete-0", cx);
}

#[gpui_kit::test]
fn deleting_a_project_takes_its_history_along(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.send(cx);
    f.send(cx);
    let sentence = cx
        .update_window(f.window, |_, w, cx| {
            super::deleted_with(vec![f.request.id.clone()], w, cx)
        })
        .unwrap();
    f.wait(cx, "the count", |_| !sentence.borrow().is_empty());
    assert_eq!(
        *sentence.borrow(),
        " Its 2 history entries are deleted too."
    );

    cx.update_window(f.window, |_, w, cx| {
        crate::manage::delete_project(f.project.clone(), w, cx)
    })
    .unwrap();
    f.wait_for("dialog", cx);
    f.press("enter", cx);
    f.wait(cx, "the project gone", |cx| {
        cx.read(|cx| AppModel::global(cx).read(cx).project(&f.project).is_none())
    });
    f.wait(cx, "the history gone", |cx| f.entries(cx) == 0);
}

#[gpui_kit::test]
fn deleting_a_request_takes_its_history_along(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    f.send(cx);
    cx.update_window(f.window, |_, w, cx| {
        crate::http::delete_request(f.request.id.clone(), w, cx)
    })
    .unwrap();
    f.wait_for("dialog", cx);
    f.press("enter", cx);
    f.wait(cx, "the history gone", |cx| f.entries(cx) == 0);
}

#[gpui_kit::test]
fn settings_say_how_much_is_kept(cx: &mut TestAppContext) {
    let f = Fixture::new(server(), cx);
    let text = |line: &Entity<UsageLine>, cx: &mut TestAppContext| {
        f.wait(cx, "the usage", |cx| {
            line.read_with(cx, |l, _| l.usage.is_some())
        });
        line.read_with(cx, |l, _| l.text().to_string())
    };
    let line = cx.new(UsageLine::new);
    assert_eq!(text(&line, cx), "No entries");
    f.send(cx);
    let line = cx.new(UsageLine::new);
    let shown = text(&line, cx);
    assert!(shown.starts_with("1 entry, "), "{shown}");
}
