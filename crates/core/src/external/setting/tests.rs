use super::*;
use crate::config::Host;
use crate::config::model::{AuthMethod, Collection};
use crate::external::{Choice, EditError, EditEvent};

#[test]
fn edit_errors_map_to_stable_codes_without_local_paths() {
    let cases = [
        (EditError::TooLarge { name: "a".into() }, "too_large"),
        (
            EditError::LargeFile {
                name: "a".into(),
                size: 30,
            },
            "large_file",
        ),
        (
            EditError::Sensitive {
                name: ".env".into(),
            },
            "sensitive",
        ),
        (
            EditError::BlockedType {
                name: "a.exe".into(),
                ext: "exe".into(),
            },
            "blocked_type",
        ),
        (
            EditError::AppNotFound {
                app: "code.exe".into(),
            },
            "app_not_found",
        ),
        (EditError::AppFailed, "app_failed"),
        (
            EditError::AppNotEditor {
                app: "pwsh.exe".into(),
            },
            "app_not_editor",
        ),
        (EditError::HostChanged("/a".into()), "host_changed"),
        (EditError::HostGone("/a".into()), "not_found"),
        (EditError::NoConflict("/a".into()), "invalid_input"),
        (EditError::NotRegular("/d".into()), "not_regular_file"),
        (EditError::NotUploaded("/a".into()), "not_uploaded"),
        (EditError::UnknownId, "not_found"),
        (EditError::Local, "io"),
        (EditError::Fs(FsError::NotConnected), "not_connected"),
        (EditError::Fs(FsError::Changed("/a".into())), "conflict"),
        (
            EditError::Fs(FsError::PermissionDenied("/a".into())),
            "permission_denied",
        ),
    ];
    for (err, code) in cases {
        let e = CommandError::from(err);
        assert_eq!(e.code, code);
        assert!(
            !e.message.contains(":\\") && !e.message.contains("/edit/"),
            "{}",
            e.message
        );
    }
}

use crate::files::FsError;

#[test]
fn the_opener_follows_the_setting() {
    assert_eq!(opener_of(None), Opener::System);
    let custom = |app: Option<&str>| ExternalEditor {
        mode: EditorMode::Custom,
        app_path: app.map(Into::into),
        notice_seen: false,
    };
    assert_eq!(opener_of(Some(&custom(None))), Opener::System);
    assert_eq!(
        opener_of(Some(&custom(Some("/usr/bin/vi")))),
        Opener::App("/usr/bin/vi".into())
    );
    let mut system = custom(Some("/usr/bin/vi"));
    system.mode = EditorMode::System;
    assert_eq!(opener_of(Some(&system)), Opener::System);
}

#[test]
fn the_app_path_is_a_plain_local_program() {
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("editor.exe");
    std::fs::write(&app, b"").unwrap();
    let ok = app.to_string_lossy().into_owned();
    assert_eq!(check_app_path(&format!(" {ok} ")).unwrap(), ok);
    let control = format!("{ok}\nx");
    for bad in ["", "relative.exe", "${EDITOR}", &control, "~/bin/vi"] {
        assert_eq!(
            check_app_path(bad).unwrap_err().code,
            "invalid_input",
            "{bad}"
        );
    }
    let shell = dir.path().join("powershell.exe");
    std::fs::write(&shell, b"").unwrap();
    assert_eq!(
        check_app_path(&shell.to_string_lossy()).unwrap_err().code,
        "app_not_editor"
    );
    let missing = dir.path().join("gone.exe");
    assert_eq!(
        check_app_path(&missing.to_string_lossy()).unwrap_err().code,
        "app_not_found"
    );
    assert_eq!(
        check_app_path(&dir.path().to_string_lossy())
            .unwrap_err()
            .code,
        "app_not_found"
    );
    #[cfg(windows)]
    assert_eq!(
        check_app_path(r"\\host\share\e.exe").unwrap_err().code,
        "invalid_input"
    );
}

#[test]
fn the_setting_is_saved_in_the_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_owned());
    assert_eq!(
        store.external_editor().unwrap().unwrap_or_default(),
        ExternalEditor::default()
    );
    let saved = set_editor(&store, EditorMode::Custom, None, true).unwrap();
    assert_eq!(store.external_editor().unwrap(), Some(saved));
    let text = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
    let raw: toml::Table = text.parse().unwrap();
    assert_eq!(
        raw["external_editor"],
        toml::Value::Table(
            r#"mode = "custom"
notice_seen = true"#
                .parse()
                .unwrap()
        )
    );
    let err = set_editor(&store, EditorMode::Custom, Some("nope".into()), true).unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert_eq!(
        store.external_editor().unwrap().unwrap().mode,
        EditorMode::Custom
    );
    assert!(!dir.path().join("data.json").exists());
}

#[test]
fn a_malformed_setting_reads_as_the_default() {
    let read = |text: &str| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.toml"), text).unwrap();
        ConfigStore::new(dir.path().to_owned())
            .external_editor()
            .unwrap()
    };
    assert_eq!(
        read(
            "[external_editor]
mode = \"shell\""
        ),
        None
    );
    assert_eq!(read("external_editor = \"custom\""), None);
    assert_eq!(
        read(
            "[external_editor]
mode = \"custom\"
app_path = 7"
        ),
        None
    );
    let e = read(
        "[external_editor]
mode = \"custom\"
app_path = \"/x\"",
    )
    .unwrap();
    assert!(!e.notice_seen);
    assert_eq!(e.app_path.as_deref(), Some("/x"));
}

#[test]
fn a_legacy_setting_is_moved_to_the_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"version":3,"externalEditor":{"mode":"custom","appPath":"/usr/bin/vi","noticeSeen":true}}"#,
    )
    .unwrap();
    let store = ConfigStore::new(dir.path().to_owned());
    assert_eq!(
        store.external_editor().unwrap(),
        Some(ExternalEditor {
            mode: EditorMode::Custom,
            app_path: Some("/usr/bin/vi".into()),
            notice_seen: true,
        })
    );
    assert!(dir.path().join("data.json").exists());
    assert!(!dir.path().join("config.json").exists());
}

fn host(id: &str, project: Option<&str>, parent: Option<&str>) -> Node {
    Node::Host(Host {
        id: id.into(),
        name: id.into(),
        project_id: project.map(Into::into),
        parent_id: parent.map(Into::into),
        hostname: "h".into(),
        port: "22".into(),
        username: "u".into(),
        auth: AuthMethod::Agent,
        jump_host_id: None,
        tunnels: Vec::new(),
    })
}

fn collection(id: &str, project: Option<&str>, parent: Option<&str>) -> Node {
    Node::Collection(Collection {
        id: id.into(),
        name: id.into(),
        project_id: project.map(Into::into),
        parent_id: parent.map(Into::into),
    })
}

#[test]
fn delete_targets_list_the_hosts_they_remove() {
    let cfg = ConfigFile {
        nodes: vec![
            collection("c1", None, None),
            collection("c2", None, Some("c1")),
            host("h1", None, Some("c2")),
            host("h2", None, None),
            host("p1", Some("p"), None),
            collection("pc", Some("p"), None),
            host("p2", Some("p"), Some("pc")),
        ],
        ..ConfigFile::default()
    };
    let of = |json: &str| {
        let mut ids = hosts_of(&cfg, &serde_json::from_str(json).unwrap());
        ids.sort();
        ids
    };
    assert_eq!(of(r#"{"kind":"host","id":"h2"}"#), ["h2"]);
    assert_eq!(of(r#"{"kind":"collection","id":"c1"}"#), ["h1"]);
    assert_eq!(of(r#"{"kind":"project","id":"p"}"#), ["p1", "p2"]);
    assert!(of(r#"{"kind":"collection","id":"zz"}"#).is_empty());
    assert!(serde_json::from_str::<DeleteTarget>(r#"{"kind":"key","id":"k"}"#).is_err());
}

#[test]
fn affected_files_by_environment_are_those_opened_under_it() {
    const HOST: &str = "6a1f0c2e-5b3d-4e8f-9a7c-1d2e3f4a5b6c";
    const OTHER: &str = "7b2a1d3f-6c4e-4f9a-8b8d-2e3f4a5b6c7d";
    const ENV: &str = "0b9e8d7c-6a5f-4e3d-8c2b-1a0f9e8d7c6b";
    const PROD: &str = "1c0f9e8d-7b6a-4f5e-9d3c-2b1a0f9e8d7c";
    let home = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(home.path().join("home"));
    let edits = ExternalEdits::with_recovered(
        home.path(),
        &[
            (HOST, Some(ENV)),
            (HOST, None),
            (HOST, Some(PROD)),
            (OTHER, Some(ENV)),
        ],
    );
    let of = |json: &str| -> Vec<(String, Option<String>)> {
        let target: DeleteTarget = serde_json::from_str(json).unwrap();
        let mut files: Vec<_> = affected_by(&store, &edits, &target)
            .unwrap()
            .into_iter()
            .map(|f| (f.host_id, f.environment_id))
            .collect();
        files.sort();
        files
    };
    assert_eq!(
        of(&format!(r#"{{"kind":"environment","id":"{ENV}"}}"#)),
        [
            (HOST.to_string(), Some(ENV.to_string())),
            (OTHER.to_string(), Some(ENV.to_string()))
        ]
    );
    assert_eq!(
        of(&format!(r#"{{"kind":"host","id":"{HOST}"}}"#)).len(),
        3,
        "a host delete still lists its files under every environment"
    );
    assert!(of(r#"{"kind":"environment","id":"unknown"}"#).is_empty());
    let blank: DeleteTarget = serde_json::from_str(r#"{"kind":"environment","id":" "}"#).unwrap();
    assert_eq!(
        affected_by(&store, &edits, &blank).unwrap_err().code,
        "invalid_input"
    );
    assert!(hosts_of(&ConfigFile::default(), &blank).is_empty());
}

#[test]
fn ipc_shapes() {
    assert_eq!(
        serde_json::from_str::<Choice>(r#""overwrite""#).unwrap(),
        Choice::Overwrite
    );
    for raw in [r#""useServer""#, r#""use_server""#] {
        assert_eq!(
            serde_json::from_str::<Choice>(raw).unwrap(),
            Choice::UseServer
        );
    }
    assert!(serde_json::from_str::<Choice>(r#""merge""#).is_err());
    assert_eq!(
        serde_json::to_value(EditEvent::Removed { id: "x".into() }).unwrap(),
        serde_json::json!({"kind": "removed", "id": "x"})
    );
}

#[test]
fn blank_or_long_ids_are_invalid_input() {
    assert_eq!(required("id", " ").unwrap_err().code, "invalid_input");
    assert_eq!(
        required("id", &"x".repeat(65)).unwrap_err().code,
        "invalid_input"
    );
    assert!(required("id", "abc").is_ok());
    assert_eq!(check_path("").unwrap_err().code, "invalid_input");
    assert_eq!(
        check_path(&"/x".repeat(3000)).unwrap_err().code,
        "invalid_input"
    );
}
