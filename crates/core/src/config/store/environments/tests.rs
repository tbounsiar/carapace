use std::fs;

use super::super::{FILE_NAME, VERSION};
use super::*;
use crate::config::model::{Variable, VariableKind, VariableScope};

const P: &str = "00000000-0000-4000-8000-000000000001";
const H: &str = "00000000-0000-4000-8000-000000000002";
const E: &str = "00000000-0000-4000-8000-000000000003";
const Q: &str = "00000000-0000-4000-8000-000000000004";

fn store() -> (tempfile::TempDir, ConfigStore) {
    let dir = tempfile::tempdir().unwrap();
    let s = ConfigStore::new(dir.path().to_path_buf());
    (dir, s)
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

fn raw(dir: &tempfile::TempDir) -> serde_json::Value {
    serde_json::from_slice(&fs::read(dir.path().join(FILE_NAME)).unwrap()).unwrap()
}

fn write(dir: &tempfile::TempDir, v: serde_json::Value) {
    fs::write(dir.path().join(FILE_NAME), v.to_string()).unwrap();
}

fn host(id: &str, project: Option<&str>) -> serde_json::Value {
    serde_json::json!({"kind":"host","id":id,"name":id,"projectId":project,"parentId":null,
        "hostname":"h","port":"22","username":"u","auth":{"kind":"agent"}})
}

fn env(id: &str, name: &str) -> serde_json::Value {
    serde_json::json!({"id":id,"name":name,"kind":"staging","variables":[]})
}

fn v4(environments: serde_json::Value, active: Option<&str>) -> serde_json::Value {
    serde_json::json!({"version":4,"projects":[{"id":P,"name":"P","variables":[],
        "environments":environments,"activeEnvironmentId":active}],"nodes":[host(H, Some(P))]})
}

#[test]
fn a_v3_file_loads_without_environments_and_is_written_back_as_v5() {
    let (dir, s) = store();
    let v3 = serde_json::json!({"version":3,"projects":[{"id":P,"name":"P","variables":[]}],
        "nodes":[host(H, Some(P))]});
    write(&dir, v3.clone());
    let cfg = s.snapshot().unwrap();
    assert_eq!(cfg.version, VERSION);
    assert!(cfg.projects[0].environments.is_empty());
    assert_eq!(cfg.projects[0].active_environment_id, None);
    assert_eq!(raw(&dir), v3, "a read does not rewrite the file");

    s.create_environment(P, "Prod", EnvironmentKind::Production)
        .unwrap();
    let saved = raw(&dir);
    assert_eq!(saved["version"], 5);
    assert_eq!(saved["projects"][0]["environments"][0]["name"], "Prod");
    assert_eq!(
        saved["projects"][0]["environments"][0]["kind"],
        "production"
    );
    assert_eq!(
        saved["projects"][0]["activeEnvironmentId"],
        serde_json::Value::Null
    );
}

#[test]
fn a_v4_file_round_trips_its_environments() {
    let (dir, s) = store();
    let mut file = v4(serde_json::json!([env(E, "Dev")]), Some(E));
    file["projects"][0]["environments"][0]["variables"] =
        serde_json::json!([plain("host", "dev.example"), secret("pw")]);
    write(&dir, file);
    let cfg = s.snapshot().unwrap();
    let p = &cfg.projects[0];
    assert_eq!(p.active_environment_id.as_deref(), Some(E));
    assert_eq!(
        p.environment(E).unwrap().variables,
        vec![plain("host", "dev.example"), secret("pw")]
    );
    s.set_active_environment(P, None).unwrap();
    let back = s.snapshot().unwrap();
    assert_eq!(back.projects[0].environments, p.environments);
    assert_eq!(back.projects[0].active_environment_id, None);
}

#[test]
fn a_file_with_bad_environments_is_corrupt() {
    let names: Vec<serde_json::Value> = (0..=MAX_ENVIRONMENTS)
        .map(|i| {
            env(
                &format!("00000000-0000-4000-8000-1{i:011}"),
                &format!("e{i}"),
            )
        })
        .collect();
    let not_canonical = v4(serde_json::json!([env(&E.replace("-", ""), "a")]), None);
    let mut bad_kind = v4(serde_json::json!([env(E, "a")]), None);
    bad_kind["projects"][0]["environments"][0]["kind"] = "qa".into();
    let mut secret_value = v4(serde_json::json!([env(E, "a")]), None);
    secret_value["projects"][0]["environments"][0]["variables"] =
        serde_json::json!([{"name":"pw","kind":"secret","value":"x"}]);
    let mut other_project = v4(serde_json::json!([env(E, "a")]), None);
    other_project["projects"].as_array_mut().unwrap().push(
        serde_json::json!({"id":Q,"name":"Q","variables":[],"environments":[],
            "activeEnvironmentId":E}),
    );
    let cases = [
        ("too many", v4(serde_json::Value::Array(names), None)),
        (
            "same name",
            v4(serde_json::json!([env(E, "a"), env(Q, "A")]), None),
        ),
        (
            "untrimmed name",
            v4(serde_json::json!([env(E, " a")]), None),
        ),
        ("empty name", v4(serde_json::json!([env(E, "")]), None)),
        (
            "id twice",
            v4(serde_json::json!([env(E, "a"), env(E, "b")]), None),
        ),
        (
            "id of the project",
            v4(serde_json::json!([env(P, "a")]), None),
        ),
        ("id of a host", v4(serde_json::json!([env(H, "a")]), None)),
        ("not canonical", not_canonical),
        (
            "dangling active",
            v4(serde_json::json!([env(E, "a")]), Some(Q)),
        ),
        ("active of another project", other_project),
        ("unknown kind", bad_kind),
        ("secret with a value", secret_value),
    ];
    for (what, file) in cases {
        let (dir, s) = store();
        write(&dir, file.clone());
        assert!(
            matches!(s.snapshot(), Err(ConfigError::Corrupt)),
            "{what} must be refused"
        );
        assert_eq!(raw(&dir), file, "{what}: the file is left alone");
    }
}

#[test]
fn create_update_and_limits() {
    let (_dir, s) = store();
    let p = s.create_project("P").unwrap();
    let dev = s
        .create_environment(&p.id, " Dev ", EnvironmentKind::Development)
        .unwrap();
    assert_eq!(dev.name, "Dev");
    assert!(crate::config::validate::is_canonical_id(&dev.id));
    assert!(matches!(
        s.create_environment(&p.id, "dev", EnvironmentKind::Other),
        Err(ConfigError::Conflict("environment"))
    ));
    assert!(matches!(
        s.create_environment(&p.id, " ", EnvironmentKind::Other),
        Err(ConfigError::InvalidInput(_))
    ));
    assert!(matches!(
        s.create_environment(&p.id, &"x".repeat(101), EnvironmentKind::Other),
        Err(ConfigError::InvalidInput(_))
    ));
    assert!(matches!(
        s.create_environment(H, "a", EnvironmentKind::Other),
        Err(ConfigError::NotFound("project"))
    ));

    let renamed = s
        .update_environment(&p.id, &dev.id, "DEV", EnvironmentKind::Staging)
        .unwrap();
    assert_eq!(
        (renamed.name.as_str(), renamed.kind),
        ("DEV", EnvironmentKind::Staging)
    );
    let prod = s
        .create_environment(&p.id, "Prod", EnvironmentKind::Production)
        .unwrap();
    assert!(matches!(
        s.update_environment(&p.id, &prod.id, "dev", EnvironmentKind::Production),
        Err(ConfigError::Conflict("environment"))
    ));
    assert!(matches!(
        s.update_environment(&p.id, H, "x", EnvironmentKind::Production),
        Err(ConfigError::NotFound("environment"))
    ));

    for i in 2..MAX_ENVIRONMENTS {
        s.create_environment(&p.id, &format!("e{i}"), EnvironmentKind::Other)
            .unwrap();
    }
    assert!(matches!(
        s.create_environment(&p.id, "one more", EnvironmentKind::Other),
        Err(ConfigError::InvalidInput(_))
    ));
    assert!(matches!(
        s.duplicate_environment(&p.id, &dev.id, "one more", EnvironmentKind::Other),
        Err(ConfigError::InvalidInput(_))
    ));
}

#[test]
fn an_environment_of_another_project_is_not_found() {
    let (_dir, s) = store();
    let a = s.create_project("A").unwrap();
    let b = s.create_project("B").unwrap();
    let e = s
        .create_environment(&a.id, "Prod", EnvironmentKind::Production)
        .unwrap();
    let nf = |r: Result<(), ConfigError>| matches!(r, Err(ConfigError::NotFound("environment")));
    assert!(nf(s.set_active_environment(&b.id, Some(&e.id))));
    assert!(nf(s
        .update_environment(&b.id, &e.id, "x", EnvironmentKind::Other)
        .map(|_| ())));
    assert!(nf(s
        .duplicate_environment(&b.id, &e.id, "x", EnvironmentKind::Other)
        .map(|_| ())));
    assert!(nf(s.delete_environment(&b.id, &e.id).map(|_| ())));
    assert!(nf(s
        .set_variables(
            &VariableScope::Environment {
                project_id: b.id.clone(),
                environment_id: e.id.clone(),
            },
            &[plain("x", "y")],
        )
        .map(|_| ())));
    let cfg = s.snapshot().unwrap();
    assert_eq!(cfg.projects[1].active_environment_id, None);
    assert!(cfg.projects[0].environments[0].variables.is_empty());
}

#[test]
fn duplicate_copies_plain_values_and_secret_names() {
    let (_dir, s) = store();
    let p = s.create_project("P").unwrap();
    let dev = s
        .create_environment(&p.id, "Dev", EnvironmentKind::Development)
        .unwrap();
    let scope = VariableScope::Environment {
        project_id: p.id.clone(),
        environment_id: dev.id.clone(),
    };
    s.set_variables(&scope, &[plain("host", "dev"), secret("pw")])
        .unwrap();
    let copy = s
        .duplicate_environment(&p.id, &dev.id, "Dev copy", EnvironmentKind::Staging)
        .unwrap();
    assert_ne!(copy.id, dev.id);
    assert_eq!(copy.kind, EnvironmentKind::Staging);
    assert_eq!(copy.variables, vec![plain("host", "dev"), secret("pw")]);
    assert!(matches!(
        s.duplicate_environment(&p.id, &dev.id, "dev", EnvironmentKind::Other),
        Err(ConfigError::Conflict("environment"))
    ));
    assert_eq!(s.snapshot().unwrap().projects[0].environments.len(), 2);
}

#[test]
fn delete_clears_the_active_choice_and_lists_every_host_of_the_project() {
    let (_dir, s) = store();
    let p = s.create_project("P").unwrap();
    let other = s.create_project("O").unwrap();
    let e = s
        .create_environment(&p.id, "Prod", EnvironmentKind::Production)
        .unwrap();
    let keep = s
        .create_environment(&p.id, "Dev", EnvironmentKind::Development)
        .unwrap();
    let c = s.create_collection(Some(&p.id), None, "c").unwrap();
    let input = |name: &str| crate::config::HostInput {
        name: name.into(),
        hostname: "h".into(),
        port: "22".into(),
        username: "u".into(),
        auth: crate::config::model::AuthMethod::Agent,
        jump_host_id: None,
    };
    let root = s.create_host(Some(&p.id), None, &input("a")).unwrap();
    let deep = s
        .create_host(Some(&p.id), Some(&c.id), &input("b"))
        .unwrap();
    s.create_host(Some(&other.id), None, &input("c")).unwrap();
    s.create_host(None, None, &input("d")).unwrap();
    s.set_active_environment(&p.id, Some(&e.id)).unwrap();

    let (gone, hosts) = s.delete_environment(&p.id, &e.id).unwrap();
    assert_eq!(gone.id, e.id);
    let mut hosts = hosts;
    hosts.sort();
    let mut want = vec![root.id, deep.id];
    want.sort();
    assert_eq!(hosts, want);
    let cfg = s.snapshot().unwrap();
    assert_eq!(cfg.projects[0].active_environment_id, None);
    assert_eq!(cfg.projects[0].environments, vec![keep.clone()]);

    s.set_active_environment(&p.id, Some(&keep.id)).unwrap();
    s.delete_environment(&p.id, &e.id).unwrap_err();
    let cfg = s.snapshot().unwrap();
    assert_eq!(
        cfg.projects[0].active_environment_id.as_deref(),
        Some(keep.id.as_str())
    );
}

#[test]
fn unchanged_updates_write_nothing() {
    let (dir, s) = store();
    let p = s.create_project("P").unwrap();
    let e = s
        .create_environment(&p.id, "Prod", EnvironmentKind::Production)
        .unwrap();
    s.set_active_environment(&p.id, Some(&e.id)).unwrap();
    let path = dir.path().join(FILE_NAME);
    fs::write(&path, fs::read(&path).unwrap()).unwrap();
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    let bytes = fs::read(&path).unwrap();
    s.set_active_environment(&p.id, Some(&e.id)).unwrap();
    s.update_environment(&p.id, &e.id, "Prod", EnvironmentKind::Production)
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
}

#[test]
fn deleting_the_project_returns_its_environments() {
    let (_dir, s) = store();
    let p = s.create_project("P").unwrap();
    let e = s
        .create_environment(&p.id, "Prod", EnvironmentKind::Production)
        .unwrap();
    let (gone, _) = s.delete_project(&p.id).unwrap();
    assert_eq!(gone.environments, vec![e]);
}
