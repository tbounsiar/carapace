use std::sync::Arc;

use secrecy::SecretString;

use super::*;
use crate::config::model::AuthMethod;
use crate::config::{Variable, VariableKind, VariableScope};
use crate::ssh::test_server::isolated_manager;

struct World {
    _dir: tempfile::TempDir,
    store: ConfigStore,
    project: String,
    host: String,
}

fn set(store: &ConfigStore, scope: VariableScope, vars: &[(&str, &str)]) {
    let list: Vec<_> = vars
        .iter()
        .map(|(n, v)| Variable {
            name: (*n).into(),
            kind: if v.is_empty() {
                VariableKind::Secret
            } else {
                VariableKind::Plain
            },
            value: (!v.is_empty()).then(|| (*v).to_owned()),
        })
        .collect();
    store.set_variables(&scope, &list).unwrap();
}

fn input(auth: AuthMethod) -> HostInput {
    HostInput {
        name: "web".into(),
        hostname: "${host}".into(),
        port: "${port}".into(),
        username: "${user}".into(),
        auth,
        jump_host_id: None,
    }
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let p = store.create_project("p").unwrap().id;
    let host = store
        .create_host(Some(&p), None, &input(AuthMethod::Agent))
        .unwrap()
        .id;
    set(&store, VariableScope::Global, &[("user", "carapace")]);
    set(
        &store,
        VariableScope::Project {
            project_id: p.clone(),
        },
        &[("host", "127.0.0.1"), ("port", "2223"), ("pw", "")],
    );
    World {
        _dir: dir,
        store,
        project: p,
        host,
    }
}

fn draft(project: Option<&str>, host: Option<&str>) -> Draft {
    Draft {
        host: input(AuthMethod::Agent),
        project_id: project.map(str::to_owned),
        host_id: host.map(str::to_owned),
        environment_id: None,
    }
}

fn quiet() -> Emit {
    Arc::new(|_| {})
}

async fn fail(
    w: &World,
    ssh: &SshManager,
    d: &Draft,
    test_id: &str,
    credential: Option<Credential>,
) -> CommandError {
    run(&w.store, ssh, d, test_id, quiet(), credential)
        .await
        .unwrap_err()
}

#[test]
fn the_target_is_the_draft_resolved_in_its_scope() {
    let w = world();
    let t = target(&w.store, &draft(Some(&w.project), None)).unwrap();
    assert_eq!(
        (t.hostname.as_str(), t.port, t.username.as_str()),
        ("127.0.0.1", 2223, "carapace")
    );
    assert_eq!(t.saved, None);
    let edited = target(&w.store, &draft(Some(&w.project), Some(&w.host))).unwrap();
    assert!(edited.saved.is_some());
}

#[tokio::test]
async fn validates_before_any_network() {
    let w = world();
    let dir = tempfile::tempdir().unwrap();
    let ssh = isolated_manager(dir.path());
    let p = Some(w.project.as_str());
    for id in ["", "  ", &"x".repeat(129)] {
        let e = fail(&w, &ssh, &draft(p, None), id, None).await;
        assert_eq!(e.code, "invalid_input");
    }
    let e = fail(&w, &ssh, &draft(Some(""), None), "t", None).await;
    assert_eq!(e.code, "invalid_input");
    let e = fail(&w, &ssh, &draft(p, Some("")), "t", None).await;
    assert_eq!(e.code, "invalid_input");
    let empty = Some(Credential {
        secret: SecretString::from(""),
        remember: true,
    });
    let e = fail(&w, &ssh, &draft(p, None), "t", empty).await;
    assert_eq!(e.code, "invalid_input");
    let e = fail(&w, &ssh, &draft(None, Some(&w.host)), "t", None).await;
    assert_eq!(e.code, "invalid_input");
    let e = fail(&w, &ssh, &draft(None, None), "t", None).await;
    assert_eq!(e.code, "missing_variables");
    assert!(ssh.list().await.is_empty());
}

#[tokio::test]
async fn an_unreachable_host_maps_like_connect() {
    let w = world();
    let dir = tempfile::tempdir().unwrap();
    let ssh = isolated_manager(dir.path());
    set(
        &w.store,
        VariableScope::Project {
            project_id: w.project.clone(),
        },
        &[("host", "127.0.0.1"), ("port", "1")],
    );
    let d = draft(Some(&w.project), Some(&w.host));
    let e = fail(&w, &ssh, &d, &"t".repeat(128), None).await;
    assert_eq!(e.code, "network");
}

#[test]
fn test_ids_are_bounded() {
    assert_eq!(check_test_id("").unwrap_err().code, "invalid_input");
    let long = check_test_id(&"x".repeat(129)).unwrap_err();
    assert_eq!(
        (long.code, long.message.as_str()),
        ("invalid_input", "testId is longer than 128 characters")
    );
    assert!(check_test_id(&"x".repeat(128)).is_ok());
    let dir = tempfile::tempdir().unwrap();
    let ssh = isolated_manager(dir.path());
    assert_eq!(cancel(&ssh, " ").unwrap_err().code, "invalid_input");
    assert!(cancel(&ssh, "unknown").is_ok());
}

#[tokio::test]
async fn duplicate_and_busy_map_to_their_codes() {
    let w = world();
    let dir = tempfile::tempdir().unwrap();
    let ssh = isolated_manager(dir.path());
    let held: Vec<_> = (0..4)
        .map(|i| ssh.start_test(&format!("t{i}")).unwrap())
        .collect();
    let home = draft(None, None);
    assert_eq!(
        fail(&w, &ssh, &home, "t0", None).await.code,
        "invalid_input"
    );
    let busy = fail(&w, &ssh, &home, "t9", None).await;
    assert_eq!(
        (busy.code, busy.message.as_str()),
        ("busy", "too many connection tests are running")
    );
    drop(held);
    assert_eq!(
        fail(&w, &ssh, &home, "t9", None).await.code,
        "missing_variables"
    );
}
