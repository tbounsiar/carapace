use std::time::Duration;

use futures::channel::oneshot;
use gpui_kit::base::Root;
use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, TestAppContext, Window, div,
};
use secrecy::ExposeSecret as _;

use super::dialogs::{self, ChangedKey, HostKeyQuestion, Pending, SecretAsk};
use super::prompts::{SecretKind, SecretPrompt};
use super::route::Kind;
use crate::ui::dialog_buttons::testing::{enter_down, enter_held, enter_up, tab_to, window_of};

mod interactive;

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub(super) fn window(cx: &mut TestAppContext) -> AnyWindowHandle {
    window_of(cx, |_, _| Blank)
}

fn open<T: 'static>(
    handle: AnyWindowHandle,
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut gpui_kit::App) -> Pending<T>,
) -> Pending<T> {
    let pending = cx
        .update_window(handle, |_, window, cx| build(window, cx))
        .unwrap();
    cx.run_until_parked();
    pending
}

async fn settled(handle: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.wait_for(handle, Duration::from_secs(2), |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;
}

fn question() -> HostKeyQuestion {
    HostKeyQuestion {
        hostname: "example.test".into(),
        port: 2222,
        algorithm: "ssh-ed25519".into(),
        fingerprint: "SHA256:abc".into(),
    }
}

fn changed() -> ChangedKey {
    ChangedKey {
        hostname: "example.test".into(),
        port: 22,
        algorithm: "ssh-ed25519".into(),
        fingerprint: "SHA256:new".into(),
        known: vec!["SHA256:old".into()],
    }
}

fn act(
    handle: AnyWindowHandle,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut Window, &mut gpui_kit::App),
) {
    cx.update_window(handle, |_, window, cx| f(window, cx))
        .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
async fn unknown_key_is_trusted_only_by_its_accept_button(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut answer = open(handle, cx, |w, cx| {
        dialogs::ask_host_key(question(), None, false, w, cx)
    });
    act(handle, cx, |w, cx| w.click("host-key-accept", cx));
    settled(handle, cx).await;
    assert_eq!(answer.answer.try_recv(), Ok(Some(true)));
}

#[gpui_kit::test]
async fn unknown_key_is_rejected_by_escape_enter_and_reject(cx: &mut TestAppContext) {
    let handle = window(cx);
    for key in ["escape", "enter"] {
        let mut answer = open(handle, cx, |w, cx| {
            dialogs::ask_host_key(question(), None, false, w, cx)
        });
        act(handle, cx, |w, cx| w.press(key, cx));
        settled(handle, cx).await;
        assert_eq!(answer.answer.try_recv(), Ok(Some(false)), "{key}");
    }
    let mut answer = open(handle, cx, |w, cx| {
        dialogs::ask_host_key(question(), None, false, w, cx)
    });
    act(handle, cx, |w, cx| {
        assert_eq!(w.find("host-key-reject").focused(), Some(true));
        w.click("host-key-reject", cx)
    });
    settled(handle, cx).await;
    assert_eq!(answer.answer.try_recv(), Ok(Some(false)));
}

#[gpui_kit::test]
async fn a_dialog_closed_from_outside_rejects(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut answer = open(handle, cx, |w, cx| {
        dialogs::ask_host_key(question(), None, false, w, cx)
    });
    act(handle, cx, |w, cx| {
        use gpui_kit::component::WindowExt as _;
        w.close_all_dialogs(cx)
    });
    settled(handle, cx).await;
    assert!(!matches!(answer.answer.try_recv(), Ok(Some(true))));
}

#[gpui_kit::test]
async fn a_changed_key_is_replaced_only_on_request(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut answer = open(handle, cx, |w, cx| {
        dialogs::confirm_replace(changed(), None, false, w, cx)
    });
    act(handle, cx, |w, cx| w.press("escape", cx));
    settled(handle, cx).await;
    assert_eq!(answer.answer.try_recv(), Ok(Some(false)));

    // Enter answers with the focused Close, never Replace.
    let mut answer = open(handle, cx, |w, cx| {
        dialogs::confirm_replace(changed(), None, false, w, cx)
    });
    act(handle, cx, |w, cx| {
        assert_eq!(w.find("host-key-close").focused(), Some(true));
        w.press("enter", cx)
    });
    settled(handle, cx).await;
    assert_eq!(answer.answer.try_recv(), Ok(Some(false)));

    let mut answer = open(handle, cx, |w, cx| {
        dialogs::confirm_replace(changed(), None, false, w, cx)
    });
    act(handle, cx, |w, cx| w.click("host-key-replace", cx));
    settled(handle, cx).await;
    assert_eq!(answer.answer.try_recv(), Ok(Some(true)));
}

/// Opens the question of an unknown or a changed key, which the user may not expect.
fn ask_key(
    handle: AnyWindowHandle,
    replaces: bool,
    unexpected: bool,
    cx: &mut TestAppContext,
) -> Pending<bool> {
    open(handle, cx, |w, cx| {
        if replaces {
            dialogs::confirm_replace(changed(), None, unexpected, w, cx)
        } else {
            dialogs::ask_host_key(question(), None, unexpected, w, cx)
        }
    })
}

const TRUSTS: [(bool, &str); 2] = [(false, "host-key-accept"), (true, "host-key-replace")];

#[gpui_kit::test]
async fn enter_trusts_a_key_only_on_its_button(cx: &mut TestAppContext) {
    let handle = window(cx);
    for (replaces, button) in TRUSTS {
        let mut key = ask_key(handle, replaces, false, cx);
        tab_to(button, handle, cx);
        act(handle, cx, |w, cx| w.press("enter", cx));
        settled(handle, cx).await;
        assert_eq!(key.answer.try_recv(), Ok(Some(true)), "{button}");
    }
    // On another button, Enter presses that one.
    let mut key = ask_key(handle, false, false, cx);
    tab_to("host-key-fingerprint-copy", handle, cx);
    act(handle, cx, |w, cx| w.press("enter", cx));
    assert!(shown(handle, cx, "dialog"));
    assert_eq!(key.answer.try_recv(), Ok(None));
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("SHA256:abc"));
}

struct Behind(gpui_kit::FocusHandle);

impl Render for Behind {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.0).child("terminal")
    }
}

#[gpui_kit::test]
async fn a_held_enter_trusts_no_key(cx: &mut TestAppContext) {
    let handle = window_of(cx, |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Behind(focus)
    });
    act(handle, cx, |_, _| {});
    for (replaces, _) in TRUSTS {
        act(handle, cx, enter_down);
        let mut key = ask_key(handle, replaces, false, cx);
        for _ in 0..5 {
            act(handle, cx, enter_held);
            cx.executor().advance_clock(Duration::from_millis(400));
        }
        act(handle, cx, enter_up);
        assert!(shown(handle, cx, "dialog"));
        assert_eq!(key.answer.try_recv(), Ok(None));
        act(handle, cx, |w, cx| w.press("enter", cx));
        settled(handle, cx).await;
        assert_eq!(key.answer.try_recv(), Ok(Some(false)));
    }
}

/// A Tab for the shell does not move the focus to the button that trusts the key, where an Enter
/// typed after a pause would press it.
#[gpui_kit::test]
async fn keys_typed_as_the_question_opens_trust_no_key(cx: &mut TestAppContext) {
    let handle = window(cx);
    for (replaces, _) in TRUSTS {
        let mut key = ask_key(handle, replaces, true, cx);
        for key in ["tab", "shift-tab", "tab", "space", "enter", "tab"] {
            cx.executor().advance_clock(Duration::from_millis(400));
            act(handle, cx, |w, cx| w.press(key, cx));
        }
        assert!(shown(handle, cx, "dialog"));
        assert_eq!(key.answer.try_recv(), Ok(None));
        let safe = if replaces {
            "host-key-close"
        } else {
            "host-key-reject"
        };
        act(handle, cx, |w, _| {
            assert_eq!(w.find(safe).focused(), Some(true));
        });

        cx.executor().advance_clock(Duration::from_secs(1));
        act(handle, cx, |w, cx| w.press("enter", cx));
        settled(handle, cx).await;
        assert_eq!(key.answer.try_recv(), Ok(Some(false)));
    }
}

#[gpui_kit::test]
async fn enter_trusts_a_key_on_its_button_once_the_keys_have_paused(cx: &mut TestAppContext) {
    let handle = window(cx);
    for (replaces, button) in TRUSTS {
        let mut key = ask_key(handle, replaces, true, cx);
        act(handle, cx, |w, cx| w.press("tab", cx));
        cx.executor().advance_clock(Duration::from_secs(1));
        tab_to(button, handle, cx);
        act(handle, cx, |w, cx| w.press("enter", cx));
        settled(handle, cx).await;
        assert_eq!(key.answer.try_recv(), Ok(Some(true)), "{button}");
    }
}

#[gpui_kit::test]
async fn enter_disconnects_the_hosts_behind_only_on_its_button(cx: &mut TestAppContext) {
    let handle = window(cx);
    for (confirms, answer) in [(false, false), (true, true)] {
        let mut asked = open(handle, cx, |w, cx| {
            dialogs::confirm_disconnect("bastion".into(), vec!["db".into()], w, cx)
        });
        if confirms {
            tab_to("jump-disconnect-confirm", handle, cx);
        }
        act(handle, cx, |w, cx| w.press("enter", cx));
        settled(handle, cx).await;
        assert_eq!(asked.answer.try_recv(), Ok(Some(answer)));
    }
}

#[gpui_kit::test]
async fn enter_on_the_close_button_sends_no_password(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut ask = ask(handle, cx);
    act(handle, cx, |w, cx| {
        w.input("s3cret", cx);
        w.click("credential-remember", cx);
    });
    tab_to("close", handle, cx);
    act(handle, cx, |w, cx| w.press("enter", cx));
    settled(handle, cx).await;
    assert_eq!(submitted(&mut ask), Some(None));
}

/// On the checkbox too, Enter sends the password, as in the field.
#[gpui_kit::test]
async fn enter_on_remember_submits(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut ask = ask(handle, cx);
    act(handle, cx, |w, cx| w.input("s3cret", cx));
    tab_to("credential-remember", handle, cx);
    act(handle, cx, |w, cx| w.press("enter", cx));
    assert_eq!(submitted(&mut ask), Some(Some("s3cret".to_owned())));
}

fn password() -> SecretPrompt {
    SecretPrompt {
        kind: SecretKind::Password,
        refused: true,
        in_doubt: false,
    }
}

fn ask(handle: AnyWindowHandle, cx: &mut TestAppContext) -> SecretAsk {
    let ask = cx
        .update_window(handle, |_, w, cx| {
            dialogs::ask_secret(password(), "me@example.test:22".into(), None, false, w, cx)
        })
        .unwrap();
    cx.run_until_parked();
    ask
}

fn shown(handle: AnyWindowHandle, cx: &mut TestAppContext, id: &'static str) -> bool {
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        w.try_find(id).is_some()
    })
    .unwrap()
}

/// The next submitted secret, if one is already there.
fn submitted(ask: &mut SecretAsk) -> Option<Option<String>> {
    use futures::FutureExt as _;
    ask.next()
        .now_or_never()
        .map(|c| c.map(|c| c.secret.expose_secret().to_owned()))
}

#[gpui_kit::test]
async fn the_typed_secret_comes_back_with_the_remember_choice(cx: &mut TestAppContext) {
    use futures::FutureExt as _;
    let handle = window(cx);
    let mut ask = ask(handle, cx);
    act(handle, cx, |w, cx| {
        w.input("s3cret", cx);
        w.click("credential-remember", cx);
    });
    act(handle, cx, |w, cx| w.click("credential-submit", cx));
    let credential = ask.next().now_or_never().flatten().unwrap();
    assert_eq!(credential.secret.expose_secret(), "s3cret");
    assert!(credential.remember);
}

#[gpui_kit::test]
async fn enter_submits_and_waits_for_the_server(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut ask = ask(handle, cx);
    act(handle, cx, |w, cx| {
        w.input("pw", cx);
        w.press("enter", cx);
    });
    assert_eq!(submitted(&mut ask), Some(Some("pw".to_owned())));
    // The dialog stays open while the secret is tried; another Enter sends nothing.
    assert!(shown(handle, cx, "dialog"));
    act(handle, cx, |w, cx| {
        w.input("again", cx);
        w.press("enter", cx);
    });
    assert_eq!(submitted(&mut ask), None);

    // Refused: the dialog says so and takes the next try.
    act(handle, cx, |w, cx| ask.refused(w, cx));
    assert!(ask.shows_refusal());
    act(handle, cx, |w, cx| {
        w.input("right", cx);
        w.press("enter", cx);
    });
    assert_eq!(submitted(&mut ask), Some(Some("right".to_owned())));
    act(handle, cx, |w, cx| ask.close(w, cx));
    settled(handle, cx).await;
}

#[gpui_kit::test]
async fn editing_the_field_clears_the_refusal(cx: &mut TestAppContext) {
    let handle = window(cx);
    let ask = ask(handle, cx);
    assert!(ask.shows_refusal());
    act(handle, cx, |w, cx| w.input("x", cx));
    assert!(!ask.shows_refusal());
    // Cleared again, the field shows only that it is required.
    act(handle, cx, |w, cx| w.press("backspace", cx));
    act(handle, cx, |w, cx| w.press("enter", cx));
    assert!(ask.shows_field_error());
    assert!(!ask.shows_refusal());
}

#[gpui_kit::test]
async fn an_empty_secret_is_not_submitted_and_cancel_gives_none(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut ask = ask(handle, cx);
    act(handle, cx, |w, cx| w.click("credential-submit", cx));
    assert!(shown(handle, cx, "dialog"));
    assert!(ask.shows_field_error());
    assert_eq!(submitted(&mut ask), None);
    act(handle, cx, |w, cx| w.press("escape", cx));
    settled(handle, cx).await;
    assert_eq!(submitted(&mut ask), Some(None));
}

#[gpui_kit::test]
async fn cancel_and_connect_are_footer_buttons_of_one_size(cx: &mut TestAppContext) {
    let handle = window(cx);
    let _ask = ask(handle, cx);
    cx.update_window(handle, |_, w, _| {
        let cancel = w.find("credential-cancel").bounds();
        let connect = w.find("credential-submit").bounds();
        assert_eq!(cancel.size.height, connect.size.height);
        assert!(cancel.origin.x < connect.origin.x);
        assert!(connect.size.width < cancel.size.width * 3.);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_test_secret_closes_its_dialog_on_submit(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut answer = open(handle, cx, |w, cx| {
        dialogs::ask_test_secret(password(), "me@example.test:22".into(), None, false, w, cx)
    });
    act(handle, cx, |w, cx| {
        w.input("pw", cx);
        w.press("enter", cx);
    });
    settled(handle, cx).await;
    let credential = answer.answer.try_recv().unwrap().unwrap().unwrap();
    assert_eq!(credential.secret.expose_secret(), "pw");
    assert!(!credential.remember);
}

#[gpui_kit::test]
async fn host_key_fingerprints_can_be_copied(cx: &mut TestAppContext) {
    let handle = window(cx);
    let _answer = open(handle, cx, |w, cx| {
        dialogs::ask_host_key(question(), None, false, w, cx)
    });
    act(handle, cx, |w, cx| {
        let copy = w.find("host-key-fingerprint-copy");
        assert_eq!(copy.label(), Some("Copy fingerprint"));
        w.click("host-key-fingerprint-copy", cx)
    });
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("SHA256:abc"));
    // Copying is not an answer.
    assert!(shown(handle, cx, "dialog"));
}

#[gpui_kit::test]
async fn views_observing_the_registry_see_its_changes(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;

    use carapace_core::ssh::EndReason;

    use super::registry::init_for_tests;
    use crate::ui::DotStatus;

    let connections = cx.update(init_for_tests);
    let seen = Rc::new(Cell::new(0));
    let _observe = cx.update(|cx| {
        let seen = seen.clone();
        cx.observe(&connections, move |_, _| seen.set(seen.get() + 1))
    });
    cx.update(|cx| {
        connections.update(cx, |c, cx| c.update_registry(cx, |r| r.start("h1", None)));
        connections.update(cx, |c, cx| {
            c.update_registry(cx, |r| r.ended("h1", EndReason::Lost, None))
        });
    });
    cx.run_until_parked();
    assert!(seen.get() > 0);
    let dot = cx.read(|cx| connections.read(cx).registry.status("h1", None).dot);
    assert_eq!(dot, DotStatus::Lost);
}

#[test]
fn a_closed_prompt_leaves_the_connection_idle() {
    use carapace_core::error::CommandError;

    use super::route::{Failure, final_state};
    use super::{ConnState, cancelled};

    assert_eq!(
        final_state::<()>(&Err(Failure::quiet(cancelled()))),
        ConnState::Idle
    );
    let refused = CommandError::new("host_key_changed", "host key changed");
    assert_eq!(
        final_state::<()>(&Err(Failure::quiet(refused))),
        ConnState::Failed
    );
}

#[gpui_kit::test]
async fn a_connect_dropped_while_prompting_goes_back_to_idle(cx: &mut TestAppContext) {
    use super::registry::init_for_tests;
    use crate::ui::DotStatus;

    let connections = cx.update(init_for_tests);
    let token =
        cx.update(|cx| connections.update(cx, |c, cx| c.begin(Kind::Route, "h1", None, cx)));
    let status =
        |cx: &mut TestAppContext| cx.read(|cx| connections.read(cx).registry.status("h1", None));
    assert!(status(cx).busy);
    let unfinished = cx.update(|cx| super::route::Unfinished {
        kind: Kind::Route,
        connect: Some((connections.clone(), "h1".to_owned(), token)),
        cx: cx.to_async(),
    });
    drop(unfinished);
    cx.run_until_parked();
    let now = status(cx);
    assert!(!now.busy);
    assert_eq!(now.dot, DotStatus::Idle);
}

#[gpui_kit::test]
async fn a_second_connect_joins_the_running_one(cx: &mut TestAppContext) {
    use futures::FutureExt as _;

    use super::ConnState;
    use super::registry::{SharedFlow, init_for_tests};

    let connections = cx.update(init_for_tests);
    let first =
        cx.update(|cx| connections.update(cx, |c, cx| c.begin(Kind::Route, "h1", None, cx)));
    let (stop, _stopped) = oneshot::channel();
    let flow: SharedFlow = futures::future::pending().boxed_local().shared();
    cx.update(|cx| connections.update(cx, |c, _| c.track("h1".into(), first, &flow, stop)));
    assert!(cx.read(|cx| connections.read(cx).running("h1").is_some()));

    // An end reported by an older connect does not touch the one under way.
    cx.update(|cx| {
        connections.update(cx, |c, cx| {
            c.finish(Kind::Route, "h1", first - 1, ConnState::Idle, cx)
        })
    });
    assert!(cx.read(|cx| connections.read(cx).registry.status("h1", None).busy));

    // Once nobody waits on it, the flow is gone and a new connect starts its own.
    drop(flow);
    assert!(cx.read(|cx| connections.read(cx).running("h1").is_none()));
    cx.update(|cx| {
        connections.update(cx, |c, cx| {
            c.finish(Kind::Route, "h1", first, ConnState::Failed, cx)
        })
    });
    assert!(!cx.read(|cx| connections.read(cx).registry.status("h1", None).busy));
}

#[gpui_kit::test]
async fn a_dropped_prompt_closes_its_dialog(cx: &mut TestAppContext) {
    let handle = window(cx);
    let ask = ask(handle, cx);
    assert!(shown(handle, cx, "dialog"));
    drop(ask);
    cx.run_until_parked();
    assert!(!shown(handle, cx, "dialog"));
}

#[gpui_kit::test]
async fn a_secret_being_tried_can_be_given_up(cx: &mut TestAppContext) {
    use futures::FutureExt as _;
    let handle = window(cx);
    let mut ask = ask(handle, cx);
    act(handle, cx, |w, cx| {
        w.input("pw", cx);
        w.press("enter", cx);
    });
    assert_eq!(submitted(&mut ask), Some(Some("pw".to_owned())));
    assert!(ask.given_up().now_or_never().is_none());
    act(handle, cx, |w, cx| w.click("credential-cancel", cx));
    assert_eq!(ask.given_up().now_or_never(), Some(Ok(())));
    assert!(!shown(handle, cx, "dialog"));

    // A dialog closed by the connect gives nothing up.
    let ask = self::ask(handle, cx);
    let given_up = ask.given_up();
    act(handle, cx, |w, cx| ask.close(w, cx));
    assert_ne!(given_up.now_or_never(), Some(Ok(())));
}

#[gpui_kit::test]
async fn enter_on_the_cancel_button_of_a_secret_cancels(cx: &mut TestAppContext) {
    let handle = window(cx);
    let mut ask = ask(handle, cx);
    act(handle, cx, |w, cx| w.input("pw", cx));
    tab_to("credential-cancel", handle, cx);
    act(handle, cx, |w, cx| w.press("enter", cx));
    assert_eq!(submitted(&mut ask), Some(None));
    assert!(!shown(handle, cx, "dialog"));
}

#[gpui_kit::test]
fn callers_joining_one_connect_start_its_tunnels_once(cx: &mut TestAppContext) {
    use carapace_core::config::model::AuthMethod;
    use carapace_core::config::{HostInput, TunnelInput};
    use carapace_core::ssh::test_server::{Connected, manager_for, start_server};

    use crate::backend::{Backend, NoLauncher};
    use crate::model::AppModel;

    cx.executor().allow_parking();
    let runtime = Backend::test_runtime();
    let server = runtime.block_on(start_server(94));
    let Connected {
        _dir: keys,
        manager,
        secrets,
        ..
    } = manager_for(&server, "unused");
    let home = tempfile::tempdir().unwrap();
    let backend = Backend::for_tests_with(
        home.path().to_path_buf(),
        runtime,
        secrets,
        manager,
        std::sync::Arc::new(NoLauncher),
    );
    let host = backend
        .store
        .create_host(
            None,
            None,
            &HostInput {
                name: "db-1".into(),
                hostname: "127.0.0.1".into(),
                port: server.port.to_string(),
                username: "me".into(),
                auth: AuthMethod::Key {
                    key_path: keys.path().join("id_ed25519").to_string_lossy().into(),
                    passphrase: None,
                },
                jump_host_id: None,
            },
        )
        .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    backend
        .store
        .set_tunnels(
            &host.id,
            &[TunnelInput {
                id: None,
                label: None,
                local_port: port,
                remote_host: "127.0.0.1".into(),
                remote_port: "9".into(),
                start_at_connect: true,
            }],
        )
        .unwrap();
    let handle = window(cx);
    let running = cx.update(|cx| {
        cx.set_global(backend);
        crate::model::init(cx);
        super::registry::init_for_tests(cx);
        crate::tunnels::init_for_tests(cx)
    });
    let poll = |cx: &mut TestAppContext, done: &dyn Fn(&mut TestAppContext) -> bool| {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out");
    };
    poll(cx, &|cx| {
        cx.read(|cx| AppModel::global(cx).read(cx).host(&host.id).is_some())
    });

    // Three callers before the connection is up: the last two join the first one's flow.
    let calls: Vec<_> = (0..3)
        .map(|_| {
            cx.update_window(handle, |_, window, cx| {
                super::connect(host.id.clone(), None, window, cx)
            })
            .unwrap()
        })
        .collect();
    let joined: Vec<_> = calls
        .into_iter()
        .map(|call| cx.spawn(async move |_| call.await))
        .collect();
    poll(cx, &|cx| {
        cx.read(|cx| running.read(cx).listening_on(&host.id)) == 1
    });
    for call in joined {
        let info = cx.foreground_executor().block_test(call).unwrap();
        assert_eq!(info.host_id, host.id);
    }
    assert_eq!(
        cx.read(|cx| running.read(cx).at_connect_runs_for_tests()),
        1
    );

    // A connect on the open connection reuses it and starts nothing.
    let again = cx
        .update_window(handle, |_, window, cx| {
            super::connect(host.id.clone(), None, window, cx)
        })
        .unwrap();
    let again = cx.spawn(async move |_| again.await);
    poll(cx, &|_| true);
    cx.foreground_executor().block_test(again).unwrap();
    assert_eq!(
        cx.read(|cx| running.read(cx).at_connect_runs_for_tests()),
        1
    );
    assert_eq!(cx.read(|cx| running.read(cx).listening_on(&host.id)), 1);
    drop(server);
}
