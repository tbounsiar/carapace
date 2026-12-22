use std::fs;
use std::path::Path;

use gpui_kit::base::Root;
use gpui_kit::{TestAppContext, VisualTestContext};

use super::*;

fn tree(root: &Path) {
    fs::create_dir(root.join("b_dir")).unwrap();
    fs::write(root.join("b_dir").join("inner.txt"), b"x").unwrap();
    for name in ["a.txt", "c10.txt", "c2.txt", ".hidden"] {
        fs::write(root.join(name), b"data").unwrap();
    }
}

fn names(pane: &FilePane) -> Vec<String> {
    pane.rows().iter().map(|e| e.name.clone()).collect()
}

fn selected(pane: &FilePane) -> Vec<String> {
    let mut names: Vec<String> = pane
        .rows()
        .iter()
        .filter(|e| pane.selection().has(&e.path))
        .map(|e| e.name.clone())
        .collect();
    names.sort();
    names
}

fn open_pane<'a>(
    root: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<FilePane>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        init(cx);
    });
    let start = root.to_str().unwrap().to_owned();
    let (pane, visual) =
        cx.add_window_view(|_, cx| FilePane::new(Source::Local, "Local".into(), Some(start), cx));
    visual.run_until_parked();
    visual.update(|window, cx| pane.read(cx).focus_handle(cx).focus(window, cx));
    (pane, visual)
}

#[gpui_kit::test]
fn lists_sorted_without_hidden_entries(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let (pane, visual) = open_pane(dir.path(), cx);
    visual.read(|cx| {
        let pane = pane.read(cx);
        assert!(pane.error().is_none(), "{:?}", pane.error());
        assert!(!pane.is_loading());
        assert_eq!(names(pane), ["b_dir", "a.txt", "c2.txt", "c10.txt"]);
    });
    pane.update(visual, |p, cx| p.toggle_hidden(cx));
    visual.read(|cx| assert_eq!(names(pane.read(cx))[1], ".hidden"));
    pane.update(visual, |p, cx| p.sort_by(SortKey::Name, cx));
    visual.read(|cx| {
        assert_eq!(
            names(pane.read(cx)),
            ["b_dir", "c10.txt", "c2.txt", "a.txt", ".hidden"]
        )
    });
}

#[gpui_kit::test]
fn keyboard_moves_extends_and_selects_all(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let (pane, visual) = open_pane(dir.path(), cx);
    visual.simulate_keystrokes("down down");
    visual.read(|cx| assert_eq!(selected(pane.read(cx)), ["a.txt"]));
    visual.simulate_keystrokes("shift-down");
    visual.read(|cx| assert_eq!(selected(pane.read(cx)), ["a.txt", "c2.txt"]));
    visual.simulate_keystrokes("end");
    visual.read(|cx| assert_eq!(selected(pane.read(cx)), ["c10.txt"]));
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    visual.read(|cx| assert_eq!(selected(pane.read(cx)).len(), 4));
}

#[gpui_kit::test]
fn enter_opens_a_directory_and_backspace_returns(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let (pane, visual) = open_pane(dir.path(), cx);
    visual.simulate_keystrokes("home enter");
    visual.run_until_parked();
    visual.read(|cx| {
        let pane = pane.read(cx);
        assert_eq!(names(pane), ["inner.txt"]);
        assert!(pane.path().unwrap().ends_with("b_dir"));
    });
    visual.simulate_keystrokes("backspace");
    visual.run_until_parked();
    visual.read(|cx| {
        let pane = pane.read(cx);
        assert_eq!(names(pane).len(), 4);
        assert_eq!(selected(pane), ["b_dir"]);
    });
}

#[gpui_kit::test]
fn an_unlistable_start_falls_back_to_home(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let (pane, visual) = open_pane(&missing, cx);
    visual.read(|cx| {
        let pane = pane.read(cx);
        assert!(pane.path().is_some());
        assert_ne!(pane.path(), missing.to_str());
        assert!(pane.notice().is_some(), "the pane says why it shows home");
    });
    let home = visual.read(|cx| pane.read(cx).path().unwrap().to_owned());
    pane.update(visual, |p, cx| p.navigate(home, cx));
    visual.run_until_parked();
    visual.read(|cx| assert!(pane.read(cx).notice().is_none()));
}

#[gpui_kit::test]
fn a_failed_navigation_replaces_the_start_notice(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let (pane, visual) = open_pane(&missing, cx);
    visual.read(|cx| assert!(pane.read(cx).notice().is_some()));
    let gone = missing.to_str().unwrap().to_owned();
    pane.update(visual, |p, cx| p.navigate(gone, cx));
    visual.run_until_parked();
    visual.read(|cx| {
        let pane = pane.read(cx);
        assert!(pane.error().is_some());
        assert!(pane.notice().is_none(), "the old notice is not kept");
    });
}

#[gpui_kit::test]
fn a_listable_start_has_no_notice(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let (pane, visual) = open_pane(dir.path(), cx);
    visual.read(|cx| assert!(pane.read(cx).notice().is_none()));
}

#[gpui_kit::test]
fn delete_while_deleting_says_to_wait(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let (pane, visual) = open_rooted_pane(dir.path(), cx);
    visual.simulate_keystrokes("down down");
    pane.update(visual, |p, cx| {
        p.busy = true;
        cx.notify();
    });
    visual.simulate_keystrokes("delete");
    assert!(
        !dialog_open(visual),
        "no second confirmation while deleting"
    );
    let notes = visual.update(|window, cx| window.notifications(cx).len());
    assert_eq!(notes, 1);
    pane.update(visual, |p, cx| {
        p.busy = false;
        cx.notify();
    });
    visual.simulate_keystrokes("delete");
    assert!(dialog_open(visual));
    visual.read(|cx| assert!(!pane.read(cx).is_busy()));
}

#[gpui_kit::test]
fn drops_from_the_other_side_become_transfers(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let (pane, visual) = open_pane(dir.path(), cx);
    let received = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = received.clone();
    visual.update(|_, cx| {
        cx.subscribe(&pane, move |_, event: &PaneEvent, _| {
            if let PaneEvent::Receive(t) = event {
                sink.borrow_mut().push(t.clone());
            }
        })
        .detach()
    });
    let here = visual.read(|cx| pane.read(cx).path().unwrap().to_owned());
    pane.update(visual, |p, cx| {
        let remote = DraggedFiles {
            side: Side::Remote,
            paths: vec!["/srv/a".into()],
        };
        p.receive(&remote, here.clone(), cx);
        let local = DraggedFiles {
            side: Side::Local,
            paths: vec!["C:\\x".into()],
        };
        p.receive(&local, here.clone(), cx);
    });
    assert_eq!(
        *received.borrow(),
        [PaneTransfer {
            sources: vec!["/srv/a".into()],
            target_dir: here,
        }]
    );
}

const SELECT_ALL: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-a"
};

/// A pane under a Kit root, so it can open dialogs.
fn open_rooted_pane<'a>(
    root: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<FilePane>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        init(cx);
    });
    let start = root.to_str().unwrap().to_owned();
    let mut pane = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| FilePane::new(Source::Local, "Local".into(), Some(start), cx));
        pane = Some(view.clone());
        Root::new(view, window, cx)
    });
    let pane = pane.unwrap();
    visual.run_until_parked();
    visual.update(|window, cx| pane.read(cx).focus_handle(cx).focus(window, cx));
    (pane, visual)
}

fn dialog_open(visual: &mut VisualTestContext) -> bool {
    visual.update(|window, cx| window.has_active_dialog(cx))
}

#[gpui_kit::test]
fn enter_on_a_taken_name_keeps_the_rename_dialog_open(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("f1.log"), b"1").unwrap();
    fs::write(dir.path().join("f2.log"), b"2").unwrap();
    let (pane, visual) = open_rooted_pane(dir.path(), cx);
    visual.simulate_keystrokes("down");
    visual.read(|cx| assert_eq!(selected(pane.read(cx)), ["f1.log"]));
    visual.simulate_keystrokes("f2");
    assert!(dialog_open(visual));
    visual.simulate_keystrokes(SELECT_ALL);
    visual.simulate_input("f2.log");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(dialog_open(visual), "the dialog waits for the result");
    assert_eq!(fs::read(dir.path().join("f1.log")).unwrap(), b"1");
    assert_eq!(fs::read(dir.path().join("f2.log")).unwrap(), b"2");

    visual.simulate_keystrokes(SELECT_ALL);
    visual.simulate_input("f3.log");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(!dialog_open(visual), "a free name closes the dialog");
    assert!(dir.path().join("f3.log").exists());
    visual.read(|cx| assert_eq!(selected(pane.read(cx)), ["f3.log"]));
}

#[gpui_kit::test]
fn enter_on_a_taken_name_keeps_the_new_folder_dialog_open(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("logs")).unwrap();
    let (pane, visual) = open_rooted_pane(dir.path(), cx);
    visual.update(|window, cx| pane.update(cx, |p, cx| p.new_folder(window, cx)));
    visual.run_until_parked();
    assert!(dialog_open(visual));
    visual.simulate_input("logs");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(dialog_open(visual), "the dialog waits for the result");
    visual.simulate_keystrokes(SELECT_ALL);
    visual.simulate_input("logs2");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(!dialog_open(visual));
    assert!(dir.path().join("logs2").is_dir());
}
