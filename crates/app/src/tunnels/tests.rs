use std::time::Duration;

use carapace_core::config::model::AuthMethod;
use carapace_core::config::{Host, HostInput, TunnelInput};
use carapace_core::tunnel::{Ended, Fault, State, Status};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, SharedString, TestAppContext, VisualTestContext};

use super::form::TunnelForm;
use super::state::{FieldErrors, Pending, Row, activity, check, route};
use crate::backend::Backend;
use crate::model::AppModel;

fn status(state: State) -> Status {
    Status {
        connection_id: "h1".into(),
        host_id: "h1".into(),
        tunnel_id: "t1".into(),
        local_port: 5432,
        target: "db:5432".into(),
        state,
        open: 2,
        bytes_in: 2048,
        bytes_out: 10,
        fault: None,
    }
}

#[test]
fn a_row_shows_the_most_recent_thing_that_happened() {
    assert_eq!(Row::of(None, None), Row::Stopped);
    let listening = status(State::Listening);
    assert!(Row::of(Some(&listening), None).running());
    // A start under way wins over an old status; a listening tunnel over an old failure.
    assert_eq!(
        Row::of(Some(&listening), Some(&Pending::Starting)),
        Row::Starting
    );
    let failed = Pending::Failed("port in use".into());
    assert!(Row::of(Some(&listening), Some(&failed)).running());
    assert_eq!(
        Row::of(None, Some(&failed)),
        Row::Failed("port in use".into())
    );
    let closed = status(State::Ended(Ended::ConnectionClosed));
    assert_eq!(Row::of(Some(&closed), None), Row::Closed);
    let refused = status(State::Ended(Ended::Refused));
    assert!(Row::of(Some(&refused), None).failed());
}

#[test]
fn rows_say_why_in_words() {
    let mut listening = status(State::Listening);
    let row = Row::of(Some(&listening), None);
    assert_eq!(row.word(), "Listening");
    let (line, warning) = row.line("db-1").unwrap();
    assert_eq!(line, activity(2, 2048, 10));
    assert!(!warning);
    listening.fault = Some(Fault::Unreachable);
    let (line, warning) = Row::of(Some(&listening), None).line("db-1").unwrap();
    assert_eq!(
        line,
        "Last connection failed: db-1 could not reach db:5432."
    );
    assert!(warning);
    let refused = Row::of(Some(&status(State::Ended(Ended::Refused))), None);
    assert_eq!(refused.word(), "Failed");
    assert_eq!(
        refused.line("db-1").unwrap().0,
        "db-1 does not allow port forwarding."
    );
    let closed = Row::of(Some(&status(State::Ended(Ended::ConnectionClosed))), None);
    assert_eq!(closed.word(), "Stopped");
    assert_eq!(
        closed.line("db-1").unwrap().0,
        "Stopped when the connection closed."
    );
    assert_eq!(Row::Stopped.line("db-1"), None);
    assert_eq!(route(5432, "${db}", "5432"), "127.0.0.1:5432 → ${db}:5432");
}

#[test]
fn the_form_checks_ports() {
    assert_eq!(check("5432", "5432", &[], "db-1"), FieldErrors::default());
    assert_eq!(
        check("8080", "${port}", &[3000], "db-1"),
        FieldErrors::default()
    );
    let e = check("0", "x", &[], "db-1");
    assert_eq!(
        e.local_port.as_deref(),
        Some("Enter a port from 1 to 65535.")
    );
    assert_eq!(
        e.remote_port.as_deref(),
        Some("Enter a port number or a variable such as ${db_port}.")
    );
    let e = check("3000", "80", &[3000], "db-1");
    assert_eq!(
        e.local_port.as_deref(),
        Some("Another tunnel of db-1 uses port 3000.")
    );
    assert!(check("70000", "80", &[], "db-1").local_port.is_some());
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

fn host(cx: &mut VisualTestContext, id: &str) -> Host {
    cx.read(|cx| AppModel::global(cx).read(cx).host(id).cloned().unwrap())
}

struct Fixture {
    _dir: tempfile::TempDir,
    host_id: String,
    form: Entity<TunnelForm>,
}

/// A host "db-1" with one tunnel "Postgres" on 5432, and the model loaded.
fn base(cx: &mut TestAppContext) -> (tempfile::TempDir, String) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let (backend, _memory) = Backend::for_tests(dir.path().to_path_buf());
    let saved = backend
        .store
        .create_host(
            None,
            None,
            &HostInput {
                name: "db-1".into(),
                hostname: "db.example".into(),
                port: "22".into(),
                username: "admin".into(),
                auth: AuthMethod::Agent,
                jump_host_id: None,
            },
        )
        .unwrap();
    backend
        .store
        .set_tunnels(
            &saved.id,
            &[TunnelInput {
                id: None,
                label: Some("Postgres".into()),
                local_port: 5432,
                remote_host: "localhost".into(),
                remote_port: "5432".into(),
                start_at_connect: false,
            }],
        )
        .unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(backend);
        crate::model::init(cx);
        super::init_for_tests(cx);
    });
    for _ in 0..500 {
        cx.run_until_parked();
        if cx.read(|cx| AppModel::global(cx).read(cx).config.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    (dir, saved.id)
}

fn setup(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    let (dir, host_id) = base(cx);
    let (form, visual) = cx.add_window_view({
        let host_id = host_id.clone();
        move |window, cx| TunnelForm::for_tests(host_id, window, cx)
    });
    (
        Fixture {
            _dir: dir,
            host_id,
            form,
        },
        visual,
    )
}

#[gpui_kit::test]
fn the_form_adds_a_tunnel_on_a_free_port_only(cx: &mut TestAppContext) {
    let (f, cx) = setup(cx);
    cx.update(|window, cx| {
        f.form.update(cx, |form, cx| {
            form.local_port
                .update(cx, |i, cx| i.set_value("5432", window, cx));
            form.remote_port
                .update(cx, |i, cx| i.set_value("${grafana_port}", window, cx));
            form.label
                .update(cx, |i, cx| i.set_value("Grafana", window, cx));
            form.at_connect = true;
        })
    });
    cx.read(|cx| {
        let errors = f.form.read(cx).errors_for_tests(cx);
        assert_eq!(
            errors.local_port.as_deref(),
            Some("Another tunnel of db-1 uses port 5432.")
        );
        assert!(f.form.read(cx).input(cx).is_none());
    });
    cx.update(|window, cx| {
        f.form.update(cx, |form, cx| {
            form.local_port
                .update(cx, |i, cx| i.set_value("3000", window, cx));
            form.save_for_tests(window, cx);
        })
    });
    let id = f.host_id.clone();
    wait(cx, |cx| host(cx, &id).tunnels.len() == 2);
    let saved = host(cx, &f.host_id).tunnels;
    assert_eq!(saved[0].label.as_deref(), Some("Postgres"));
    assert_eq!(saved[1].label.as_deref(), Some("Grafana"));
    assert_eq!(saved[1].local_port, 3000);
    assert_eq!(saved[1].remote_host, "localhost");
    assert_eq!(saved[1].remote_port, "${grafana_port}");
    assert!(saved[1].start_at_connect);
}

#[gpui_kit::test]
fn at_connect_and_delete_rewrite_the_saved_list(cx: &mut TestAppContext) {
    let (f, cx) = setup(cx);
    let tunnel = host(cx, &f.host_id).tunnels[0].id.clone();
    let (h, t) = (f.host_id.clone(), tunnel.clone());
    cx.update(|_, cx| super::set_at_connect(h, t, true, cx));
    let id = f.host_id.clone();
    wait(cx, |cx| host(cx, &id).tunnels[0].start_at_connect);
    let (h, t) = (f.host_id.clone(), tunnel.clone());
    cx.update(|_, cx| super::remove(h, t, cx));
    wait(cx, |cx| host(cx, &id).tunnels.is_empty());
}

#[gpui_kit::test]
fn a_tunnel_does_not_start_without_its_connection(cx: &mut TestAppContext) {
    let (f, cx) = setup(cx);
    let tunnel = host(cx, &f.host_id).tunnels[0].id.clone();
    let run = cx.update(|_, cx| super::run_start(f.host_id.clone(), None, tunnel, None, cx));
    let task = cx.spawn(async move |_| run.await);
    wait(cx, |_| true);
    let result = cx.foreground_executor().block_test(task);
    assert_eq!(result.unwrap_err().code, "not_connected");
    let none = cx.update(|_, cx| super::card_details(&f.host_id, cx));
    assert_eq!(none, None);
}

#[gpui_kit::test]
fn the_tab_renders_its_rows_and_its_empty_state(cx: &mut TestAppContext) {
    let (_dir, host_id) = base(cx);
    let handle = cx.add_window(|window, cx| {
        let tab = super::tab::tab_entity(host_id.clone(), cx);
        gpui_kit::base::Root::new(tab, window, cx)
    });
    cx.run_until_parked();
    let tunnel = cx.read(|cx| {
        AppModel::global(cx)
            .read(cx)
            .host(&host_id)
            .unwrap()
            .tunnels[0]
            .id
            .clone()
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.find("tunnels-add");
        window.find(SharedString::from(format!("tunnel-row-{tunnel}")));
        window.find(SharedString::from(format!("tunnel-toggle-{tunnel}")));
        window.find(SharedString::from(format!("tunnel-at-connect-{tunnel}")));
        window.find(SharedString::from(format!("tunnel-menu-{tunnel}")));
        assert!(window.try_find("tunnels-empty").is_none());
    })
    .unwrap();
    cx.update(|cx| super::remove(host_id.clone(), tunnel, cx));
    for _ in 0..500 {
        cx.run_until_parked();
        if cx.read(|cx| {
            AppModel::global(cx)
                .read(cx)
                .host(&host_id)
                .unwrap()
                .tunnels
                .is_empty()
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.find("tunnels-empty");
        assert!(window.try_find("tunnels-add").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn two_quick_toggles_both_land(cx: &mut TestAppContext) {
    let (f, cx) = setup(cx);
    let id = f.host_id.clone();
    cx.update(|_, cx| {
        super::edit(
            id.clone(),
            |list| {
                let mut second = list[0].clone();
                second.id = None;
                second.local_port = 6543;
                list.push(second);
                Ok(())
            },
            |r, _| r.unwrap(),
            cx,
        )
    });
    wait(cx, |cx| host(cx, &id).tunnels.len() == 2);
    let ids: Vec<String> = host(cx, &id).tunnels.iter().map(|t| t.id.clone()).collect();
    cx.update(|_, cx| {
        super::set_at_connect(id.clone(), ids[0].clone(), true, cx);
        super::set_at_connect(id.clone(), ids[1].clone(), true, cx);
    });
    wait(cx, |cx| {
        host(cx, &id).tunnels.iter().all(|t| t.start_at_connect)
    });
}

#[gpui_kit::test]
fn a_finished_start_at_connect_batch_lets_go_of_its_task(cx: &mut TestAppContext) {
    let (_dir, host_id) = base(cx);
    let running = cx.read(|cx| super::Running::global(cx).unwrap());
    let tunnel = cx.read(|cx| {
        AppModel::global(cx)
            .read(cx)
            .host(&host_id)
            .unwrap()
            .tunnels[0]
            .id
            .clone()
    });
    cx.update(|cx| super::set_at_connect(host_id.clone(), tunnel.clone(), true, cx));
    for _ in 0..500 {
        cx.run_until_parked();
        if cx.read(|cx| {
            AppModel::global(cx)
                .read(cx)
                .host(&host_id)
                .unwrap()
                .tunnels[0]
                .start_at_connect
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let info = carapace_core::ssh::ConnectionInfo {
        connection_id: host_id.clone(),
        host_id: host_id.clone(),
        environment_id: None,
        state: carapace_core::ssh::ConnectState::Connected,
    };
    cx.update(|cx| super::start_at_connect(&info, std::time::Instant::now(), cx));
    assert_eq!(cx.read(|cx| running.read(cx).start_flows_for_tests()), 1);
    // Nothing is connected, so the start fails and the batch ends.
    for _ in 0..500 {
        cx.run_until_parked();
        if cx.read(|cx| running.read(cx).start_flows_for_tests()) == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.read(|cx| {
        let r = running.read(cx);
        assert_eq!(r.start_flows_for_tests(), 0);
        assert!(r.row(&host_id, &tunnel).failed());
    });
}

#[test]
fn a_start_flow_replaced_by_a_newer_one_is_not_dropped_by_the_old_one() {
    let mut r = super::Running::empty();
    let key = ("c".to_owned(), "t".to_owned());
    let old = r.next_task();
    let new = r.next_task();
    r.starts
        .insert(key.clone(), (new, gpui_kit::Task::ready(())));
    r.finished(&key, old);
    assert!(r.starts.contains_key(&key));
    r.finished(&key, new);
    assert!(r.starts.is_empty());
}

#[test]
fn a_row_stopped_while_the_connect_ran_is_not_started_at_connect() {
    let began = std::time::Instant::now();
    assert!(!super::stopped_during(None, began));
    let before = began - std::time::Duration::from_secs(1);
    assert!(!super::stopped_during(Some(&before), began));
    let after = began + std::time::Duration::from_millis(1);
    assert!(super::stopped_during(Some(&after), began));
}
