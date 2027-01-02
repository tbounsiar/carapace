use std::time::Duration;

use carapace_core::key_edit::{GenerateRequest, KeyView};
use carapace_core::keys::KeyType;
use gpui_kit::{TestAppContext, VisualTestContext};

use super::*;
use crate::backend::Backend;

fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
    for _ in 0..1000 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out");
}

#[gpui_kit::test]
fn the_page_lists_keys_and_deletes_their_files(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::for_tests(dir.path().to_path_buf());
    let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
    let generated = backend.spawn(async move {
        key_edit::generate(
            &store,
            &secrets,
            None,
            GenerateRequest {
                name: "Deploy".into(),
                file_name: "deploy".into(),
                dir: None,
                algorithm: KeyType::Ed25519,
                comment: "ci".into(),
                passphrase: None,
                remember_passphrase: false,
            },
        )
        .await
    });
    let key: KeyView = futures::executor::block_on(generated).unwrap().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(backend);
        crate::model::init(cx);
    });
    let (page, cx) = cx.add_window_view(|_, cx| KeysPage::new(cx));
    let keys = page.read_with(cx, |p, _| p.store.clone());
    wait(cx, |cx| keys.read_with(cx, |s, _| s.loaded));
    keys.read_with(cx, |s, _| {
        assert_eq!(s.names(), vec!["Deploy".to_owned()]);
        assert_eq!(type_label(&s.keys[0]), "Ed25519");
    });

    let path = key.key.path.clone();
    cx.update(|_, cx| {
        let b = cx.backend();
        let (store, secrets, id) = (b.store.clone(), b.secrets.clone(), key.key.id.clone());
        call(
            async move { key_edit::delete(&store, &secrets, &id, true) },
            |result, _| result.unwrap(),
            cx,
        );
    });
    wait(cx, |cx| keys.read_with(cx, |s, _| s.keys.is_empty()));
    assert!(!std::path::Path::new(&path).exists());
}

/// QA: a key already in the keys folder was not shown, the row menu was not reachable from the
/// keyboard, and the Status column was empty.
#[gpui_kit::test]
fn found_keys_usage_and_the_row_menu_from_the_keyboard(cx: &mut TestAppContext) {
    use carapace_core::config::HostInput;
    use carapace_core::config::model::AuthMethod;
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt as _;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::for_tests(dir.path().to_path_buf());
    let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
    let request = |name: &str, file: &str| GenerateRequest {
        name: name.into(),
        file_name: file.into(),
        dir: None,
        algorithm: KeyType::Ed25519,
        comment: "ci".into(),
        passphrase: None,
        remember_passphrase: false,
    };
    let (deploy, shop) = (request("Deploy", "deploy"), request("Shop", "shop-deploy"));
    let generated = backend.spawn(async move {
        let key = key_edit::generate(&store, &secrets, None, deploy).await?;
        // Unlisted without its files: what a key copied into the folder by hand looks like.
        let shop = key_edit::generate(&store, &secrets, None, shop).await?;
        key_edit::delete(&store, &secrets, &shop.key.id, false)?;
        Ok::<_, carapace_core::error::CommandError>(key)
    });
    let key: KeyView = futures::executor::block_on(generated).unwrap().unwrap();
    backend
        .store
        .create_host(
            None,
            None,
            &HostInput {
                name: "web".into(),
                hostname: "example.com".into(),
                port: "22".into(),
                username: "deploy".into(),
                auth: AuthMethod::Key {
                    key_path: key.key.path.clone(),
                    passphrase: None,
                },
                jump_host_id: None,
            },
        )
        .unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        cx.set_global(backend);
        crate::model::init(cx);
    });
    let page = std::rc::Rc::new(std::cell::RefCell::new(None));
    let handle = cx.add_window({
        let page = page.clone();
        move |window, cx| {
            let view = cx.new(KeysPage::new);
            *page.borrow_mut() = Some(view.clone());
            Root::new(view, window, cx)
        }
    });
    let page = page.borrow().clone().unwrap();
    let keys = cx.read(|cx| page.read(cx).store.clone());
    for _ in 0..1000 {
        cx.run_until_parked();
        if cx.read(|cx| keys.read(cx).loaded) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.read(|cx| {
        let s = keys.read(cx);
        assert_eq!(s.keys[0].used_by, 1);
        assert_eq!(s.found.len(), 1);
        assert!(s.found[0].path.ends_with("shop-deploy"));
        assert!(s.found[0].in_keys_dir);
    });

    let menu = format!("key-menu-{}", key.key.id);
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let button = window.find(menu.clone());
        assert_eq!(button.label(), Some("Actions for Deploy"));
        assert_eq!(button.expanded(), Some(false));
        assert_eq!(
            window.find("found-key-import-0").label(),
            Some("Import shop-deploy")
        );
        let mut reached = false;
        for _ in 0..10 {
            window.press("tab", cx);
            if window.find(menu.clone()).focused() == Some(true) {
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab never reached the row menu");
        window.press("enter", cx);
        window.render_frame(cx);
        assert_eq!(window.find(menu.clone()).expanded(), Some(true));
        window.press("down", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find(menu.clone()).expanded(), Some(false));
    })
    .unwrap();
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(copied.as_deref(), Some(key.key.public_key.as_str()));
}

#[gpui_kit::test]
fn a_load_error_shows_even_with_found_keys(cx: &mut TestAppContext) {
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt as _;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::for_tests(dir.path().to_path_buf());
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        cx.set_global(backend);
        crate::model::init(cx);
    });
    let page = std::rc::Rc::new(std::cell::RefCell::new(None));
    let handle = cx.add_window({
        let page = page.clone();
        move |window, cx| {
            let view = cx.new(KeysPage::new);
            *page.borrow_mut() = Some(view.clone());
            Root::new(view, window, cx)
        }
    });
    let page = page.borrow().clone().unwrap();
    let keys = cx.read(|cx| page.read(cx).store.clone());
    for _ in 0..1000 {
        cx.run_until_parked();
        if cx.read(|cx| keys.read(cx).loaded) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.update(|cx| {
        keys.update(cx, |s, cx| {
            s.found = vec![key_edit::FoundKey {
                path: "/home/me/.carapace/keys/old".into(),
                algorithm: carapace_core::config::model::KeyAlgorithm::Ed25519,
                bits: None,
                fingerprint: "SHA256:x".into(),
                comment: String::new(),
                encrypted: false,
                in_keys_dir: true,
                used_by: 0,
            }];
            s.error = Some(CommandError::new("io", "the keys could not be read"));
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("keys-retry").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn enter_on_the_files_of_a_key_to_delete_changes_only_the_choice(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    use crate::ui::dialog_buttons::testing::*;

    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::for_tests(dir.path().to_path_buf());
    let (store, secrets) = (backend.store.clone(), backend.secrets.clone());
    let generated = backend.spawn(async move {
        let request = GenerateRequest {
            name: "Deploy".into(),
            file_name: "deploy".into(),
            dir: None,
            algorithm: KeyType::Ed25519,
            comment: String::new(),
            passphrase: None,
            remember_passphrase: false,
        };
        key_edit::generate(&store, &secrets, None, request).await
    });
    let key: KeyView = futures::executor::block_on(generated).unwrap().unwrap();
    let window = window(cx);
    let store = backend.store.clone();
    cx.update(|cx| {
        cx.set_global(backend);
        crate::model::init(cx);
    });
    act(window, cx, |w, cx| delete(&key, w, cx));
    assert!(focused("cancel", window, cx));
    tab_to("key-delete-files", window, cx);
    for checked in [false, true] {
        act(window, cx, |w, cx| w.press("enter", cx));
        act(window, cx, |w, _| {
            assert_eq!(w.find("key-delete-files").checked(), Some(checked));
        });
    }
    assert!(is_open(window, cx));
    assert_eq!(store.snapshot().unwrap().keys.len(), 1);
}
