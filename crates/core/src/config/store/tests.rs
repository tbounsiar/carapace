use std::sync::atomic::{AtomicBool, Ordering};

use super::migrate::{LegacyEnvironment, ProjectMove};
use super::*;
use crate::config::model::{AuthMethod, HostInput, VariableKind};

const V1_BACKUP: &str = "config.json.v1.bak";
const V2_BACKUP: &str = "config.json.v2.bak";

/// Records the plans it is given; fails them while `fail` is set.
#[derive(Default)]
struct Recorder {
    plans: Mutex<Vec<MigrationPlan>>,
    fail: AtomicBool,
}

impl Recorder {
    fn plans(&self) -> Vec<MigrationPlan> {
        self.plans.lock().unwrap().clone()
    }
}

impl KeychainMigration for Recorder {
    fn enter(&self) -> Box<dyn Held + '_> {
        Box::new(())
    }

    fn before_save(&self, plan: &MigrationPlan) -> Result<(), ()> {
        self.plans.lock().unwrap().push(plan.clone());
        if self.fail.load(Ordering::SeqCst) {
            Err(())
        } else {
            Ok(())
        }
    }
}

fn recording_store() -> (tempfile::TempDir, ConfigStore, Arc<Recorder>) {
    let dir = tempfile::tempdir().unwrap();
    let rec = Arc::new(Recorder::default());
    let s = ConfigStore::with_migration(dir.path().to_path_buf(), rec.clone());
    (dir, s, rec)
}

fn store() -> (tempfile::TempDir, ConfigStore) {
    let (d, s, _) = recording_store();
    (d, s)
}

fn abs_key() -> String {
    if cfg!(windows) {
        "C:\\keys\\id_ed25519".into()
    } else {
        "/home/u/.ssh/id_ed25519".into()
    }
}

fn input(name: &str) -> HostInput {
    HostInput {
        name: name.into(),
        hostname: "example.com".into(),
        port: "22".into(),
        username: "deploy".into(),
        auth: AuthMethod::Agent,
        jump_host_id: None,
    }
}

fn setup() -> (tempfile::TempDir, ConfigStore, Project) {
    let (d, s) = store();
    let p = s.create_project("Alpha").unwrap();
    (d, s, p)
}

fn invalid<T: std::fmt::Debug>(r: Result<T, ConfigError>) {
    assert!(matches!(r, Err(ConfigError::InvalidInput(_))), "{r:?}");
}

fn plain(name: &str, value: &str) -> Variable {
    Variable {
        name: name.into(),
        kind: VariableKind::Plain,
        value: Some(value.into()),
    }
}

fn secret(name: &str) -> Variable {
    Variable {
        name: name.into(),
        kind: VariableKind::Secret,
        value: None,
    }
}

#[test]
fn missing_file_is_empty_v5() {
    let (_d, s) = store();
    let cfg = s.snapshot().unwrap();
    assert_eq!(cfg.version, 5);
    assert!(cfg.projects.is_empty() && cfg.variables.is_empty());
}

#[test]
fn corrupt_file_is_reported_and_preserved() {
    let (d, s) = store();
    let path = d.path().join(FILE_NAME);
    fs::write(&path, "{ not json").unwrap();
    assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)));
    assert!(matches!(s.create_project("x"), Err(ConfigError::Corrupt)));
    assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
}

#[test]
fn unsupported_version_is_corrupt() {
    let (d, s) = store();
    for raw in [r#"{"version":9,"projects":[]}"#, r#"{"projects":[]}"#] {
        fs::write(d.path().join(FILE_NAME), raw).unwrap();
        assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)));
        assert_eq!(fs::read_to_string(d.path().join(FILE_NAME)).unwrap(), raw);
    }
}

#[test]
fn version_2_with_bad_shape_is_corrupt() {
    let (d, s) = store();
    fs::write(d.path().join(LEGACY_NAME), r#"{"version":2,"projects":7}"#).unwrap();
    assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)));
}

#[test]
fn version_1_is_backed_up_and_the_app_starts_empty() {
    let (d, s) = store();
    let v1 = r#"{"version":1,"projects":[{"id":"p","name":"Old","environments":[]}]}"#;
    fs::write(d.path().join(LEGACY_NAME), v1).unwrap();
    assert!(s.snapshot().unwrap().projects.is_empty());
    assert_eq!(fs::read_to_string(d.path().join(V1_BACKUP)).unwrap(), v1);
    assert!(!d.path().join(LEGACY_NAME).exists());
    assert!(!d.path().join(FILE_NAME).exists());

    s.create_project("New").unwrap();
    assert_eq!(s.snapshot().unwrap().projects[0].name, "New");

    // Once data.json exists a config.json is never read again.
    fs::write(d.path().join(LEGACY_NAME), v1).unwrap();
    s.snapshot().unwrap();
    assert_eq!(fs::read_to_string(d.path().join(LEGACY_NAME)).unwrap(), v1);
    fs::remove_file(d.path().join(FILE_NAME)).unwrap();
    assert!(s.create_project("Again").is_ok());
    assert_eq!(
        fs::read_to_string(d.path().join("config.json.v1.2.bak")).unwrap(),
        v1
    );
    assert_eq!(fs::read_to_string(d.path().join(V1_BACKUP)).unwrap(), v1);
    let names: Vec<_> = s
        .snapshot()
        .unwrap()
        .projects
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, vec!["Again"]);
}

#[test]
fn version_1_hosts_are_reported_once_for_keychain_cleanup() {
    let (d, s) = store();
    let v1 = r#"{"version":1,"projects":[
        {"id":"p1","name":"A","environments":[
            {"id":"e1","name":"dev","hosts":[{"id":"h1"},{"id":"h2"},{"name":"no id"}]},
            {"id":"e2","name":"prod","hosts":"garbage"}]},
        {"name":"no id","environments":[{"id":"e3","hosts":[{"id":"h3"}]}]}]}"#;
    fs::write(d.path().join(LEGACY_NAME), v1).unwrap();
    assert!(s.take_legacy_hosts().is_empty());
    s.snapshot().unwrap();
    let host = |h: &str| LegacyHost {
        project_id: "p1".into(),
        environment_id: "e1".into(),
        host_id: h.into(),
    };
    assert_eq!(s.take_legacy_hosts(), vec![host("h1"), host("h2")]);
    assert!(s.take_legacy_hosts().is_empty());
    s.snapshot().unwrap();
    assert!(s.take_legacy_hosts().is_empty());
}

#[test]
fn round_trip_and_disk_format() {
    let (d, s, p) = setup();
    let mut i = input("web");
    i.hostname = "${host}".into();
    i.port = "${port}".into();
    i.auth = AuthMethod::Key {
        key_path: abs_key(),
        passphrase: Some("${pp}".into()),
    };
    let h = s.create_host(Some(&p.id), None, &i).unwrap();
    s.set_variables(&VariableScope::Global, &[plain("user", "me"), secret("pp")])
        .unwrap();
    let fresh = ConfigStore::new(d.path().to_path_buf());
    let cfg = fresh.snapshot().unwrap();
    assert_eq!(cfg.nodes, vec![Node::Host(h)]);
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(d.path().join(FILE_NAME)).unwrap()).unwrap();
    assert_eq!(raw["version"], 5);
    assert_eq!(
        raw["variables"][0],
        serde_json::json!({"name":"user","kind":"plain","value":"me"})
    );
    assert_eq!(
        raw["variables"][1],
        serde_json::json!({"name":"pp","kind":"secret","value":null})
    );
    assert_eq!(
        raw["projects"][0],
        serde_json::json!({"id": p.id, "name": "Alpha", "variables": [], "environments": [],
            "activeEnvironmentId": null})
    );
    let host = &raw["nodes"][0];
    assert_eq!(host["kind"], "host");
    assert_eq!(host["projectId"], p.id);
    assert!(host["parentId"].is_null());
    assert_eq!(host["port"], "${port}");
    assert_eq!(host["auth"]["kind"], "key");
    assert_eq!(host["auth"]["keyPath"], abs_key());
    assert_eq!(host["auth"]["passphrase"], "${pp}");
    assert!(!d.path().join(TMP_NAME).exists());
}

#[test]
fn project_crud_and_conflicts() {
    let (_d, s) = store();
    let p = s.create_project("  Alpha  ").unwrap();
    assert_eq!(p.name, "Alpha");
    assert!(p.variables.is_empty());
    assert!(matches!(
        s.create_project("alpha"),
        Err(ConfigError::Conflict(_))
    ));
    let q = s.create_project("Beta").unwrap();
    assert!(matches!(
        s.rename_project(&q.id, "ALPHA"),
        Err(ConfigError::Conflict(_))
    ));
    assert_eq!(s.rename_project(&p.id, "ALPHA").unwrap().name, "ALPHA");
    assert_eq!(s.delete_project(&p.id).unwrap().0.id, p.id);
    assert_eq!(s.snapshot().unwrap().projects.len(), 1);
    assert!(matches!(
        s.delete_project(&p.id),
        Err(ConfigError::NotFound(_))
    ));
    assert!(matches!(
        s.rename_project("nope", "x"),
        Err(ConfigError::NotFound(_))
    ));
}

#[test]
fn name_rules() {
    let (_d, s) = store();
    invalid(s.create_project("   "));
    invalid(s.create_project(&"a".repeat(101)));
    assert!(s.create_project(&"a".repeat(100)).is_ok());
}

#[test]
fn hosts_belong_to_the_project() {
    let (_d, s, p) = setup();
    let h = s.create_host(Some(&p.id), None, &input("web")).unwrap();
    assert!(matches!(
        s.create_host(Some(&p.id), None, &input("WEB")),
        Err(ConfigError::Conflict(_))
    ));
    let other = s.create_project("Beta").unwrap();
    assert!(s.create_host(Some(&other.id), None, &input("web")).is_ok());
    let db = s.create_host(Some(&p.id), None, &input("db")).unwrap();
    assert!(matches!(
        s.update_host(&db.id, &input("web")),
        Err(ConfigError::Conflict(_))
    ));
    let mut upd = input("web");
    upd.port = "2222".into();
    upd.auth = AuthMethod::Password { password: None };
    let out = s.update_host(&h.id, &upd).unwrap();
    assert_eq!(
        (out.id.as_str(), out.port.as_str()),
        (h.id.as_str(), "2222")
    );
    assert!(matches!(
        s.update_host("nope", &upd),
        Err(ConfigError::NotFound(_))
    ));
    assert!(matches!(
        s.create_host(Some("nope"), None, &upd),
        Err(ConfigError::NotFound(_))
    ));
    assert_eq!(s.delete_host(&h.id).unwrap().id, h.id);
    assert!(matches!(
        s.delete_host(&h.id),
        Err(ConfigError::NotFound(_))
    ));
}

#[test]
fn literal_host_fields_are_validated_at_save_time() {
    let (_d, s, p) = setup();
    let try_with = |f: &dyn Fn(&mut HostInput)| {
        let mut i = input("h");
        f(&mut i);
        s.create_host(Some(&p.id), None, &i)
    };
    for bad in ["0", "65536", "-1", "", "abc", "22 "] {
        invalid(try_with(&|i| i.port = bad.into()));
    }
    invalid(try_with(&|i| i.hostname = String::new()));
    invalid(try_with(&|i| i.hostname = "a b".into()));
    invalid(try_with(&|i| i.hostname = "a\u{7}b".into()));
    invalid(try_with(&|i| i.hostname = "a".repeat(254)));
    invalid(try_with(&|i| i.hostname = "$${host}".into()));
    invalid(try_with(&|i| i.username = String::new()));
    invalid(try_with(&|i| i.username = "a b".into()));
    invalid(try_with(&|i| i.username = "a".repeat(65)));
    invalid(try_with(&|i| i.name = " ".into()));
    let key = |path: &str| AuthMethod::Key {
        key_path: path.into(),
        passphrase: None,
    };
    invalid(try_with(&|i| i.auth = key("relative/key")));
    invalid(try_with(&|i| i.auth = key("")));
    invalid(try_with(&|i| {
        i.auth = key(&format!("{}{}", abs_key(), "a".repeat(4096)))
    }));
    for bad in ["a/b", "a_b", "a@b", "[::1]", "h\u{e9}ost", "a;b"] {
        invalid(try_with(&|i| i.hostname = bad.into()));
    }
    for bad in [
        r"\\server\share\key",
        r"\\?\UNC\server\share\key",
        r"\\?\C:\keys\key",
        r"\\.\pipe\x",
        "//server/share/key",
        "~",
        "~user/key",
    ] {
        invalid(try_with(&|i| i.auth = key(bad)));
    }
    for (n, good) in ["a.example", "10.0.0.1", "fe80::1", "my-host.local"]
        .iter()
        .enumerate()
    {
        let ok = try_with(&|i| {
            i.name = format!("good{n}");
            i.hostname = (*good).into();
        });
        assert!(ok.is_ok(), "{good}");
    }
    assert!(
        try_with(&|i| {
            i.name = "tilde".into();
            i.auth = key("~/.ssh/id_ed25519");
        })
        .is_ok()
    );
    assert!(
        try_with(&|i| {
            i.name = "max".into();
            i.port = "65535".into();
        })
        .is_ok()
    );
    assert!(
        try_with(&|i| {
            i.name = "dollar".into();
            i.username = "pc$".into();
        })
        .is_ok()
    );
}

#[test]
fn templated_host_fields_are_checked_after_resolution_only() {
    let (_d, s, p) = setup();
    let mut i = input("t");
    i.hostname = "${a b}".into();
    invalid(s.create_host(Some(&p.id), None, &i));
    i.hostname = "${host}".into();
    i.port = "${port}".into();
    i.username = "${user}".into();
    i.auth = AuthMethod::Key {
        key_path: "${keys}/id".into(),
        passphrase: None,
    };
    assert!(s.create_host(Some(&p.id), None, &i).is_ok());
    let mut long = input("long");
    long.hostname = format!("${{h}}{}", "a".repeat(1024));
    invalid(s.create_host(Some(&p.id), None, &long));
}

#[test]
fn secret_fields_must_be_a_single_reference() {
    let (_d, s, p) = setup();
    let with = |n: &str, auth: AuthMethod| {
        let mut i = input(n);
        i.auth = auth;
        s.create_host(Some(&p.id), None, &i)
    };
    for bad in ["hunter2", "${pw} ", "x${pw}", "${pw}${pw}", ""] {
        let r = with(
            "a",
            AuthMethod::Password {
                password: Some(bad.into()),
            },
        );
        let Err(ConfigError::InvalidInput(msg)) = r else {
            panic!("{bad}: {r:?}");
        };
        assert!(!msg.message.contains("hunter2"));
        invalid(with(
            "b",
            AuthMethod::Key {
                key_path: "~/k".into(),
                passphrase: Some(bad.into()),
            },
        ));
    }
    assert!(
        with(
            "pw",
            AuthMethod::Password {
                password: Some("${pw}".into())
            }
        )
        .is_ok()
    );
    assert!(
        with(
            "key",
            AuthMethod::Key {
                key_path: "~/k".into(),
                passphrase: Some("${pp}".into())
            }
        )
        .is_ok()
    );
}

#[test]
fn variables_replace_the_scope_and_return_the_previous_list() {
    let (_d, s, p) = setup();
    let global = VariableScope::Global;
    let project = VariableScope::Project {
        project_id: p.id.clone(),
    };
    let (old, new) = s.set_variables(&global, &[plain("a", "1")]).unwrap();
    assert!(old.is_empty());
    assert_eq!(new, vec![plain("a", "1")]);
    let (old, _) = s.set_variables(&global, &[secret("b")]).unwrap();
    assert_eq!(old, vec![plain("a", "1")]);
    s.set_variables(&project, &[plain("p", "x")]).unwrap();
    let cfg = s.snapshot().unwrap();
    assert_eq!(cfg.variables, vec![secret("b")]);
    assert_eq!(cfg.projects[0].variables, vec![plain("p", "x")]);

    assert!(matches!(
        s.set_variables(
            &VariableScope::Project {
                project_id: "nope".into()
            },
            &[]
        ),
        Err(ConfigError::NotFound(_))
    ));
}

#[test]
fn variable_validation() {
    let (_d, s) = store();
    let g = VariableScope::Global;
    for bad in ["", "9x", "a b", "a/b", "é", &"a".repeat(65)] {
        invalid(s.set_variables(&g, &[plain(bad, "v")]));
    }
    invalid(s.set_variables(&g, &[plain("Host", "a"), secret("host")]));
    invalid(s.set_variables(&g, &[plain("v", &"x".repeat(4097))]));
    assert!(
        s.set_variables(&g, &[plain("v", &"x".repeat(4096))])
            .is_ok()
    );
    let mut leaking = secret("pw");
    leaking.value = Some("hunter2".into());
    let Err(ConfigError::InvalidInput(msg)) = s.set_variables(&g, &[leaking]) else {
        panic!("secret with a value accepted");
    };
    assert!(!msg.message.contains("hunter2"));
    let many: Vec<_> = (0..201).map(|i| plain(&format!("v{i}"), "")).collect();
    invalid(s.set_variables(&g, &many));
    assert!(s.set_variables(&g, &many[..200]).is_ok());
    let none = Variable {
        name: "n".into(),
        kind: VariableKind::Plain,
        value: None,
    };
    let (_, saved) = s.set_variables(&g, &[none]).unwrap();
    assert_eq!(saved, vec![plain("n", "")]);
    assert!(
        s.snapshot()
            .unwrap()
            .variables
            .iter()
            .all(|v| v.value.as_deref() != Some("hunter2"))
    );
}

#[cfg(unix)]
#[test]
fn config_temp_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let s = ConfigStore::new(dir.path().to_path_buf());
    s.create_project("p").unwrap();
    let mode = fs::metadata(dir.path().join(FILE_NAME))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn wire_format_is_camel_case() {
    let json = serde_json::to_value(AuthMethod::Key {
        key_path: "/k".into(),
        passphrase: None,
    })
    .unwrap();
    assert_eq!(
        json,
        serde_json::json!({"kind":"key","keyPath":"/k","passphrase":null})
    );
    let a: AuthMethod = serde_json::from_str(r#"{"kind":"password"}"#).unwrap();
    assert_eq!(a, AuthMethod::Password { password: None });
    let a: AuthMethod = serde_json::from_str(r#"{"kind":"key","keyPath":"~/k"}"#).unwrap();
    assert_eq!(
        a,
        AuthMethod::Key {
            key_path: "~/k".into(),
            passphrase: None
        }
    );
    let h: HostInput = serde_json::from_str(
        r#"{"name":"a","hostname":"h","port":2222,"username":"u","auth":{"kind":"agent"}}"#,
    )
    .unwrap();
    assert_eq!(h.port, "2222");
    let h: HostInput = serde_json::from_str(
        r#"{"name":"a","hostname":"h","port":"${port}","username":"u","auth":{"kind":"agent"}}"#,
    )
    .unwrap();
    assert_eq!(h.port, "${port}");
    let scope: VariableScope =
        serde_json::from_str(r#"{"kind":"project","projectId":"p"}"#).unwrap();
    assert_eq!(
        scope,
        VariableScope::Project {
            project_id: "p".into()
        }
    );
    assert_eq!(
        serde_json::from_str::<VariableScope>(
            r#"{"kind":"environment","projectId":"p","environmentId":"e"}"#
        )
        .unwrap(),
        VariableScope::Environment {
            project_id: "p".into(),
            environment_id: "e".into()
        }
    );
    assert!(
        serde_json::from_str::<VariableScope>(r#"{"kind":"environment","projectId":"p"}"#).is_err()
    );
    let g: VariableScope = serde_json::from_str(r#"{"kind":"global"}"#).unwrap();
    assert_eq!(g, VariableScope::Global);
}

#[test]
fn key_origin_is_filled_in_for_entries_written_without_it() {
    let (d, s) = store();
    let keys_dir = crate::keys::keys_dir(d.path());
    let entry = |id: &str, path: &std::path::Path, origin: Option<&str>| {
        let mut e = serde_json::json!({
            "id": id, "name": id, "path": path.to_str().unwrap(), "managed": false,
            "algorithm": "ed25519", "bits": null, "publicKey": "ssh-ed25519 AAAA",
            "fingerprint": "SHA256:x", "comment": "", "encrypted": false
        });
        if let Some(o) = origin {
            e["origin"] = o.into();
        }
        e
    };
    let other = d.path().join("elsewhere");
    let file = serde_json::json!({
        "version": 4,
        "keys": [
            entry("in", &keys_dir.join("a"), None),
            entry("out", &other.join("b"), None),
            entry("nested", &keys_dir.join("sub").join("c"), None),
            entry("kept", &keys_dir.join("d"), Some("imported")),
            entry("custom", &other.join("e"), Some("generated")),
        ]
    });
    fs::write(d.path().join(FILE_NAME), file.to_string()).unwrap();
    let origins: Vec<_> = s
        .snapshot()
        .unwrap()
        .keys
        .iter()
        .map(|k| (k.id.clone(), k.origin))
        .collect();
    use crate::config::KeyOrigin::{Generated, Imported};
    assert_eq!(
        origins,
        vec![
            ("in".into(), Generated),
            ("out".into(), Imported),
            ("nested".into(), Imported),
            ("kept".into(), Imported),
            ("custom".into(), Generated),
        ]
    );
    // Loading alone does not rewrite the file; the next change saves the origins.
    assert_eq!(
        fs::read_to_string(d.path().join(FILE_NAME)).unwrap(),
        file.to_string()
    );
    s.rename_key("in", "renamed").unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(d.path().join(FILE_NAME)).unwrap()).unwrap();
    assert_eq!(saved["keys"][0]["origin"], "generated");
    assert_eq!(saved["keys"][1]["origin"], "imported");
}

#[test]
fn keys_default_to_empty_and_stay_unique() {
    let (d, s) = store();
    fs::write(d.path().join(FILE_NAME), r#"{"version":3,"projects":[]}"#).unwrap();
    assert!(s.snapshot().unwrap().keys.is_empty());
    let key = |id: &str, name: &str, path: &str| KeyEntry {
        id: id.into(),
        name: name.into(),
        path: path.into(),
        managed: false,
        origin: crate::config::KeyOrigin::Imported,
        algorithm: crate::config::KeyAlgorithm::Ed25519,
        bits: None,
        public_key: "ssh-ed25519 AAAA".into(),
        fingerprint: "SHA256:x".into(),
        comment: String::new(),
        encrypted: false,
    };
    s.add_key(key("1", " a ", "/k/a")).unwrap();
    assert_eq!(s.snapshot().unwrap().keys[0].name, "a");
    assert!(matches!(
        s.add_key(key("2", "A", "/k/b")),
        Err(ConfigError::Exists(_))
    ));
    assert!(matches!(
        s.add_key(key("2", "b", "/k/a")),
        Err(ConfigError::Exists(_))
    ));
    invalid(s.add_key(key("2", &"x".repeat(65), "/k/c")));
    s.add_key(key("2", "b", "/k/b")).unwrap();
    assert!(matches!(
        s.rename_key("2", "A"),
        Err(ConfigError::Exists(_))
    ));
    assert_eq!(s.rename_key("2", "c").unwrap().name, "c");
    assert!(matches!(
        s.delete_key("9"),
        Err(ConfigError::NotFound("key"))
    ));
    assert_eq!(s.delete_key("1").unwrap().path, "/k/a");
    assert_eq!(s.snapshot().unwrap().keys.len(), 1);
}

const V2_FIXTURE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/config-v2.json"
));

fn json(raw: &[u8]) -> serde_json::Value {
    serde_json::from_slice(raw).unwrap()
}

/// The v3 document a v2 document must become: the active environment's variables replace the
/// project variables of the same name (case-insensitively) or are added, projects lose `hosts`,
/// `environments` and `activeEnvironmentId`, every host becomes a root node of its project,
/// everything else is copied as is.
fn expected_v3(v2: &serde_json::Value) -> serde_json::Value {
    let mut projects = Vec::new();
    let mut nodes = Vec::new();
    for p in v2["projects"].as_array().unwrap() {
        let mut project = p.as_object().unwrap().clone();
        let envs = project.remove("environments").unwrap();
        let active = project.remove("activeEnvironmentId").unwrap();
        let env = envs
            .as_array()
            .unwrap()
            .iter()
            .find(|e| active.is_string() && e["id"] == active);
        if let Some(env) = env {
            let vars = project["variables"].as_array_mut().unwrap();
            for v in env["variables"].as_array().unwrap() {
                let name = v["name"].as_str().unwrap().to_lowercase();
                match vars
                    .iter()
                    .position(|o| o["name"].as_str().unwrap().to_lowercase() == name)
                {
                    Some(i) => vars[i] = v.clone(),
                    None => vars.push(v.clone()),
                }
            }
        }
        project.insert("environments".into(), serde_json::json!([]));
        project.insert("activeEnvironmentId".into(), serde_json::Value::Null);
        for h in project.remove("hosts").unwrap().as_array().unwrap() {
            let mut node = h.as_object().unwrap().clone();
            node.insert("kind".into(), "host".into());
            node.insert("projectId".into(), p["id"].clone());
            node.insert("parentId".into(), serde_json::Value::Null);
            nodes.push(serde_json::Value::Object(node));
        }
        projects.push(serde_json::Value::Object(project));
    }
    // The fixture's key paths are not under the test's app home, so both are imported.
    let mut keys = v2["keys"].clone();
    for k in keys.as_array_mut().unwrap() {
        k["origin"] = "imported".into();
    }
    serde_json::json!({
        "version": 5,
        "variables": v2["variables"],
        "projects": projects,
        "nodes": nodes,
        "keys": keys,
    })
}

#[test]
fn v2_fixture_holds_no_secret_value() {
    let v2 = json(V2_FIXTURE);
    assert_eq!(v2["version"], 2);
    let mut lists = vec![&v2["variables"]];
    for p in v2["projects"].as_array().unwrap() {
        lists.push(&p["variables"]);
        for e in p["environments"].as_array().unwrap() {
            lists.push(&e["variables"]);
        }
        for h in p["hosts"].as_array().unwrap() {
            for field in ["password", "passphrase"] {
                if let Some(v) = h["auth"].get(field).and_then(|v| v.as_str()) {
                    assert!(crate::vars::single_reference(v).is_some(), "{v}");
                }
            }
        }
    }
    let mut secrets = 0;
    for v in lists.into_iter().flat_map(|l| l.as_array().unwrap()) {
        if v["kind"] == "secret" {
            secrets += 1;
            assert!(v["value"].is_null(), "{v}");
        }
    }
    assert!(secrets > 0, "the fixture covers secret variables");
}

#[test]
fn v2_fixture_migrates_losslessly_with_a_byte_identical_backup() {
    let (d, s, rec) = recording_store();
    fs::write(d.path().join(LEGACY_NAME), V2_FIXTURE).unwrap();
    let cfg = s.snapshot().unwrap();
    assert_eq!(fs::read(d.path().join(V2_BACKUP)).unwrap(), V2_FIXTURE);
    let expected = expected_v3(&json(V2_FIXTURE));
    assert_eq!(json(&fs::read(d.path().join(FILE_NAME)).unwrap()), expected);
    assert_eq!(serde_json::to_value(&cfg).unwrap(), expected);
    assert_eq!(cfg.nodes.len(), 5);
    assert!(!d.path().join(TMP_NAME).exists());

    let ids = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };
    let pay_hosts = ids(&[
        "f56a3080-ba46-4889-add1-3cf154d7322f",
        "14af5226-eee1-4826-9e93-b2476323ba5d",
        "32dd88ee-73e3-4a7f-86de-5688e175ba51",
    ]);
    let web_hosts = ids(&[
        "81ba5673-7466-4128-8434-6c33da28d8d3",
        "72d06ec1-9c8d-4e5c-89b6-75bf56c40301",
    ]);
    let env = |id: &str, secrets: &[&str]| LegacyEnvironment {
        environment_id: id.into(),
        secret_variables: ids(secrets),
    };
    let prod = "d0393fe4-b8d0-46e7-872f-8d3810ab88e8";
    assert_eq!(
        cfg.projects[0].variables,
        vec![
            plain("domain", "pay.example.com"),
            secret("db_password"),
            plain("host", "prod.pay.example.com"),
            secret("prod_pass"),
        ]
    );
    assert!(cfg.projects[1].variables.is_empty());
    assert!(cfg.projects[2].variables.is_empty());
    assert_eq!(
        s.take_legacy_projects(),
        vec![
            LegacyProject {
                project_id: "42544aa4-871d-4538-98d9-8fd45864d6c9".into(),
                host_ids: pay_hosts,
                environments: vec![
                    env("adc2171d-0474-48da-af85-32e019b2cecb", &[]),
                    env(prod, &["prod_pass"]),
                ],
            },
            LegacyProject {
                project_id: "da3a025b-e582-4a26-b5a1-d07dce013d6a".into(),
                host_ids: web_hosts,
                environments: vec![env("60483a41-4cc6-4063-9017-f4727fc8c194", &[])],
            },
        ]
    );
    assert_eq!(
        rec.plans(),
        vec![MigrationPlan {
            projects: vec![ProjectMove {
                project_id: "42544aa4-871d-4538-98d9-8fd45864d6c9".into(),
                environment_id: prod.into(),
                delete: Vec::new(),
                copy: vec!["prod_pass".into()],
            }],
        }]
    );

    let fresh = ConfigStore::new(d.path().to_path_buf());
    let again = fresh.snapshot().unwrap();
    assert_eq!(again, cfg);
    assert!(fresh.take_legacy_projects().is_empty());
    assert!(!d.path().join("config.json.v2.2.bak").exists());
}

#[test]
fn v2_fields_are_copied_one_by_one() {
    let (d, s) = store();
    let (p, e, h) = (
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
    );
    let v2 = format!(
        r#"{{"version":2,
        "variables":[{{"name":"g","kind":"plain","value":"1"}}],
        "projects":[
          {{"id":"{p}","name":"P","variables":[{{"name":"s","kind":"secret","value":null}}],
            "environments":[{{"id":"{e}","name":"dev","variables":[{{"name":"x","kind":"plain","value":"y"}}]}}],
            "hosts":[{{"id":"{h}","name":"web","hostname":"${{host}}","port":"2222","username":"u",
              "auth":{{"kind":"key","keyPath":"~/.ssh/id","passphrase":"${{s}}"}}}}],
            "activeEnvironmentId":"{e}"}},
          {{"id":"00000000-0000-4000-8000-000000000004","name":"Bare"}}],
        "keys":[{{"id":"k","name":"key","path":"/k","managed":false,"algorithm":"rsa","bits":4096,
          "publicKey":"ssh-rsa AAAA","fingerprint":"SHA256:x","comment":"c","encrypted":true}}]}}"#
    );
    fs::write(d.path().join(LEGACY_NAME), &v2).unwrap();
    let cfg = s.snapshot().unwrap();
    assert_eq!(cfg.version, 5);
    assert_eq!(cfg.variables, vec![plain("g", "1")]);
    let project = &cfg.projects[0];
    assert_eq!((project.id.as_str(), project.name.as_str()), (p, "P"));
    assert_eq!(project.variables, vec![secret("s"), plain("x", "y")]);
    let bare = &cfg.projects[1];
    assert_eq!(bare.name, "Bare");
    assert!(bare.variables.is_empty());
    let saved = json(&fs::read(d.path().join(FILE_NAME)).unwrap());
    for project in saved["projects"].as_array().unwrap() {
        let mut keys: Vec<&String> = project.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "activeEnvironmentId",
                "environments",
                "id",
                "name",
                "variables"
            ]
        );
        assert_eq!(project["environments"], serde_json::json!([]));
        assert!(project["activeEnvironmentId"].is_null());
    }
    assert_eq!(
        s.take_legacy_projects(),
        vec![LegacyProject {
            project_id: p.into(),
            host_ids: vec![h.into()],
            environments: vec![LegacyEnvironment {
                environment_id: e.into(),
                secret_variables: Vec::new(),
            }],
        }]
    );
    assert_eq!(
        cfg.nodes,
        vec![Node::Host(Host {
            id: h.into(),
            name: "web".into(),
            project_id: Some(p.into()),
            parent_id: None,
            hostname: "${host}".into(),
            port: "2222".into(),
            username: "u".into(),
            auth: AuthMethod::Key {
                key_path: "~/.ssh/id".into(),
                passphrase: Some("${s}".into()),
            },
            jump_host_id: None,
            tunnels: Vec::new(),
        })]
    );
    let key = &cfg.keys[0];
    assert_eq!(
        (key.id.as_str(), key.name.as_str(), key.path.as_str()),
        ("k", "key", "/k")
    );
    assert!(!key.managed && key.encrypted);
    assert_eq!(key.algorithm, crate::config::KeyAlgorithm::Rsa);
    assert_eq!(key.bits, Some(4096));
    assert_eq!(
        (
            key.public_key.as_str(),
            key.fingerprint.as_str(),
            key.comment.as_str()
        ),
        ("ssh-rsa AAAA", "SHA256:x", "c")
    );
    assert_eq!(fs::read_to_string(d.path().join(V2_BACKUP)).unwrap(), v2);
}

#[test]
fn v2_backups_are_never_overwritten() {
    let (d, s) = store();
    fs::write(d.path().join(V2_BACKUP), "older").unwrap();
    fs::write(d.path().join(LEGACY_NAME), V2_FIXTURE).unwrap();
    s.snapshot().unwrap();
    assert_eq!(
        fs::read_to_string(d.path().join(V2_BACKUP)).unwrap(),
        "older"
    );
    assert_eq!(
        fs::read(d.path().join("config.json.v2.2.bak")).unwrap(),
        V2_FIXTURE
    );
}

#[test]
fn a_split_without_a_free_backup_name_leaves_the_old_file_unread() {
    let (d, s) = store();
    fs::write(d.path().join(V2_BACKUP), "taken").unwrap();
    for n in 2..=MAX_BACKUPS {
        fs::write(d.path().join(format!("config.json.v2.{n}.bak")), "taken").unwrap();
    }
    fs::write(d.path().join(LEGACY_NAME), V2_FIXTURE).unwrap();
    let cfg = s.snapshot().unwrap();
    assert_eq!(fs::read(d.path().join(LEGACY_NAME)).unwrap(), V2_FIXTURE);
    assert_eq!(
        fs::read_to_string(d.path().join(V2_BACKUP)).unwrap(),
        "taken"
    );
    assert!(d.path().join(SETTINGS_NAME).exists());
    s.create_project("x").unwrap();
    assert_eq!(s.snapshot().unwrap().projects.len(), cfg.projects.len() + 1);
    assert_eq!(fs::read(d.path().join(LEGACY_NAME)).unwrap(), V2_FIXTURE);
}

#[test]
fn v2_breaking_the_invariants_is_corrupt_and_left_alone() {
    let (d, s) = store();
    let raw = r#"{"version":2,"projects":[{"id":"p1","name":"A","hosts":[]}]}"#;
    fs::write(d.path().join(LEGACY_NAME), raw).unwrap();
    assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)));
    assert_eq!(fs::read_to_string(d.path().join(LEGACY_NAME)).unwrap(), raw);
    assert!(!d.path().join(FILE_NAME).exists());
    assert!(!d.path().join(SETTINGS_NAME).exists());
    assert!(!d.path().join(V2_BACKUP).exists());
}

#[test]
fn v3_breaking_the_invariants_is_corrupt() {
    let id = |n: u8| format!("0000000a-0000-4000-8000-0000000000{n:02}");
    let p = id(1);
    let coll = |i: &str, project: Option<&str>, parent: Option<&str>| serde_json::json!({"kind":"collection","id":i,"name":i,"projectId":project,"parentId":parent});
    let host = |i: &str, project: Option<&str>, parent: Option<&str>| {
        serde_json::json!({"kind":"host","id":i,"name":i,"projectId":project,"parentId":parent,
            "hostname":"h","port":"22","username":"u","auth":{"kind":"agent"}})
    };
    let file = |nodes: Vec<serde_json::Value>| serde_json::json!({"version":3,"projects":[{"id":p,"name":"P"}],"nodes":nodes});
    let (a, b) = (id(10), id(11));
    let good = file(vec![coll(&a, Some(&p), None), host(&b, Some(&p), Some(&a))]);
    let bad = [
        file(vec![coll(&a.to_uppercase(), None, None)]),
        file(vec![coll("c1", None, None)]),
        file(vec![coll(&a, None, None), host(&a, None, None)]),
        file(vec![coll(&p, None, None)]),
        file(vec![coll(&a, Some(&id(99)), None)]),
        file(vec![host(&b, None, Some(&id(99)))]),
        file(vec![host(&a, None, None), host(&b, None, Some(&a))]),
        file(vec![coll(&a, Some(&p), None), host(&b, None, Some(&a))]),
        file(vec![coll(&a, None, Some(&b)), coll(&b, None, Some(&a))]),
        file(vec![coll(&a, None, Some(&a))]),
        file(vec![serde_json::json!({"kind":"folder","id":a,"name":"x"})]),
    ];
    let (d, s) = store();
    fs::write(d.path().join(FILE_NAME), good.to_string()).unwrap();
    assert_eq!(s.snapshot().unwrap().nodes.len(), 2);
    for raw in bad {
        let raw = raw.to_string();
        fs::write(d.path().join(FILE_NAME), &raw).unwrap();
        assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)), "{raw}");
        assert!(matches!(s.create_project("x"), Err(ConfigError::Corrupt)));
        assert_eq!(fs::read_to_string(d.path().join(FILE_NAME)).unwrap(), raw);
    }
}

#[test]
fn oversized_file_is_corrupt_and_left_alone() {
    let (d, s) = store();
    let mut raw = br#"{"version":3,"projects":[],"pad":""#.to_vec();
    raw.resize(MAX_FILE_BYTES as usize + 1, b' ');
    fs::write(d.path().join(FILE_NAME), &raw).unwrap();
    assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)));
    assert_eq!(fs::read(d.path().join(FILE_NAME)).unwrap().len(), raw.len());
}

#[test]
fn node_count_and_depth_limits_are_checked_on_load() {
    let id = || uuid::Uuid::new_v4().to_string();
    let coll = |i: &str, parent: Option<&str>| serde_json::json!({"kind":"collection","id":i,"name":i,"projectId":null,"parentId":parent});
    let (d, s) = store();
    let write = |nodes: Vec<serde_json::Value>| {
        fs::write(
            d.path().join(FILE_NAME),
            serde_json::json!({"version":3,"nodes":nodes}).to_string(),
        )
        .unwrap();
    };
    let many: Vec<_> = (0..=validate::MAX_NODES)
        .map(|_| coll(&id(), None))
        .collect();
    write(many[..validate::MAX_NODES].to_vec());
    assert!(s.snapshot().is_ok());
    write(many);
    assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)));

    let mut chain = Vec::new();
    let mut parent: Option<String> = None;
    for _ in 0..=validate::MAX_DEPTH {
        let i = id();
        chain.push(coll(&i, parent.as_deref()));
        parent = Some(i);
    }
    write(chain[..validate::MAX_DEPTH].to_vec());
    assert!(s.snapshot().is_ok());
    write(chain);
    assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)));
}

const P1: &str = "00000000-0000-4000-8000-000000000001";
const E1: &str = "00000000-0000-4000-8000-000000000002";
const P2: &str = "00000000-0000-4000-8000-000000000003";
const E2: &str = "00000000-0000-4000-8000-000000000004";
const H1: &str = "00000000-0000-4000-8000-000000000005";
const H2: &str = "00000000-0000-4000-8000-000000000006";

fn agent_host(id: &str, project: Option<&str>) -> serde_json::Value {
    serde_json::json!({"kind":"host","id":id,"name":id,"projectId":project,"parentId":null,
        "hostname":"h","port":"22","username":"u","auth":{"kind":"agent"}})
}

fn var(name: &str, value: Option<&str>) -> serde_json::Value {
    match value {
        Some(v) => serde_json::json!({"name":name,"kind":"plain","value":v}),
        None => serde_json::json!({"name":name,"kind":"secret","value":null}),
    }
}

/// A version 3 file as written before environments were removed: project `P1` with `E1`
/// (`pw` secret, `host` plain) and `E2` (one secret with an invalid name), project `P2`.
fn v3_with_environments(active: Option<&str>) -> serde_json::Value {
    serde_json::json!({"version":3,"variables":[],
        "projects":[
          {"id":P1,"name":"P","variables":[],
           "environments":[
             {"id":E1,"name":"dev","variables":[var("pw", None), var("host", Some("h"))]},
             {"id":E2,"name":"bad name","variables":[{"name":"a/b","kind":"secret","value":null}]}],
           "activeEnvironmentId":active},
          {"id":P2,"name":"Q","variables":[],"environments":[],"activeEnvironmentId":null}],
        "nodes":[agent_host(H1, Some(P1)), agent_host(H2, None)],
        "keys":[]})
}

/// Version 2 files only exist as a `config.json`.
fn name_of(raw: &str) -> &'static str {
    if json(raw.as_bytes())["version"] == 2 {
        LEGACY_NAME
    } else {
        FILE_NAME
    }
}

fn write(d: &tempfile::TempDir, file: &serde_json::Value) -> String {
    let raw = file.to_string();
    fs::write(d.path().join(name_of(&raw)), &raw).unwrap();
    raw
}

fn project_keys(d: &tempfile::TempDir) {
    let saved = json(&fs::read(d.path().join(FILE_NAME)).unwrap());
    for project in saved["projects"].as_array().unwrap() {
        let mut keys: Vec<&String> = project.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "activeEnvironmentId",
                "environments",
                "id",
                "name",
                "variables"
            ]
        );
        assert_eq!(project["environments"], serde_json::json!([]));
        assert!(project["activeEnvironmentId"].is_null());
    }
}

fn moves(project: &str, env: &str, delete: &[&str], copy: &[&str]) -> ProjectMove {
    let names = |l: &[&str]| l.iter().map(|n| n.to_string()).collect();
    ProjectMove {
        project_id: project.into(),
        environment_id: env.into(),
        delete: names(delete),
        copy: names(copy),
    }
}

fn refused(s: &ConfigStore, d: &tempfile::TempDir, raw: &str) {
    assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)), "{raw}");
    assert_eq!(
        fs::read_to_string(d.path().join(name_of(raw))).unwrap(),
        raw
    );
    assert!(!d.path().join(V2_BACKUP).exists());
    assert!(s.take_legacy_projects().is_empty());
}

#[test]
fn v3_leftover_active_environment_is_flattened_and_drained() {
    let (d, s, rec) = recording_store();
    write(&d, &v3_with_environments(Some(E1)));
    let cfg = s.snapshot().unwrap();
    assert_eq!(
        cfg.projects[0].variables,
        vec![secret("pw"), plain("host", "h")]
    );
    assert!(cfg.projects[1].variables.is_empty());
    assert_eq!(cfg.nodes.len(), 2);
    let saved = json(&fs::read(d.path().join(FILE_NAME)).unwrap());
    assert_eq!(saved, serde_json::to_value(&cfg).unwrap());
    project_keys(&d);
    assert!(!d.path().join(V2_BACKUP).exists());
    assert_eq!(
        rec.plans(),
        vec![MigrationPlan {
            projects: vec![moves(P1, E1, &[], &["pw"])]
        }]
    );
    assert_eq!(
        s.take_legacy_projects(),
        vec![LegacyProject {
            project_id: P1.into(),
            host_ids: vec![H1.into()],
            environments: vec![
                LegacyEnvironment {
                    environment_id: E1.into(),
                    secret_variables: vec!["pw".into()],
                },
                LegacyEnvironment {
                    environment_id: E2.into(),
                    secret_variables: Vec::new(),
                },
            ],
        }]
    );
    s.snapshot().unwrap();
    assert!(s.take_legacy_projects().is_empty());
    assert_eq!(rec.plans().len(), 1);

    // Restored later in the run: the plan runs again (idempotent), the cleanup does not.
    write(&d, &v3_with_environments(Some(E1)));
    assert_eq!(s.snapshot().unwrap().projects[0].variables.len(), 2);
    assert_eq!(rec.plans().len(), 2);
    assert!(s.take_legacy_projects().is_empty());
    project_keys(&d);
}

#[test]
fn no_active_environment_keeps_the_project_variables() {
    let (d, s, rec) = recording_store();
    write(&d, &v3_with_environments(None));
    assert!(s.snapshot().unwrap().projects[0].variables.is_empty());
    assert!(rec.plans().is_empty());
    assert_eq!(s.take_legacy_projects()[0].environments.len(), 2);
    project_keys(&d);
}

#[test]
fn v3_environment_fields_are_validated_strictly() {
    let mut cases = Vec::new();
    cases.push(v3_with_environments(Some(
        "00000000-0000-4000-8000-000000000009",
    )));
    cases.push(v3_with_environments(Some("not-a-uuid")));
    let mut other_project_env = v3_with_environments(None);
    other_project_env["projects"][1]["activeEnvironmentId"] = E1.into();
    cases.push(other_project_env);
    // Not canonical, a project id, a node id, used twice in the project.
    for id in ["0000000A-0000-4000-8000-000000000002", P2, H2, E1] {
        let mut file = v3_with_environments(None);
        file["projects"][0]["environments"][1]["id"] = id.into();
        cases.push(file);
    }
    let mut across = v3_with_environments(None);
    across["projects"][1]["environments"] = serde_json::json!([{"id":E1,"name":"same id"}]);
    cases.push(across);
    let mut no_id = v3_with_environments(None);
    no_id["projects"][0]["environments"][1] = serde_json::json!({"name":"no id"});
    cases.push(no_id);
    let mut garbage = v3_with_environments(None);
    garbage["projects"][0]["environments"] = serde_json::json!(["garbage"]);
    cases.push(garbage);
    let mut dupes = v3_with_environments(Some(E1));
    dupes["projects"][0]["environments"][0]["variables"] =
        serde_json::json!([var("pw", None), var("PW", None)]);
    cases.push(dupes);
    let mut valued = v3_with_environments(Some(E1));
    valued["projects"][0]["environments"][0]["variables"] =
        serde_json::json!([{"name":"pw","kind":"secret","value":"hunter2"}]);
    cases.push(valued);
    for file in cases {
        let (d, s, rec) = recording_store();
        let raw = write(&d, &file);
        refused(&s, &d, &raw);
        assert!(rec.plans().is_empty());
    }
}

/// A version 2 file of one project `P1` with these project and active environment variables.
fn v2_with(project: &[serde_json::Value], env: &[serde_json::Value]) -> serde_json::Value {
    serde_json::json!({"version":2,"projects":[{"id":P1,"name":"P","variables":project,
        "environments":[{"id":E1,"name":"prod","variables":env},{"id":E2,"name":"dev","variables":[]}],
        "hosts":[{"id":H1,"name":"a","hostname":"h","port":"22","username":"u","auth":{"kind":"agent"}}],
        "activeEnvironmentId":E1}]})
}

#[test]
fn v2_dangling_active_environment_is_no_active_environment() {
    for active in [
        serde_json::json!("00000000-0000-4000-8000-000000000009"),
        serde_json::json!("not-a-uuid"),
    ] {
        let (d, s, rec) = recording_store();
        let mut file = v2_with(&[var("pw", None)], &[var("pw", None)]);
        file["projects"][0]["activeEnvironmentId"] = active;
        write(&d, &file);
        assert_eq!(
            s.snapshot().unwrap().projects[0].variables,
            vec![secret("pw")]
        );
        assert!(rec.plans().is_empty());
        assert!(d.path().join(V2_BACKUP).exists());
    }
}

#[test]
fn v2_active_environment_of_another_project_is_never_copied() {
    let (d, s, rec) = recording_store();
    let file = serde_json::json!({"version":2,"projects":[
        {"id":P1,"name":"A","environments":[{"id":E1,"name":"prod","variables":[var("pw", None)]}]},
        {"id":P2,"name":"B","variables":[],"environments":[],"activeEnvironmentId":E1}]});
    write(&d, &file);
    let cfg = s.snapshot().unwrap();
    assert!(cfg.projects[0].variables.is_empty() && cfg.projects[1].variables.is_empty());
    assert!(rec.plans().is_empty());
}

#[test]
fn v2_environment_ids_must_be_canonical_and_unique() {
    for envs in [
        serde_json::json!([{"id":"dev","name":"dev"}]),
        serde_json::json!([{"id":P1,"name":"same as the project"}]),
        serde_json::json!([{"id":E1,"name":"a"},{"id":E1,"name":"b"}]),
    ] {
        let (d, s) = store();
        let file = serde_json::json!({"version":2,"projects":[
            {"id":P1,"name":"P","environments":envs,"hosts":[]}]});
        let raw = write(&d, &file);
        refused(&s, &d, &raw);
    }
}

#[test]
fn flatten_replaces_by_exact_name_and_plans_the_secrets() {
    let (d, s, rec) = recording_store();
    let raw = write(
        &d,
        &v2_with(
            &[
                var("pw", None),
                var("token", None),
                var("host", Some("a")),
                var("keep", Some("k")),
            ],
            &[
                var("pw", None),
                var("token", Some("t")),
                var("host", Some("b")),
                var("extra", Some("e")),
                var("new", None),
            ],
        ),
    );
    let cfg = s.snapshot().unwrap();
    assert_eq!(
        cfg.projects[0].variables,
        vec![
            secret("pw"),
            plain("token", "t"),
            plain("host", "b"),
            plain("keep", "k"),
            plain("extra", "e"),
            secret("new"),
        ]
    );
    assert_eq!(
        rec.plans(),
        vec![MigrationPlan {
            projects: vec![moves(P1, E1, &["token"], &["pw", "new"])]
        }]
    );
    let drained = s.take_legacy_projects();
    assert_eq!(drained[0].host_ids, vec![H1.to_string()]);
    assert_eq!(fs::read_to_string(d.path().join(V2_BACKUP)).unwrap(), raw);
}

#[test]
fn a_case_only_difference_with_the_project_is_refused() {
    // Project `PW`, active env `pw`, global `PW`: renaming would make `${PW}` resolve to the
    // global secret.
    for (project, env) in [
        (var("PW", None), var("pw", None)),
        (var("HOST", Some("a")), var("host", Some("b"))),
        (var("Pw", None), var("pw", Some("plain"))),
    ] {
        let (d, s, rec) = recording_store();
        let mut file = v2_with(&[project], &[env]);
        file["variables"] = serde_json::json!([var("PW", None), var("HOST", Some("g"))]);
        file["projects"][0]["hosts"][0]["hostname"] = "${HOST}".into();
        file["projects"][0]["hosts"][0]["auth"] =
            serde_json::json!({"kind":"password","password":"${PW}"});
        let raw = write(&d, &file);
        refused(&s, &d, &raw);
        assert!(rec.plans().is_empty());
    }
}

#[test]
fn flatten_over_the_variable_limit_is_corrupt_and_left_alone() {
    let (d, s) = store();
    let project: Vec<_> = (0..150).map(|i| var(&format!("p{i}"), Some("x"))).collect();
    let env: Vec<_> = (0..60).map(|i| var(&format!("e{i}"), Some("x"))).collect();
    let raw = write(&d, &v2_with(&project, &env));
    refused(&s, &d, &raw);
    write(&d, &v2_with(&project, &env[..50]));
    assert_eq!(s.snapshot().unwrap().projects[0].variables.len(), 200);
}

#[test]
fn failed_keychain_step_writes_nothing_and_is_retried() {
    let (d, s, rec) = recording_store();
    rec.fail.store(true, Ordering::SeqCst);
    for file in [
        v2_with(&[], &[var("pw", None)]),
        v3_with_environments(Some(E1)),
    ] {
        let raw = write(&d, &file);
        assert!(matches!(s.snapshot(), Err(ConfigError::Keychain)));
        assert!(matches!(s.create_project("x"), Err(ConfigError::Keychain)));
        assert_eq!(
            fs::read_to_string(d.path().join(name_of(&raw))).unwrap(),
            raw
        );
        assert!(!d.path().join(SETTINGS_NAME).exists());
        assert!(!d.path().join(V2_BACKUP).exists());
        assert!(s.take_legacy_projects().is_empty());
    }
    rec.fail.store(false, Ordering::SeqCst);
    assert_eq!(
        s.snapshot().unwrap().projects[0].variables,
        vec![secret("pw"), plain("host", "h")]
    );
    assert_eq!(s.take_legacy_projects().len(), 1);
    project_keys(&d);
}

#[test]
fn secrets_need_a_keychain_but_plain_variables_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let s = ConfigStore::new(dir.path().to_path_buf());
    let raw = write(&dir, &v2_with(&[], &[var("pw", None)]));
    assert!(matches!(s.snapshot(), Err(ConfigError::Keychain)));
    assert_eq!(
        fs::read_to_string(dir.path().join(LEGACY_NAME)).unwrap(),
        raw
    );

    write(
        &dir,
        &v2_with(&[var("x", Some("1"))], &[var("x", Some("2"))]),
    );
    assert_eq!(
        s.snapshot().unwrap().projects[0].variables,
        vec![plain("x", "2")]
    );

    let (d, s, rec) = recording_store();
    rec.fail.store(true, Ordering::SeqCst);
    write(&d, &v2_with(&[var("x", Some("1"))], &[var("y", Some("2"))]));
    assert_eq!(s.snapshot().unwrap().projects[0].variables.len(), 2);
    assert!(rec.plans().is_empty());
}

#[test]
fn migration_keychain_work_is_capped() {
    let projects: Vec<_> = (0..26)
        .map(|i| {
            let e = uuid::Uuid::new_v4().to_string();
            let vars: Vec<_> = (0..200).map(|n| var(&format!("s{n}"), None)).collect();
            serde_json::json!({"id":uuid::Uuid::new_v4().to_string(),"name":format!("p{i}"),
                "environments":[{"id":e,"variables":vars}],"activeEnvironmentId":e})
        })
        .collect();
    let (d, s, rec) = recording_store();
    let raw = write(&d, &serde_json::json!({"version":3,"projects":projects}));
    refused(&s, &d, &raw);
    assert!(rec.plans().is_empty());
    const { assert!(26 * 400 > migrate::MAX_MIGRATION_CALLS) };
}

#[test]
fn migration_of_a_file_replaced_at_runtime_runs_inside_that_operation() {
    let (d, s, rec) = recording_store();
    s.create_project("Before").unwrap();
    write(&d, &v3_with_environments(Some(E1)));
    s.create_project("After").unwrap();
    assert_eq!(rec.plans().len(), 1);
    let cfg = s.snapshot().unwrap();
    let names: Vec<_> = cfg.projects.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["P", "Q", "After"]);
    assert_eq!(
        cfg.projects[0].variables,
        vec![secret("pw"), plain("host", "h")]
    );
}

#[test]
fn v3_without_environment_fields_is_not_rewritten() {
    let (d, s) = store();
    let p = s.create_project("P").unwrap();
    let raw = fs::read(d.path().join(FILE_NAME)).unwrap();
    assert_eq!(s.snapshot().unwrap().projects, vec![p]);
    assert!(s.take_legacy_projects().is_empty());
    assert_eq!(fs::read(d.path().join(FILE_NAME)).unwrap(), raw);
}

#[test]
fn many_environments_are_capped_and_hosts_listed_once() {
    let (d, s) = store();
    let envs: Vec<_> = (0..1500)
        .map(|_| serde_json::json!({"id":uuid::Uuid::new_v4().to_string(),"name":"e"}))
        .collect();
    let hosts: Vec<_> = (0..50)
        .map(|_| agent_host(&uuid::Uuid::new_v4().to_string(), Some(P1)))
        .collect();
    write(
        &d,
        &serde_json::json!({"version":3,"projects":[{"id":P1,"name":"P","environments":envs}],
            "nodes":hosts}),
    );
    s.snapshot().unwrap();
    project_keys(&d);
    let drained = s.take_legacy_projects();
    assert_eq!(drained.len(), 1);
    assert_eq!(
        drained[0].environments.len(),
        migrate::MAX_LEGACY_ENVIRONMENTS
    );
    assert_eq!(drained[0].host_ids.len(), 50);
}

#[test]
fn errors_carry_keys_and_params() {
    let t = ConfigError::NotFound("host").text();
    assert_eq!(t.key, Some("errors.config.notFound"));
    assert_eq!(t.params["what"], "host");
    assert_eq!(t.message, "host not found");
    let t = ConfigError::Conflict("project").text();
    assert_eq!(t.key, Some("errors.config.alreadyExists"));
    assert_eq!(t.params["what"], "project");
    let t = ConfigError::Exists("a key with this file").text();
    assert_eq!(t.key, Some("errors.config.keyFileTaken"));
    assert_eq!(t.message, "a key with this file already exists");
    assert_eq!(
        ConfigError::Corrupt.text().key,
        Some("errors.config.corrupt")
    );

    let (_d, s) = store();
    let Err(ConfigError::InvalidInput(t)) = s.create_project(" ") else {
        panic!("empty name accepted");
    };
    assert_eq!(t.key, Some("errors.config.nameLength"));
    assert_eq!(t.params["max"], 100);
    let g = VariableScope::Global;
    let dup = [plain("a", ""), plain("A", "")];
    let Err(ConfigError::InvalidInput(t)) = s.set_variables(&g, &dup) else {
        panic!("duplicate accepted");
    };
    assert_eq!(t.key, Some("errors.config.variableTwice"));
    assert_eq!(t.params["name"], "A");
    assert_eq!(t.message, "variable A is defined twice");
}

#[test]
fn host_field_errors_name_the_field_by_code() {
    let mut input = HostInput {
        name: "h".into(),
        hostname: "a b".into(),
        port: "22".into(),
        username: "u".into(),
        auth: AuthMethod::Agent,
        jump_host_id: None,
    };
    let Err(ConfigError::InvalidInput(t)) = validate::host(&input) else {
        panic!("bad hostname accepted");
    };
    assert_eq!(t.key, Some("errors.config.fieldWhitespace"));
    assert_eq!(t.params["field"], "hostname");
    input.hostname = "h".into();
    input.port = "x".repeat(2000);
    let Err(ConfigError::InvalidInput(t)) = validate::host(&input) else {
        panic!("long port accepted");
    };
    assert_eq!(t.key, Some("errors.config.templateTooLong"));
    assert_eq!(t.params["field"], "port");
    assert_eq!(t.params["max"], 1024);
    assert_eq!(t.message, "port is longer than 1024 characters");
    input.port = "22".into();
    input.auth = AuthMethod::Password {
        password: Some("hunter2".into()),
    };
    let Err(ConfigError::InvalidInput(t)) = validate::host(&input) else {
        panic!("plain password accepted");
    };
    assert_eq!(t.key, Some("errors.config.secretFieldReference"));
    assert_eq!(t.params["field"], "password");
    assert!(!serde_json::to_string(&t).unwrap().contains("hunter2"));
}

#[test]
fn a_v4_file_loads_and_is_written_back_as_v5() {
    let (d, s) = store();
    let v4 = r#"{"version":4,"variables":[],"projects":[],"nodes":[],"keys":[]}"#;
    fs::write(d.path().join(FILE_NAME), v4).unwrap();
    assert_eq!(s.snapshot().unwrap().version, 5);
    assert_eq!(fs::read_to_string(d.path().join(FILE_NAME)).unwrap(), v4);
    s.create_request(None, None, "r", None).unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(d.path().join(FILE_NAME)).unwrap()).unwrap();
    assert_eq!(raw["version"], 5);
    assert_eq!(raw["nodes"][0]["kind"], "request");
}

#[test]
fn an_unknown_request_body_or_auth_kind_is_corrupt() {
    let (d, s) = store();
    for (body, auth) in [("none", "none"), ("file", "none"), ("none", "digest")] {
        let raw = format!(
            r#"{{"version":5,"nodes":[{{"kind":"request","id":"00000000-0000-4000-8000-000000000001","name":"r","projectId":null,"parentId":null,"method":"GET","url":"","body":{{"kind":"{body}"}},"auth":{{"kind":"{auth}"}}}}]}}"#
        );
        fs::write(d.path().join(FILE_NAME), &raw).unwrap();
        if body == auth {
            assert_eq!(s.snapshot().unwrap().nodes.len(), 1);
            continue;
        }
        assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)), "{raw}");
    }
}

#[test]
fn commands_edited_by_hand_are_cleaned_and_bounded() {
    let (d, s) = store();
    let path = d.path().join(FILE_NAME);
    let write = |name: &str, text: &str, description: &str| {
        let file = serde_json::json!({"version": 8, "nodes": [{
            "kind": "command", "id": P1, "name": name, "projectId": null, "parentId": null,
            "text": text, "description": description,
        }]});
        fs::write(&path, file.to_string()).unwrap();
    };
    write("a\u{202e}b", "ls\r\u{1b}[201~\u{200b}\u{202e}-la \n", " ");
    let cfg = s.snapshot().unwrap();
    let c = cfg.command(P1).unwrap();
    assert_eq!((c.name.as_str(), c.text.as_str()), ("ab", "ls\n[201~-la"));
    assert_eq!(c.description, None);

    let (long, described) = ("x".repeat(8193), "x".repeat(501));
    for (text, description) in [("", ""), (long.as_str(), ""), ("x", described.as_str())] {
        write("a", text, description);
        assert!(matches!(s.snapshot(), Err(ConfigError::Corrupt)));
    }
}

/// `data-0.8.0.json` was written by 0.8.0. An older version must keep reading a file without
/// commands, and a backup stay comparable.
#[test]
fn a_file_without_commands_is_written_as_0_8_0_wrote_it() {
    let golden = include_str!("../../../tests/fixtures/data-0.8.0.json").replace("\r\n", "\n");
    let (d, s) = store();
    let path = d.path().join(FILE_NAME);
    fs::write(&path, &golden).unwrap();
    let input = crate::config::CommandInput {
        name: "a".into(),
        text: "df -h".into(),
        description: None,
    };
    let c = s.create_command(None, None, &input).unwrap();
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("\"version\": 8")
    );
    s.delete_command(&c.id).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), golden);
}
