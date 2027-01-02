use std::collections::HashSet;
use std::time::Duration;

use super::export::{
    ExportInput, ExportScope, build, counts, default_file_name, portable_path, slug,
};
use super::plan::Strategy;
use super::*;
use crate::config::model::AuthMethod;
use crate::config::{HostInput, Node, Variable, VariableKind, VariableScope};

const NOV_5: u64 = 1_793_873_520;

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

#[test]
fn stamps_are_utc_calendar_times() {
    let s = Stamp::of(at(NOV_5));
    assert_eq!(s.rfc3339(), "2026-11-05T10:12:00Z");
    assert_eq!(s.compact(), "20261105-101200");
    assert_eq!(Stamp::of(at(0)).date(), "1970-01-01");
    assert_eq!(Stamp::of(at(951_782_400)).date(), "2000-02-29");
}

#[test]
fn default_names_and_slugs() {
    assert_eq!(
        default_file_name(&ExportScope::All, None, "2026-11-05"),
        "carapace-all-2026-11-05.json"
    );
    assert_eq!(
        default_file_name(&ExportScope::Home, None, "d"),
        "carapace-home-d.json"
    );
    let p = ExportScope::Project("x".into());
    assert_eq!(
        default_file_name(&p, Some("Payments API (v2)!"), "d"),
        "carapace-payments-api-v2-d.json"
    );
    assert_eq!(slug("ÉÉÉ"), "project");
    assert_eq!(slug(&"a-".repeat(40)).len(), 39);
    assert!(slug(&"ab".repeat(40)).len() <= 40);
}

#[test]
fn key_paths_under_home_become_portable() {
    let home = if cfg!(windows) {
        r"C:\Users\me"
    } else {
        "/home/me"
    };
    let inside = if cfg!(windows) {
        r"C:\Users\ME\.ssh\id"
    } else {
        "/home/me/.ssh/id"
    };
    assert_eq!(portable_path(inside, Some(Path::new(home))), "~/.ssh/id");
    let sibling = if cfg!(windows) {
        r"C:\Users\meX\id"
    } else {
        "/home/meX/id"
    };
    assert_eq!(portable_path(sibling, Some(Path::new(home))), sibling);
    assert_eq!(portable_path("/opt/k", None), "/opt/k");
    assert_eq!(portable_path(home, Some(Path::new(home))), home);
}

#[test]
fn portable_paths_with_non_ascii_names_never_panic() {
    let (home, inside, other) = if cfg!(windows) {
        (
            r"C:\Users\İsmail",
            r"C:\Users\İsmail\.ssh\İd",
            r"C:\Users\İİİİİİ\x",
        )
    } else {
        ("/home/İsmail", "/home/İsmail/.ssh/İd", "/home/İİİİİİ/x")
    };
    assert_eq!(portable_path(inside, Some(Path::new(home))), "~/.ssh/İd");
    assert_eq!(portable_path(other, Some(Path::new(home))), other);
    assert_eq!(portable_path(home, Some(Path::new(other))), home);
}

fn file_key(path: &str) -> format::FileKey {
    format::FileKey {
        id: String::new(),
        name: "k".into(),
        path: path.into(),
        algorithm: crate::config::KeyAlgorithm::Ed25519,
        bits: None,
    }
}

#[test]
fn key_files_are_inspected_only_under_home_or_when_registered() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let inside = home.path().join("id_missing");
    let outside = elsewhere.path().join("id_other");
    let s = |p: &Path| p.to_str().unwrap().to_owned();
    let keys = [file_key(&s(&inside)), file_key(&s(&outside))];
    let probes = probe_keys(&keys, &[], Some(home.path()));
    assert_eq!(
        probes,
        vec![plan::KeyProbe::Missing, plan::KeyProbe::Refused]
    );
    let registered = probe_keys(&keys, &[s(&outside)], Some(home.path()));
    assert_eq!(
        registered[1],
        plan::KeyProbe::Missing,
        "a registered path is inspected"
    );
    assert_eq!(
        probe_keys(&[file_key("relative/k")], &[], Some(home.path())),
        vec![plan::KeyProbe::Refused]
    );
    #[cfg(windows)]
    assert_eq!(
        probe_keys(&[file_key(r"\\host\share\k")], &[], Some(home.path())),
        vec![plan::KeyProbe::Refused]
    );
    #[cfg(windows)]
    {
        let link = home.path().join("to-share");
        if std::os::windows::fs::symlink_dir(r"\\host\share", &link).is_ok() {
            let through = link.join("id");
            assert_eq!(
                probe_keys(&[file_key(&s(&through))], &[], Some(home.path())),
                vec![plan::KeyProbe::Refused],
                "a link under home to a share is never followed"
            );
        }
    }
}

#[test]
fn the_app_home_and_its_subfolders_are_refused() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("keys")).unwrap();
    assert!(inside_home(home.path(), home.path()));
    assert!(inside_home(&home.path().join("keys"), home.path()));
    let other = tempfile::tempdir().unwrap();
    assert!(!inside_home(other.path(), home.path()));
    let sibling = home.path().with_file_name(format!(
        "{}x",
        home.path().file_name().unwrap().to_str().unwrap()
    ));
    assert!(!inside_home(&sibling, home.path()));
}

#[test]
fn the_e2e_picker_hook_is_never_a_default_nor_in_release_builds() {
    const { assert!(!cfg!(feature = "e2e-pickers") || cfg!(debug_assertions)) };
    let manifest: toml::Table = toml::from_str(include_str!("../../Cargo.toml")).unwrap();
    let defaults = manifest
        .get("features")
        .and_then(|f| f.get("default"))
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(!defaults.iter().any(|f| f.as_str() == Some("e2e-pickers")));
    assert!(manifest["features"].get("e2e-pickers").is_some());
}

fn host(name: &str, password: Option<&str>) -> HostInput {
    HostInput {
        name: name.into(),
        hostname: "${addr}".into(),
        port: "22".into(),
        username: "u".into(),
        auth: AuthMethod::Password {
            password: password.map(str::to_owned),
        },
        jump_host_id: None,
    }
}

fn seeded(dir: &Path) -> ConfigStore {
    let store = ConfigStore::new(dir.to_path_buf());
    let p = store.create_project("Payments").unwrap();
    store
        .set_variables(
            &VariableScope::Global,
            &[
                Variable {
                    name: "addr".into(),
                    kind: VariableKind::Plain,
                    value: Some("10.0.0.1".into()),
                },
                Variable {
                    name: "pw".into(),
                    kind: VariableKind::Secret,
                    value: None,
                },
            ],
        )
        .unwrap();
    let c = store
        .create_collection(Some(&p.id), None, "Backend")
        .unwrap();
    store
        .create_host(Some(&p.id), Some(&c.id), &host("api", Some("${pw}")))
        .unwrap();
    store.create_host(None, None, &host("home", None)).unwrap();
    store
}

fn export_all(store: &ConfigStore) -> DataFile {
    let cfg = store.snapshot().unwrap();
    let input = ExportInput {
        scope: &ExportScope::All,
        include_shared: false,
        home: None,
        exported_at: Stamp::of(at(NOV_5)).rfc3339(),
        app_version: "0.2.0",
    };
    let file = build(&cfg, &input).unwrap();
    format::parse(&format::to_bytes(&file)).unwrap()
}

fn none(_: &plan::VarAccount) -> bool {
    false
}

fn apply_all(
    store: &ConfigStore,
    file: &DataFile,
    strategy: Strategy,
) -> Result<Applied, ApplyError> {
    let (_, rev) = store.snapshot_revision().unwrap();
    let connected = HashSet::new();
    let inputs = Inputs {
        file,
        keys: &[],
        connected: &connected,
        has_value: &none,
    };
    apply(store, &inputs, &rev, strategy, at(NOV_5), |_| Ok(()))
}

#[test]
fn an_export_reimported_into_an_empty_home_is_the_same_data() {
    let a = tempfile::tempdir().unwrap();
    let source = seeded(a.path());
    let file = export_all(&source);
    assert_eq!(counts(&file).hosts, 2);
    assert_eq!(counts(&file).secret_variables, 1);

    let b = tempfile::tempdir().unwrap();
    let target = ConfigStore::new(b.path().to_path_buf());
    let done = apply_all(&target, &file, Strategy::Merge).unwrap();
    assert!(done.outcome.plan.blocking.is_empty());
    assert_eq!(target.snapshot().unwrap(), source.snapshot().unwrap());
    assert!(done.backup.path.starts_with(b.path().join(backup::DIR)));

    let again = apply_all(&target, &file, Strategy::Merge).unwrap();
    let rows = &again.outcome.plan.rows;
    assert!(
        rows.iter()
            .all(|r| r.added + r.updated + r.removed + r.copied == 0),
        "{rows:?}"
    );
}

#[test]
fn a_project_export_carries_the_globals_its_hosts_use() {
    let a = tempfile::tempdir().unwrap();
    let store = seeded(a.path());
    let cfg = store.snapshot().unwrap();
    let id = cfg.projects[0].id.clone();
    let scope = ExportScope::Project(id.clone());
    let mut input = ExportInput {
        scope: &scope,
        include_shared: true,
        home: None,
        exported_at: String::new(),
        app_version: "0",
    };
    let file = build(&cfg, &input).unwrap();
    let names: Vec<&str> = file.variables.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, vec!["addr", "pw"]);
    assert_eq!(file.nodes.len(), 2);
    assert!(
        file.nodes
            .iter()
            .all(|n| n.project_id() == Some(id.as_str()))
    );
    assert!(format::parse(&format::to_bytes(&file)).is_ok());
    input.include_shared = false;
    assert!(build(&cfg, &input).unwrap().variables.is_empty());
    let unknown = ExportScope::Project("nope".into());
    input.scope = &unknown;
    assert!(build(&cfg, &input).is_none());
}

#[test]
fn apply_refuses_stale_and_blocked_imports_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let file = export_all(&store);
    let before = std::fs::read(dir.path().join("data.json")).unwrap();
    let connected = HashSet::new();
    let inputs = Inputs {
        file: &file,
        keys: &[],
        connected: &connected,
        has_value: &none,
    };
    let stale = apply(
        &store,
        &inputs,
        &Revision::of(None),
        Strategy::Merge,
        at(NOV_5),
        |_| Ok(()),
    );
    assert!(matches!(stale, Err(ApplyError::Data(ConfigError::Changed))));

    let (_, rev) = store.snapshot_revision().unwrap();
    let failed = apply(&store, &inputs, &rev, Strategy::Replace, at(NOV_5), |_| {
        Err(ConfigError::Keychain)
    });
    assert!(matches!(
        failed,
        Err(ApplyError::Data(ConfigError::Keychain))
    ));
    assert_eq!(std::fs::read(dir.path().join("data.json")).unwrap(), before);

    let mut big = file.clone();
    big.variables = (0..120)
        .map(|i| format::FileVariable {
            name: format!("v{i}"),
            kind: VariableKind::Plain,
            value: Some("x".into()),
        })
        .collect();
    let mut big2 = big.clone();
    big2.variables.iter_mut().for_each(|v| v.name.push('x'));
    let first = apply_all(&store, &big, Strategy::Merge).unwrap();
    assert!(first.outcome.plan.blocking.is_empty());
    let blocked = apply_all(&store, &big2, Strategy::Merge).unwrap_err();
    match blocked {
        ApplyError::Blocked(t) => {
            assert!(
                t.message
                    .starts_with("This import cannot be done with Merge: there would be"),
                "{t}"
            );
            assert_eq!(t.key, Some("errors.dataTransfer.importBlocked"));
            assert_eq!(t.params["strategy"], "merge");
            assert_eq!(
                t.params["reasons"][0]["key"],
                "errors.dataTransfer.wouldHaveTooManyGlobals"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_backup_failure_aborts_the_import() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let file = export_all(&store);
    std::fs::write(dir.path().join(backup::DIR), b"not a folder").unwrap();
    let before = std::fs::read(dir.path().join("data.json")).unwrap();
    let mut ran = false;
    let (_, rev) = store.snapshot_revision().unwrap();
    let connected = HashSet::new();
    let inputs = Inputs {
        file: &file,
        keys: &[],
        connected: &connected,
        has_value: &none,
    };
    let r = apply(&store, &inputs, &rev, Strategy::Replace, at(NOV_5), |_| {
        ran = true;
        Ok(())
    });
    assert!(matches!(r, Err(ApplyError::Data(ConfigError::Io))));
    assert!(!ran, "no keychain delete before the backup exists");
    assert_eq!(std::fs::read(dir.path().join("data.json")).unwrap(), before);
}

#[test]
fn the_backup_holds_the_previous_bytes_and_restores_them() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let before = std::fs::read(dir.path().join("data.json")).unwrap();
    let mut file = export_all(&store);
    file.nodes.retain(|n| n.name() != "home");
    let done = apply_all(&store, &file, Strategy::Replace).unwrap();
    assert_eq!(done.outcome.plan.removed_host_ids.len(), 1);
    assert_eq!(
        &*backup::read(&done.backup.path).unwrap(),
        before.as_slice()
    );
    assert_eq!(done.backup.name, "data-20261105-101200-before-import.json");

    let bytes = backup::read(&done.backup.path).unwrap();
    let (_, restored) = store
        .restore_data(&done.revision, &bytes, |_, _| Ok(()))
        .unwrap();
    assert_eq!(restored.nodes.len(), 3);
    assert_eq!(std::fs::read(dir.path().join("data.json")).unwrap(), before);
}

#[test]
fn a_project_export_carries_the_globals_its_requests_use() {
    use crate::config::model::{RequestDefinition, Row};
    let a = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(a.path().to_path_buf());
    let p = store.create_project("Api").unwrap();
    store
        .set_variables(
            &VariableScope::Global,
            &[
                Variable {
                    name: "base".into(),
                    kind: VariableKind::Plain,
                    value: Some("a.example".into()),
                },
                Variable {
                    name: "off".into(),
                    kind: VariableKind::Plain,
                    value: Some("x".into()),
                },
                Variable {
                    name: "unused".into(),
                    kind: VariableKind::Plain,
                    value: Some("y".into()),
                },
            ],
        )
        .unwrap();
    let definition = RequestDefinition {
        via_host_id: None,
        url: "https://${base}/".into(),
        headers: vec![Row {
            name: "X".into(),
            value: "${off}".into(),
            enabled: false,
        }],
        ..RequestDefinition::default()
    };
    store
        .create_request(Some(&p.id), None, "r", Some(&definition))
        .unwrap();
    let cfg = store.snapshot().unwrap();
    let scope = ExportScope::Project(p.id.clone());
    let input = ExportInput {
        scope: &scope,
        include_shared: true,
        home: None,
        exported_at: String::new(),
        app_version: "0",
    };
    let file = build(&cfg, &input).unwrap();
    let names: Vec<&str> = file.variables.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, vec!["base", "off"]);
    let c = counts(&file);
    assert_eq!((c.hosts, c.requests), (0, 1));
    let back = format::parse(&format::to_bytes(&file)).unwrap();
    assert_eq!(back.nodes, file.nodes);
}

fn jump(store: &ConfigStore, name: &str, to: Option<&str>) -> String {
    let input = HostInput {
        jump_host_id: to.map(str::to_owned),
        ..host(name, None)
    };
    store.create_host(None, None, &input).unwrap().id
}

#[test]
fn an_export_is_version_3_only_with_a_jump_host_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    assert_eq!(export_all(&store).version, 2);
    let bastion = jump(&store, "bastion", None);
    jump(&store, "db", Some(&bastion));
    let file = export_all(&store);
    assert_eq!(file.version, 3);

    let cfg = store.snapshot().unwrap();
    let project = ExportScope::Project(cfg.projects[0].id.clone());
    let input = ExportInput {
        scope: &project,
        include_shared: true,
        home: None,
        exported_at: String::new(),
        app_version: "0",
    };
    assert_eq!(build(&cfg, &input).unwrap().version, 2, "none in it");

    let other = tempfile::tempdir().unwrap();
    let target = ConfigStore::new(other.path().to_path_buf());
    apply_all(&target, &file, Strategy::Merge).unwrap();
    assert_eq!(target.snapshot().unwrap(), cfg);
}

#[test]
fn apply_refuses_a_loop_like_the_preview() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let a = jump(&store, "a", None);
    let mut file = export_all(&store);
    let b = jump(&store, "b", Some(&a));
    let before = std::fs::read(dir.path().join("data.json")).unwrap();
    for n in &mut file.nodes {
        if let Node::Host(h) = n
            && h.id == a
        {
            h.jump_host_id = Some(b.clone());
        }
    }
    match apply_all(&store, &file, Strategy::Merge).unwrap_err() {
        ApplyError::Blocked(t) => assert_eq!(
            t.params["reasons"][0]["key"],
            "errors.dataTransfer.jumpLoop"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read(dir.path().join("data.json")).unwrap(), before);
}

#[test]
fn an_export_is_version_4_only_with_an_api_key_in_it() {
    use crate::config::model::{ApiKeyPlace, RequestAuth, RequestDefinition};
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    let r = store.create_request(None, None, "keyed", None).unwrap();
    assert_eq!(export_all(&store).version, 2);
    let keyed = RequestDefinition {
        auth: RequestAuth::ApiKey {
            place: ApiKeyPlace::Query,
            name: "api_key".into(),
            value: Some("${token}".into()),
        },
        ..RequestDefinition::default()
    };
    store.update_request(&r.id, &keyed).unwrap();
    let file = export_all(&store);
    assert_eq!(file.version, 4);
    let back = format::parse(&format::to_bytes(&file)).unwrap();
    assert_eq!(back.nodes, file.nodes);

    let other = tempfile::tempdir().unwrap();
    let target = ConfigStore::new(other.path().to_path_buf());
    apply_all(&target, &file, Strategy::Merge).unwrap();
    assert_eq!(target.snapshot().unwrap(), store.snapshot().unwrap());
}

fn command(name: &str, text: &str) -> crate::config::CommandInput {
    crate::config::CommandInput {
        name: name.into(),
        text: text.into(),
        description: Some("what it does".into()),
    }
}

#[test]
fn an_export_is_version_5_only_with_a_command_in_it_and_reads_back_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let store = seeded(dir.path());
    assert_eq!(export_all(&store).version, 2);
    let text = "docker ps --format '{{.Names}}' \\{{end}}\n\t${HOME} $$ \"{{addr}}\"";
    let c = store
        .create_command(None, None, &command("ps", text))
        .unwrap();
    let file = export_all(&store);
    assert_eq!((file.version, counts(&file).commands), (5, 1));

    for strategy in Strategy::ALL {
        let other = tempfile::tempdir().unwrap();
        let target = ConfigStore::new(other.path().to_path_buf());
        apply_all(&target, &file, strategy).unwrap();
        assert_eq!(target.snapshot().unwrap(), store.snapshot().unwrap());
    }
    store.delete_command(&c.id).unwrap();
    assert_eq!(export_all(&store).version, 2);
}

#[test]
fn a_project_export_carries_the_globals_its_commands_use() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let p = store.create_project("Shop").unwrap().id;
    let plain = |name: &str| Variable {
        name: name.into(),
        kind: VariableKind::Plain,
        value: Some("x".into()),
    };
    let globals = [plain("used"), plain("escaped"), plain("home")];
    store
        .set_variables(&VariableScope::Global, &globals)
        .unwrap();
    let text = command("a", "{{used}} \\{{escaped}} ${escaped}");
    store.create_command(Some(&p), None, &text).unwrap();
    store
        .create_command(None, None, &command("b", "{{home}}"))
        .unwrap();
    let input = ExportInput {
        scope: &ExportScope::Project(p),
        include_shared: true,
        home: None,
        exported_at: String::new(),
        app_version: "0",
    };
    let file = build(&store.snapshot().unwrap(), &input).unwrap();
    let names: Vec<&str> = file.variables.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["used"]);
    assert_eq!(counts(&file).commands, 1);
}

/// Both fixtures were written by 0.8.0, the export from the data.
#[test]
fn an_export_without_commands_is_what_0_8_0_wrote() {
    let fixture = |text: &str| text.replace("\r\n", "\n");
    let data = fixture(include_str!("../../tests/fixtures/data-0.8.0.json"));
    let export = fixture(include_str!("../../tests/fixtures/export-0.8.0.json"));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.json"), data).unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let input = ExportInput {
        scope: &ExportScope::All,
        include_shared: false,
        home: None,
        exported_at: Stamp::of(at(NOV_5)).rfc3339(),
        app_version: "0.8.0",
    };
    let file = build(&store.snapshot().unwrap(), &input).unwrap();
    assert_eq!(String::from_utf8(format::to_bytes(&file)).unwrap(), export);
}
