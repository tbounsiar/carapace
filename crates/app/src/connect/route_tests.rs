//! Connects through jump hosts, from the click to real SSH servers in this process.

use std::time::Duration;

use carapace_core::config::HostInput;
use carapace_core::config::model::AuthMethod;
use carapace_core::error::CommandError;
use carapace_core::resolve;
use carapace_core::secrets::{MemoryBackend, SecretKind};
use carapace_core::ssh::ConnectionInfo;
use carapace_core::ssh::test_server::{
    SERVER_PASSWORD, TestServer, isolated_manager_with, start_server, trust_in,
};
use carapace_core::terminal::CloseReason;
use gpui_kit::base::Root;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, Task, TestAppContext, px, size};

use super::registry::init_for_tests;
use super::tests::window;
use super::{Connections, DotStatus};
use crate::backend::{Backend, BackendExt as _, NoLauncher};
use crate::model::AppModel;
use crate::terminal::{Phase, TerminalView};

struct Chain {
    window: AnyWindowHandle,
    connections: Entity<Connections>,
    servers: Vec<TestServer>,
    /// Each host is reached through the one before it.
    hosts: Vec<String>,
    _dirs: [tempfile::TempDir; 2],
}

type Connect = Task<Result<ConnectionInfo, CommandError>>;

impl Chain {
    fn new(cx: &mut TestAppContext, seed: u8, names: &[&str]) -> Self {
        cx.executor().allow_parking();
        let runtime = Backend::test_runtime();
        let servers: Vec<TestServer> = (0..names.len() as u8)
            .map(|i| runtime.block_on(start_server(seed + i)))
            .collect();
        let (home, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for server in &servers {
            trust_in(keys.path(), server);
        }
        let (secrets, _) = MemoryBackend::store();
        let guard = runtime.enter();
        let manager = isolated_manager_with(keys.path(), secrets.clone());
        drop(guard);
        let backend = Backend::for_tests_with(
            home.path().to_path_buf(),
            runtime,
            secrets,
            manager,
            std::sync::Arc::new(NoLauncher),
        );
        let mut hosts: Vec<String> = Vec::new();
        for (name, server) in names.iter().zip(&servers) {
            let host = backend.store.create_host(
                None,
                None,
                &HostInput {
                    name: (*name).into(),
                    hostname: "127.0.0.1".into(),
                    port: server.port.to_string(),
                    username: "me".into(),
                    auth: AuthMethod::Password { password: None },
                    jump_host_id: hosts.last().cloned(),
                },
            );
            hosts.push(host.unwrap().id);
        }
        let window = window(cx);
        let connections = cx.update(|cx| {
            cx.set_global(backend);
            crate::model::init(cx);
            crate::tunnels::init_for_tests(cx);
            let connections = init_for_tests(cx);
            connections.update(cx, |c, cx| c.follow_ends(cx));
            connections
        });
        let chain = Self {
            window,
            connections,
            servers,
            hosts,
            _dirs: [home, keys],
        };
        let last = chain.hosts.last().unwrap().clone();
        poll(cx, "the model", |cx| {
            cx.read(|cx| AppModel::global(cx).read(cx).host(&last).is_some())
        });
        chain
    }

    /// Saves the right password of a host, so that it connects without a prompt.
    fn save_password(&self, i: usize, cx: &mut TestAppContext) {
        cx.read(|cx| {
            let target = resolve::target(&cx.backend().store, &self.hosts[i], None).unwrap();
            let kind = SecretKind::Password;
            cx.backend()
                .secrets
                .set_saved(
                    target.saved.as_ref().unwrap(),
                    kind,
                    &target.bound_to(kind),
                    &SERVER_PASSWORD.into(),
                )
                .unwrap();
        });
    }

    fn connect(&self, i: usize, cx: &mut TestAppContext) -> Connect {
        let id = self.hosts[i].clone();
        cx.update_window(self.window, |_, w, cx| super::connect(id, None, w, cx))
            .unwrap()
    }

    fn cancel(&self, i: usize, cx: &mut TestAppContext) {
        cx.update(|cx| super::cancel(&self.hosts[i], None, cx));
    }

    fn shows(&self, id: &'static str, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, w, cx| {
            w.render_frame(cx);
            w.try_find(id).is_some()
        })
        .unwrap()
    }

    fn wait_for(&self, id: &'static str, cx: &mut TestAppContext) {
        poll(cx, id, |cx| self.shows(id, cx));
    }

    fn click(&self, id: &'static str, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, w, cx| {
            w.render_frame(cx);
            w.click(id, cx)
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// Answers the password prompt that is open.
    fn type_password(&self, cx: &mut TestAppContext) {
        self.wait_for("credential-submit", cx);
        cx.update_window(self.window, |_, w, cx| {
            w.input(SERVER_PASSWORD, cx);
            w.press("enter", cx);
        })
        .unwrap();
    }

    fn dot(&self, i: usize, cx: &mut TestAppContext) -> DotStatus {
        cx.read(|cx| {
            let c = self.connections.read(cx);
            c.registry.status(&self.hosts[i], None).dot
        })
    }

    fn word(&self, i: usize, cx: &mut TestAppContext) -> String {
        cx.read(|cx| {
            let c = self.connections.read(cx);
            c.registry.status(&self.hosts[i], None).word.to_string()
        })
    }

    fn notifications(&self, cx: &mut TestAppContext) -> usize {
        cx.update_window(self.window, |_, w, cx| w.notifications(cx).len())
            .unwrap()
    }

    /// A terminal tab on a host, which fills the window of the chain from now on.
    fn terminal(&mut self, i: usize, cx: &mut TestAppContext) -> Entity<TerminalView> {
        let id = self.hosts[i].clone();
        let mut tab = None;
        let window = cx.open_window(size(px(800.), px(600.)), |window, cx| {
            let terminals = cx.backend().terminals.clone();
            let view = cx.new(|cx| TerminalView::new(id, 1, terminals, cx));
            tab = Some(view.clone());
            Root::new(view, window, cx)
        });
        self.window = window.into();
        tab.unwrap()
    }

    fn sessions(&self) -> Vec<usize> {
        self.servers.iter().map(|s| s.open_sessions()).collect()
    }
}

fn poll(cx: &mut TestAppContext, what: &str, done: impl Fn(&mut TestAppContext) -> bool) {
    for _ in 0..800 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        // Timers of the app (retries, dialog closing) run on the test clock.
        cx.executor().advance_clock(Duration::from_millis(50));
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("never happened: {what}");
}

/// Checks `holds` while everything that could undo it has time to happen, on the servers too.
fn stays(cx: &mut TestAppContext, what: &str, holds: impl Fn(&mut TestAppContext) -> bool) {
    for _ in 0..50 {
        cx.run_until_parked();
        assert!(holds(cx), "no longer true: {what}");
        cx.executor().advance_clock(Duration::from_millis(50));
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn finish(task: Connect, cx: &mut TestAppContext) -> Result<ConnectionInfo, CommandError> {
    let done = cx.spawn(async move |_| task.await);
    poll(cx, "the end of the connect", |_| done.is_ready());
    cx.foreground_executor().block_test(done)
}

#[gpui_kit::test]
fn each_hop_is_named_and_asked_for_in_order(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 100, &["bastion", "gw", "db"]);
    let connect = c.connect(2, cx);
    c.wait_for("credential-submit", cx);
    assert!(c.word(2, cx).contains("bastion (1 of 3)"));
    // Nothing is opened to a hop before its turn.
    assert!(c.servers[0].forwards().is_empty());
    c.type_password(cx);
    poll(cx, "the second hop", |cx| {
        c.word(2, cx).contains("gw (2 of 3)")
    });
    c.type_password(cx);
    poll(cx, "the host", |cx| c.word(2, cx).contains("db (3 of 3)"));
    c.type_password(cx);
    assert_eq!(finish(connect, cx).unwrap().host_id, c.hosts[2]);
    for i in 0..3 {
        assert_eq!(c.dot(i, cx), DotStatus::Connected);
        assert_eq!(c.servers[i].passwords(), [SERVER_PASSWORD]);
    }
    assert_eq!(c.servers[2].open_sessions(), 1);
}

#[gpui_kit::test]
fn two_hosts_through_one_closed_jump_host_ask_for_it_once(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 104, &["bastion", "gw", "db"]);
    c.save_password(1, cx);
    c.save_password(2, cx);
    let (first, second) = (c.connect(1, cx), c.connect(2, cx));
    c.type_password(cx);
    finish(first, cx).unwrap();
    finish(second, cx).unwrap();
    assert_eq!(c.servers[0].passwords(), [SERVER_PASSWORD]);
    assert_eq!(c.sessions(), [1, 1, 1]);
}

#[gpui_kit::test]
fn cancelling_closes_the_jump_hosts_it_opened(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 108, &["bastion", "gw", "db"]);
    // During the first prompt.
    let connect = c.connect(2, cx);
    c.wait_for("credential-submit", cx);
    c.cancel(2, cx);
    assert_eq!(finish(connect, cx).unwrap_err().code, "cancelled");
    poll(cx, "no prompt left", |cx| !c.shows("dialog", cx));

    // During the prompt of the second hop, with the first one up.
    c.save_password(0, cx);
    let connect = c.connect(2, cx);
    c.wait_for("credential-submit", cx);
    assert_eq!(c.dot(0, cx), DotStatus::Connected);
    c.cancel(2, cx);
    finish(connect, cx).unwrap_err();
    poll(cx, "no connection left", |_| c.sessions() == [0, 0, 0]);
    poll(cx, "every host idle", |cx| {
        (0..3).all(|i| c.dot(i, cx) == DotStatus::Idle)
    });
}

#[gpui_kit::test]
fn cancelling_keeps_a_jump_host_the_user_opened(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 112, &["bastion", "db"]);
    c.save_password(0, cx);
    let bastion = c.connect(0, cx);
    finish(bastion, cx).unwrap();
    let connect = c.connect(1, cx);
    c.wait_for("credential-submit", cx);
    c.cancel(1, cx);
    finish(connect, cx).unwrap_err();
    stays(cx, "the jump host open", |cx| {
        c.dot(0, cx) == DotStatus::Connected && c.servers[0].open_sessions() == 1
    });
}

#[gpui_kit::test]
fn closing_a_prompt_cancels_the_whole_connect(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 116, &["bastion", "db"]);
    c.save_password(0, cx);
    let connect = c.connect(1, cx);
    c.wait_for("credential-cancel", cx);
    c.click("credential-cancel", cx);
    assert_eq!(finish(connect, cx).unwrap_err().code, "cancelled");
    poll(cx, "no connection left", |_| c.sessions() == [0, 0]);
}

#[gpui_kit::test]
fn refusing_a_host_key_closes_the_jump_hosts_it_opened(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 136, &["bastion", "db"]);
    c.save_password(0, cx);
    c.save_password(1, cx);
    // Unknown, then changed.
    let keys = c._dirs[1].path();
    std::fs::remove_file(keys.join("known_hosts")).unwrap();
    trust_in(keys, &c.servers[0]);
    let connect = c.connect(1, cx);
    c.wait_for("host-key-reject", cx);
    c.click("host-key-reject", cx);
    assert_eq!(finish(connect, cx).unwrap_err().code, "host_key_rejected");
    poll(cx, "no connection left", |_| c.sessions() == [0, 0]);

    trust_in(keys, &c.servers[1]);
    c.servers[1].set_host_key(c.servers[0].key.clone());
    let connect = c.connect(1, cx);
    c.wait_for("host-key-close", cx);
    c.click("host-key-close", cx);
    assert_eq!(finish(connect, cx).unwrap_err().code, "host_key_changed");
    poll(cx, "no connection left", |_| c.sessions() == [0, 0]);
}

#[gpui_kit::test]
fn the_last_of_two_cancelled_connects_closes_their_jump_host(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 140, &["bastion", "db", "web"]);
    cx.read(|cx| {
        let mut web = HostInput {
            name: "web".into(),
            hostname: "127.0.0.1".into(),
            port: c.servers[2].port.to_string(),
            username: "me".into(),
            auth: AuthMethod::Password { password: None },
            jump_host_id: None,
        };
        web.jump_host_id = Some(c.hosts[0].clone());
        cx.backend().store.update_host(&c.hosts[2], &web).unwrap();
    });
    c.save_password(0, cx);
    let first = c.connect(1, cx);
    c.wait_for("credential-submit", cx);
    let second = c.connect(2, cx);
    poll(cx, "the second host tried", |cx| {
        c.word(2, cx).starts_with("Connecting to web")
    });
    c.cancel(1, cx);
    finish(first, cx).unwrap_err();
    stays(cx, "the jump host open", |cx| {
        c.dot(0, cx) == DotStatus::Connected && c.servers[0].open_sessions() == 1
    });
    c.cancel(2, cx);
    finish(second, cx).unwrap_err();
    poll(cx, "no connection left", |_| c.sessions() == [0, 0, 0]);
}

#[gpui_kit::test]
fn a_failure_names_its_hop_and_keeps_the_ones_before(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 120, &["bastion", "db"]);
    let refused = carapace_core::ssh::test_server::prohibited();
    c.servers[0].refuse_forwarding(Some(refused));
    c.save_password(1, cx);
    let connect = c.connect(1, cx);
    c.type_password(cx);
    let err = finish(connect, cx).unwrap_err();
    assert_eq!(err.code, "jump_prohibited");
    let text = crate::i18n::error_text(&err);
    assert!(text.starts_with("Stopped at db (2 of 2): "), "{text}");
    assert_eq!(c.dot(0, cx), DotStatus::Connected);

    // The retry does not ask for the first hop again.
    c.servers[0].refuse_forwarding(None);
    let retry = c.connect(1, cx);
    finish(retry, cx).unwrap();
    assert_eq!(c.servers[0].passwords(), [SERVER_PASSWORD]);
}

#[gpui_kit::test]
fn losing_a_jump_host_is_told_once_and_named(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 124, &["bastion", "gw", "db"]);
    (0..3).for_each(|i| c.save_password(i, cx));
    let connect = c.connect(2, cx);
    finish(connect, cx).unwrap();
    cx.read(|cx| cx.backend().block_on_for_tests(c.servers[0].drop_clients()));
    poll(cx, "every host lost", |cx| {
        (0..3).all(|i| c.dot(i, cx) == DotStatus::Lost)
    });
    for i in [1, 2] {
        let end = cx.read(|cx| super::last_end(&c.hosts[i], None, cx));
        assert_eq!((end.ends, end.jump.as_deref()), (1, Some("bastion")));
    }
    // No window of the app is in front.
    assert!(cx.update(|cx| cx.active_window()).is_none());
    stays(cx, "one notification", |cx| c.notifications(cx) == 1);
    // The whole route opens again.
    let again = c.connect(2, cx);
    finish(again, cx).unwrap();
    assert_eq!(c.dot(0, cx), DotStatus::Connected);
}

#[gpui_kit::test]
fn disconnecting_a_jump_host_in_use_asks_first(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 128, &["bastion", "db"]);
    (0..2).for_each(|i| c.save_password(i, cx));
    let connect = c.connect(1, cx);
    finish(connect, cx).unwrap();
    let ask = |cx: &mut TestAppContext, i: usize| {
        cx.update_window(c.window, |_, w, cx| {
            super::disconnect_notifying(&c.hosts[i], None, w, cx)
        })
        .unwrap();
    };
    ask(cx, 0);
    c.wait_for("jump-disconnect-confirm", cx);
    // Enter is Cancel.
    cx.update_window(c.window, |_, w, cx| {
        assert_eq!(w.find("jump-disconnect-cancel").focused(), Some(true));
        w.press("enter", cx)
    })
    .unwrap();
    poll(cx, "the question closed", |cx| !c.shows("dialog", cx));
    assert_eq!(c.sessions(), [1, 1]);

    ask(cx, 0);
    c.wait_for("jump-disconnect-confirm", cx);
    c.click("jump-disconnect-confirm", cx);
    poll(cx, "both closed", |_| c.sessions() == [0, 0]);
    poll(cx, "both idle", |cx| {
        (0..2).all(|i| c.dot(i, cx) == DotStatus::Idle)
    });

    // Without a host behind it, nothing is asked.
    let connect = c.connect(0, cx);
    finish(connect, cx).unwrap();
    ask(cx, 0);
    poll(cx, "closed at once", |_| c.sessions() == [0, 0]);
    assert!(!c.shows("dialog", cx));
}

#[gpui_kit::test]
fn a_password_never_goes_to_a_host_edited_during_its_prompt(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 144, &["db"]);
    let connect = c.connect(0, cx);
    c.wait_for("credential-submit", cx);
    let edited = HostInput {
        name: "db".into(),
        hostname: "127.0.0.1".into(),
        port: c.servers[0].port.to_string(),
        username: "someone".into(),
        auth: AuthMethod::Password { password: None },
        jump_host_id: None,
    };
    cx.read(|cx| cx.backend().store.update_host(&c.hosts[0], &edited))
        .unwrap();
    c.type_password(cx);
    let err = finish(connect, cx).unwrap_err();
    assert_eq!(err.key, Some("errors.ssh.hostChanged"));
    assert!(c.servers[0].passwords().is_empty());
}

#[gpui_kit::test]
fn a_terminal_tab_shows_a_cancel_as_one_and_keeps_why_it_ended(cx: &mut TestAppContext) {
    let mut c = Chain::new(cx, 148, &["bastion", "db"]);
    let tab = c.terminal(1, cx);
    let start = |cx: &mut TestAppContext| {
        cx.update_window(c.window, |_, w, cx| tab.update(cx, |v, cx| v.start(w, cx)))
            .unwrap()
    };
    let phase = |cx: &mut TestAppContext| tab.read_with(cx, |v, _| v.phase().clone());

    start(cx);
    c.wait_for("credential-submit", cx);
    c.cancel(1, cx);
    c.wait_for("terminal-connect", cx);
    assert_eq!(phase(cx), Phase::Cancelled);

    (0..2).for_each(|i| c.save_password(i, cx));
    let drop_clients = |i: usize, cx: &mut TestAppContext| {
        cx.read(|cx| cx.backend().block_on_for_tests(c.servers[i].drop_clients()));
    };
    let ended_by = |jump: Option<&'static str>| {
        let tab = tab.clone();
        move |cx: &mut TestAppContext| {
            tab.read_with(cx, |v, _| {
                *v.phase() == Phase::Ended(CloseReason::ConnectionLost) && v.lost_jump() == jump
            })
        }
    };
    start(cx);
    poll(cx, "the shell", |cx| matches!(phase(cx), Phase::Open(_)));
    drop_clients(1, cx);
    poll(cx, "the tab ended", ended_by(None));

    // Another screen connects the host again, and that connection ends with its jump host.
    let connect = c.connect(1, cx);
    finish(connect, cx).unwrap();
    drop_clients(0, cx);
    poll(cx, "the later end", |cx| {
        let end = cx.read(|cx| super::last_end(&c.hosts[1], None, cx));
        end.jump.as_deref() == Some("bastion")
    });
    stays(cx, "the reason of the tab", ended_by(None));

    start(cx);
    poll(cx, "the second shell", |cx| {
        matches!(phase(cx), Phase::Open(_))
    });
    drop_clients(0, cx);
    poll(cx, "the tab ended with bastion", ended_by(Some("bastion")));

    // A reconnect has its own Cancel, which brings the reason back.
    std::fs::remove_file(c._dirs[1].path().join("known_hosts")).unwrap();
    start(cx);
    c.wait_for("host-key-reject", cx);
    assert!(c.shows("connect-cancel", cx));
    c.cancel(1, cx);
    poll(cx, "the reason again", ended_by(Some("bastion")));
}

#[gpui_kit::test]
fn a_missing_jump_host_never_connects_directly(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 132, &["bastion", "db"]);
    (0..2).for_each(|i| c.save_password(i, cx));
    cx.read(|cx| cx.backend().store.delete_host(&c.hosts[0]))
        .unwrap();
    let connect = c.connect(1, cx);
    assert_eq!(finish(connect, cx).unwrap_err().code, "jump_missing");
    assert_eq!(c.servers[1].accepted(), 0);
}

/// The tab of a request sent through host `i`.
fn request_through(
    c: &Chain,
    i: usize,
    cx: &mut TestAppContext,
) -> Entity<crate::http::RequestView> {
    let request = cx.read(|cx| {
        let definition = carapace_core::config::model::RequestDefinition {
            url: "http://127.0.0.1:1/".into(),
            via_host_id: Some(c.hosts[i].clone()),
            ..Default::default()
        };
        let store = &cx.backend().store;
        store
            .create_request(None, None, "Get user", Some(&definition))
            .unwrap()
    });
    cx.update_window(c.window, |_, w, cx| {
        cx.new(|cx| crate::http::RequestView::new(request, w, cx))
    })
    .unwrap()
}

fn send(c: &Chain, view: &Entity<crate::http::RequestView>, cx: &mut TestAppContext) {
    cx.update_window(c.window, |_, w, cx| view.update(cx, |v, cx| v.send(w, cx)))
        .unwrap();
}

#[gpui_kit::test]
fn cancelling_a_request_closes_the_prompt_it_waits_for(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 150, &["bastion", "db"]);
    c.save_password(0, cx);
    let view = request_through(&c, 1, cx);
    send(&c, &view, cx);
    c.wait_for("credential-submit", cx);
    view.update(cx, |v, cx| v.cancel(cx));
    poll(cx, "the prompt closed", |cx| {
        !c.shows("credential-submit", cx)
    });
    poll(cx, "no connection left", |_| c.sessions() == [0, 0]);
    view.read_with(cx, |v, _| assert_eq!(v.cancelled_for_tests(), Some(false)));

    // A new send asks again.
    send(&c, &view, cx);
    c.wait_for("credential-submit", cx);
    view.read_with(cx, |v, _| assert!(v.sending()));
}

#[gpui_kit::test]
fn cancelling_a_request_leaves_the_connect_others_wait_for(cx: &mut TestAppContext) {
    let c = Chain::new(cx, 154, &["db"]);
    let view = request_through(&c, 0, cx);
    let connect = c.connect(0, cx);
    c.wait_for("credential-submit", cx);
    send(&c, &view, cx);
    view.update(cx, |v, cx| v.cancel(cx));
    view.read_with(cx, |v, _| assert_eq!(v.cancelled_for_tests(), Some(false)));
    stays(cx, "the prompt", |cx| c.shows("credential-submit", cx));
    c.type_password(cx);
    finish(connect, cx).unwrap();
    view.read_with(cx, |v, _| assert_eq!(v.cancelled_for_tests(), Some(false)));
}
