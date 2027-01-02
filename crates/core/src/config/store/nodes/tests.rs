use std::fs;

use super::super::FILE_NAME;
use super::*;

fn store() -> (tempfile::TempDir, ConfigStore) {
    let dir = tempfile::tempdir().unwrap();
    let s = ConfigStore::new(dir.path().to_path_buf());
    (dir, s)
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

fn invalid<T: std::fmt::Debug>(r: Result<T, ConfigError>) {
    assert!(matches!(r, Err(ConfigError::InvalidInput(_))), "{r:?}");
}

fn not_found<T: std::fmt::Debug>(r: Result<T, ConfigError>, what: &str) {
    match r {
        Err(e @ ConfigError::NotFound(_)) => assert_eq!(e.to_string(), format!("{what} not found")),
        other => panic!("{other:?}"),
    }
}

fn conflict<T: std::fmt::Debug>(r: Result<T, ConfigError>) {
    assert!(matches!(r, Err(ConfigError::Conflict(_))), "{r:?}");
}

fn name_taken<T: std::fmt::Debug>(r: Result<T, ConfigError>, message: &str) {
    match r {
        Err(ConfigError::NameTaken(m)) => assert_eq!(m.message, message),
        other => panic!("{other:?}"),
    }
}

fn raw(d: &tempfile::TempDir) -> Vec<u8> {
    fs::read(d.path().join(FILE_NAME)).unwrap()
}

/// Payments (dev, prod) with Backend > Api, and Home with Tools.
struct World {
    d: tempfile::TempDir,
    s: ConfigStore,
    pay: String,
    backend: String,
    api: String,
    tools: String,
}

fn world() -> World {
    let (d, s) = store();
    let pay = s.create_project("Payments").unwrap().id;
    let backend = s.create_collection(Some(&pay), None, "Backend").unwrap().id;
    let api = s
        .create_collection(Some(&pay), Some(&backend), "Api")
        .unwrap()
        .id;
    let tools = s.create_collection(None, None, "Tools").unwrap().id;
    World {
        d,
        s,
        pay,
        backend,
        api,
        tools,
    }
}

fn host(w: &World, project: Option<&str>, parent: Option<&str>, name: &str) -> String {
    w.s.create_host(project, parent, &input(name)).unwrap().id
}

#[test]
fn collections_live_in_home_projects_and_collections() {
    let w = world();
    let cfg = w.s.snapshot().unwrap();
    let api = cfg.node(&w.api).unwrap();
    assert_eq!(api.project_id(), Some(w.pay.as_str()));
    assert_eq!(api.parent_id(), Some(w.backend.as_str()));
    let tools = cfg.node(&w.tools).unwrap();
    assert_eq!((tools.project_id(), tools.parent_id()), (None, None));
    let json: serde_json::Value = serde_json::from_slice(&raw(&w.d)).unwrap();
    let tools = json["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == w.tools)
        .unwrap();
    assert_eq!(
        *tools,
        serde_json::json!({"kind":"collection","id":w.tools,"name":"Tools","projectId":null,"parentId":null})
    );
}

#[test]
fn collection_names_are_unique_among_siblings_only() {
    let w = world();
    conflict(w.s.create_collection(Some(&w.pay), None, "BACKEND"));
    conflict(w.s.create_collection(Some(&w.pay), Some(&w.backend), " api "));
    assert!(w.s.create_collection(None, None, "Backend").is_ok());
    assert!(
        w.s.create_collection(Some(&w.pay), Some(&w.api), "Backend")
            .is_ok()
    );
    host(&w, Some(&w.pay), None, "Shared");
    assert!(w.s.create_collection(Some(&w.pay), None, "Shared").is_ok());
    invalid(w.s.create_collection(None, None, " "));
    invalid(w.s.create_collection(None, None, &"a".repeat(101)));
}

#[test]
fn collection_location_is_checked() {
    let w = world();
    not_found(w.s.create_collection(Some("nope"), None, "x"), "project");
    not_found(w.s.create_collection(None, Some("nope"), "x"), "collection");
    let h = host(&w, None, None, "web");
    invalid(w.s.create_collection(None, Some(&h), "x"));
    invalid(w.s.create_collection(None, Some(&w.backend), "x"));
    invalid(w.s.create_collection(Some(&w.pay), Some(&w.tools), "x"));
    invalid(w.s.create_host(None, Some(&w.backend), &input("x")));
    invalid(w.s.create_host(None, Some(&h), &input("x")));
    not_found(
        w.s.create_host(None, Some("nope"), &input("x")),
        "collection",
    );
}

#[test]
fn collections_nest_32_deep_at_most() {
    let (_d, s) = store();
    let mut parent: Option<String> = None;
    for i in 0..MAX_DEPTH {
        parent = Some(
            s.create_collection(None, parent.as_deref(), &format!("c{i}"))
                .unwrap()
                .id,
        );
    }
    invalid(s.create_collection(None, parent.as_deref(), "deep"));
    assert!(s.create_host(None, parent.as_deref(), &input("h")).is_ok());

    // A two-level subtree fits under level 30 (c29) but not under level 31 (c30).
    let top = s.create_collection(None, None, "top").unwrap().id;
    s.create_collection(None, Some(&top), "child").unwrap();
    let level = |name: &str| {
        let cfg = s.snapshot().unwrap();
        cfg.nodes
            .iter()
            .find(|n| n.name() == name)
            .unwrap()
            .id()
            .to_string()
    };
    invalid(s.plan_move(&top, None, Some(&level("c30"))));
    assert!(s.move_node(&top, None, Some(&level("c29")), |_| {}).is_ok());
}

#[test]
fn node_count_is_limited() {
    let (d, s) = store();
    let nodes: Vec<serde_json::Value> = (0..MAX_NODES)
        .map(|i| {
            serde_json::json!({"kind":"collection","id":uuid::Uuid::new_v4().to_string(),
                "name":format!("c{i}"),"projectId":null,"parentId":null})
        })
        .collect();
    fs::write(
        d.path().join(FILE_NAME),
        serde_json::to_vec(&serde_json::json!({"version":3,"nodes":nodes})).unwrap(),
    )
    .unwrap();
    invalid(s.create_collection(None, None, "one more"));
    invalid(s.create_host(None, None, &input("one more")));
}

#[test]
fn host_names_are_unique_among_siblings_only() {
    let w = world();
    host(&w, Some(&w.pay), Some(&w.api), "ui");
    conflict(w.s.create_host(Some(&w.pay), Some(&w.api), &input("UI")));
    host(&w, Some(&w.pay), None, "UI");
    host(&w, Some(&w.pay), Some(&w.backend), "ui");
    conflict(w.s.create_host(Some(&w.pay), None, &input("Ui")));
    host(&w, Some(&w.pay), None, "Backend");
    let home = host(&w, None, Some(&w.tools), "ui");
    host(&w, None, None, "Ui");
    let other = host(&w, None, Some(&w.tools), "db");
    conflict(w.s.update_host(&other, &input("UI")));
    let root_db = host(&w, None, None, "db");
    assert_eq!(w.s.update_host(&root_db, &input("DB")).unwrap().name, "DB");
    let same = w.s.update_host(&home, &input("UI")).unwrap();
    assert_eq!(same.name, "UI");
    assert_eq!(same.parent_id.as_deref(), Some(w.tools.as_str()));
    assert!(same.project_id.is_none());
    not_found(w.s.update_host("nope", &input("x")), "host");
    not_found(w.s.update_host(&w.tools, &input("x")), "host");
}

#[test]
fn rename_collection_rules() {
    let w = world();
    let before = raw(&w.d);
    let same = w.s.rename_collection(&w.backend, " Backend ").unwrap();
    assert_eq!(same.name, "Backend");
    assert_eq!(raw(&w.d), before, "same name rewrites nothing");
    w.s.create_collection(Some(&w.pay), None, "Frontend")
        .unwrap();
    conflict(w.s.rename_collection(&w.backend, "frontend"));
    assert_eq!(
        w.s.rename_collection(&w.backend, "BACKEND").unwrap().name,
        "BACKEND"
    );
    let h = host(&w, None, None, "web");
    not_found(w.s.rename_collection(&h, "x"), "collection");
    not_found(w.s.rename_collection("nope", "x"), "collection");
    invalid(w.s.rename_collection(&w.backend, ""));
}

#[test]
fn delete_collection_is_recursive() {
    let w = world();
    let h1 = host(&w, Some(&w.pay), Some(&w.backend), "a");
    let h2 = host(&w, Some(&w.pay), Some(&w.api), "b");
    let kept = host(&w, Some(&w.pay), None, "c");
    let removed = w.s.delete_collection(&w.backend).unwrap();
    let mut cids: Vec<_> = removed.collections.iter().map(|c| c.id.clone()).collect();
    cids.sort();
    let mut expected = vec![w.backend.clone(), w.api.clone()];
    expected.sort();
    assert_eq!(cids, expected);
    let mut hids: Vec<_> = removed.hosts.iter().map(|h| h.id.clone()).collect();
    hids.sort();
    let mut expected = vec![h1, h2];
    expected.sort();
    assert_eq!(hids, expected);
    let cfg = w.s.snapshot().unwrap();
    let left: Vec<_> = cfg.nodes.iter().map(|n| n.id().to_string()).collect();
    assert_eq!(left, vec![w.tools.clone(), kept]);
    not_found(w.s.delete_collection(&w.backend), "collection");
}

#[test]
fn host_and_project_deletes_report_what_left() {
    let w = world();
    let nested = host(&w, Some(&w.pay), Some(&w.api), "a");
    let root = host(&w, Some(&w.pay), None, "b");
    let home = host(&w, None, Some(&w.tools), "c");
    assert_eq!(w.s.delete_host(&home).unwrap().id, home);
    not_found(w.s.delete_host(&home), "host");
    not_found(w.s.delete_host(&w.tools), "host");
    assert_eq!(w.s.delete_host(&root).unwrap().id, root);
    let (p, hosts) = w.s.delete_project(&w.pay).unwrap();
    assert_eq!(p.id, w.pay);
    assert_eq!(
        hosts.iter().map(|h| h.id.clone()).collect::<Vec<_>>(),
        vec![nested]
    );
    let cfg = w.s.snapshot().unwrap();
    assert_eq!(cfg.nodes.len(), 1);
    assert_eq!(cfg.nodes[0].id(), w.tools);
}

#[test]
fn move_within_a_scope() {
    let w = world();
    let h = host(&w, Some(&w.pay), None, "ui");
    let m =
        w.s.move_node(&h, Some(&w.pay), Some(&w.api), |_| {})
            .unwrap();
    assert!(!m.scope_changed);
    assert_eq!(m.nodes.len(), 1);
    assert_eq!(m.nodes[0].parent_id(), Some(w.api.as_str()));
    assert_eq!(
        w.s.snapshot()
            .unwrap()
            .host(&h)
            .unwrap()
            .parent_id
            .as_deref(),
        Some(w.api.as_str())
    );

    let before = raw(&w.d);
    let mut called = false;
    let same =
        w.s.move_node(&h, Some(&w.pay), Some(&w.api), |_| called = true)
            .unwrap();
    assert!(!called && !same.scope_changed);
    assert_eq!(raw(&w.d), before);

    let m = w.s.move_node(&w.api, Some(&w.pay), None, |_| {}).unwrap();
    assert_eq!(m.nodes.len(), 2);
    assert_eq!(m.nodes[0].id(), w.api);
    assert_eq!(m.nodes[1].id(), h);
    assert_eq!(m.nodes[1].parent_id(), Some(w.api.as_str()));
}

#[test]
fn move_rejects_cycles_and_bad_targets() {
    let w = world();
    let h = host(&w, Some(&w.pay), None, "ui");
    for target in [&w.backend, &w.api] {
        let r = w.s.plan_move(&w.backend, Some(&w.pay), Some(target));
        invalid(r);
    }
    invalid(w.s.plan_move(&w.backend, Some(&w.pay), Some(&h)));
    invalid(w.s.plan_move(&h, None, Some(&w.backend)));
    invalid(w.s.plan_move(&h, Some(&w.pay), Some(&w.tools)));
    not_found(w.s.plan_move("nope", None, None), "node");
    not_found(w.s.plan_move(&h, Some("nope"), None), "project");
    not_found(w.s.plan_move(&h, None, Some("nope")), "collection");
}

#[test]
fn move_conflicts_name_the_item_and_the_target() {
    let w = world();
    host(&w, Some(&w.pay), Some(&w.api), "ui");
    host(&w, Some(&w.pay), None, "UI");
    let home_ui = host(&w, None, Some(&w.tools), "UI");
    name_taken(
        w.s.plan_move(&home_ui, Some(&w.pay), None),
        "a host named \"UI\" already exists in Payments",
    );
    name_taken(
        w.s.plan_move(&home_ui, Some(&w.pay), Some(&w.api)),
        "a host named \"UI\" already exists in Api",
    );
    let pay_db = host(&w, Some(&w.pay), None, "db");
    host(&w, None, None, "DB");
    name_taken(
        w.s.plan_move(&pay_db, None, None),
        "a host named \"db\" already exists in Home",
    );
    host(&w, None, Some(&w.tools), "db");
    name_taken(
        w.s.plan_move(&pay_db, None, Some(&w.tools)),
        "a host named \"db\" already exists in Tools",
    );
    let other =
        w.s.create_collection(Some(&w.pay), Some(&w.api), "Tools")
            .unwrap();
    name_taken(
        w.s.plan_move(&other.id, None, None),
        "a collection named \"Tools\" already exists in Home",
    );
    w.s.create_collection(Some(&w.pay), Some(&w.backend), "tools")
        .unwrap();
    name_taken(
        w.s.plan_move(&other.id, Some(&w.pay), Some(&w.backend)),
        "a collection named \"Tools\" already exists in Backend",
    );
}

#[test]
fn cross_scope_move_takes_the_subtree() {
    let w = world();
    let a = host(&w, Some(&w.pay), Some(&w.backend), "a");
    let b = host(&w, Some(&w.pay), Some(&w.api), "b");
    let before = raw(&w.d);
    let planned = w.s.plan_move(&w.backend, None, Some(&w.tools)).unwrap();
    assert_eq!(raw(&w.d), before, "planning writes nothing");
    let mut seen = None;
    let m =
        w.s.move_node(&w.backend, None, Some(&w.tools), |m| seen = Some(m.clone()))
            .unwrap();
    assert_eq!(seen.as_ref(), Some(&m));
    assert_eq!(planned, m);
    assert!(m.scope_changed);
    let mut ids = m.host_ids();
    ids.sort();
    let mut expected = vec![a.clone(), b.clone()];
    expected.sort();
    assert_eq!(ids, expected);
    let cfg = w.s.snapshot().unwrap();
    for id in [&w.backend, &w.api, &a, &b] {
        assert_eq!(cfg.node(id).unwrap().project_id(), None, "{id}");
    }
    assert_eq!(
        cfg.node(&w.backend).unwrap().parent_id(),
        Some(w.tools.as_str())
    );
    assert_eq!(
        cfg.node(&w.api).unwrap().parent_id(),
        Some(w.backend.as_str())
    );
    assert_eq!(
        cfg.host(&b).unwrap().parent_id.as_deref(),
        Some(w.api.as_str())
    );

    let back = w.s.move_node(&a, Some(&w.pay), None, |_| {}).unwrap();
    assert!(back.scope_changed);
}

#[test]
fn moves_check_host_names_among_the_new_siblings_only() {
    let w = world();
    host(&w, Some(&w.pay), Some(&w.api), "web");
    let h = host(&w, Some(&w.pay), None, "WEB");
    let m =
        w.s.move_node(&h, Some(&w.pay), Some(&w.backend), |_| {})
            .unwrap();
    assert_eq!(m.nodes[0].parent_id(), Some(w.backend.as_str()));
    name_taken(
        w.s.plan_move(&h, Some(&w.pay), Some(&w.api)),
        "a host named \"WEB\" already exists in Api",
    );
    host(&w, None, None, "web");
    host(&w, None, Some(&w.tools), "Web");
    let moved = w.s.move_node(&w.backend, None, Some(&w.tools), |_| {});
    assert_eq!(moved.unwrap().host_ids().len(), 2);
    let cfg = w.s.snapshot().unwrap();
    assert_eq!(
        cfg.host(&h).unwrap().parent_id.as_deref(),
        Some(w.backend.as_str())
    );
    assert!(cfg.host(&h).unwrap().project_id.is_none());
}

#[test]
fn failed_move_does_not_call_back_or_write() {
    let w = world();
    let before = raw(&w.d);
    let mut called = false;
    invalid(w.s.move_node(&w.backend, Some(&w.pay), Some(&w.api), |_| called = true));
    assert!(!called);
    assert_eq!(raw(&w.d), before);
}

#[test]
fn move_conflicts_carry_keys_and_params() {
    let w = world();
    host(&w, Some(&w.pay), None, "ui");
    let home_ui = host(&w, None, Some(&w.tools), "UI");
    let Err(ConfigError::NameTaken(t)) = w.s.plan_move(&home_ui, Some(&w.pay), None) else {
        panic!("conflict expected");
    };
    assert_eq!(t.key, Some("errors.config.hostTakenIn"));
    assert_eq!(t.params["name"], "UI");
    assert_eq!(t.params["target"], "Payments");
    host(&w, None, None, "ui");
    let Err(ConfigError::NameTaken(t)) = w.s.plan_move(&home_ui, None, None) else {
        panic!("conflict expected");
    };
    assert_eq!(t.key, Some("errors.config.hostTakenInHome"));
    assert!(!t.params.contains_key("target"));
    let other =
        w.s.create_collection(Some(&w.pay), Some(&w.api), "Tools")
            .unwrap();
    let Err(ConfigError::NameTaken(t)) = w.s.plan_move(&other.id, None, None) else {
        panic!("conflict expected");
    };
    assert_eq!(t.key, Some("errors.config.collectionTakenInHome"));
    assert_eq!(t.params["name"], "Tools");
    assert!(!t.params.contains_key("target"));
}

fn request(w: &World, project: Option<&str>, parent: Option<&str>, name: &str) -> String {
    w.s.create_request(project, parent, name, None).unwrap().id
}

#[test]
fn requests_live_next_to_hosts_with_their_own_names() {
    let w = world();
    let r =
        w.s.create_request(Some(&w.pay), Some(&w.api), " Get users ", None)
            .unwrap();
    assert_eq!(r.name, "Get users");
    assert_eq!(r.definition, RequestDefinition::default());
    host(&w, Some(&w.pay), Some(&w.api), "Get users");
    w.s.create_collection(Some(&w.pay), Some(&w.api), "Get users")
        .unwrap();
    conflict(w.s.create_request(Some(&w.pay), Some(&w.api), "GET USERS", None));
    request(&w, Some(&w.pay), Some(&w.backend), "Get users");
    request(&w, None, None, "Get users");
    not_found(w.s.create_request(Some("nope"), None, "x", None), "project");
    invalid(w.s.create_request(Some(&w.pay), Some(&r.id), "x", None));
    invalid(w.s.create_host(Some(&w.pay), Some(&r.id), &input("x")));
    invalid(w.s.create_collection(Some(&w.pay), Some(&r.id), "x"));
    let saved = w.s.snapshot().unwrap();
    let back: ConfigFile = serde_json::from_slice(&raw(&w.d)).unwrap();
    assert_eq!(back.request(&r.id), saved.request(&r.id));
    let json: serde_json::Value = serde_json::from_slice(&raw(&w.d)).unwrap();
    let node = json["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == r.id.as_str())
        .unwrap();
    assert_eq!(node["kind"], "request");
    assert_eq!(node["method"], "GET");
    assert_eq!(node["body"]["kind"], "none");
    assert_eq!(node["settings"]["timeoutSecs"], 30);
}

#[test]
fn request_updates_renames_duplicates_and_deletes() {
    let w = world();
    let id = request(&w, Some(&w.pay), None, "a");
    let mut d = RequestDefinition {
        via_host_id: None,
        url: "https://${host}/v1".into(),
        ..RequestDefinition::default()
    };
    d.auth = crate::config::model::RequestAuth::Bearer {
        token: Some("${token}".into()),
    };
    assert_eq!(w.s.update_request(&id, &d).unwrap().definition, d);
    let before = raw(&w.d);
    w.s.update_request(&id, &d).unwrap();
    assert_eq!(raw(&w.d), before, "an unchanged definition is not written");

    d.auth = crate::config::model::RequestAuth::Bearer {
        token: Some("Bearer ${token}".into()),
    };
    invalid(w.s.update_request(&id, &d));
    d.auth = crate::config::model::RequestAuth::None;
    d.settings.timeout_secs = 0;
    invalid(w.s.update_request(&id, &d));
    d.settings.timeout_secs = 301;
    invalid(w.s.update_request(&id, &d));
    d.settings.timeout_secs = 30;
    d.url = "x".repeat(8193);
    invalid(w.s.update_request(&id, &d));
    not_found(
        w.s.update_request(&w.api, &RequestDefinition::default()),
        "request",
    );

    request(&w, Some(&w.pay), None, "b");
    conflict(w.s.rename_request(&id, "B"));
    assert_eq!(w.s.rename_request(&id, "c").unwrap().name, "c");
    let copy = w.s.duplicate_request(&id, "c copy").unwrap();
    assert_ne!(copy.id, id);
    assert_eq!(copy.parent_id, None);
    assert_eq!(copy.project_id.as_deref(), Some(w.pay.as_str()));
    assert_eq!(
        copy.definition.url, "https://${host}/v1",
        "the saved definition is copied"
    );
    conflict(w.s.duplicate_request(&id, "b"));

    assert_eq!(w.s.delete_request(&id).unwrap().id, id);
    not_found(w.s.delete_request(&id), "request");
    not_found(w.s.delete_request(&w.api), "request");
}

#[test]
fn requests_go_with_their_collection_and_project_and_move_freely() {
    let w = world();
    let inner = request(&w, Some(&w.pay), Some(&w.api), "r");
    let top = request(&w, Some(&w.pay), None, "r");
    let home = request(&w, None, Some(&w.tools), "r");
    name_taken(
        w.s.move_node(&inner, Some(&w.pay), None, |_| {}),
        "a request named \"r\" already exists in Payments",
    );
    let m = w.s.move_node(&inner, None, None, |_| {}).unwrap();
    assert!(m.scope_changed);
    w.s.move_node(&inner, Some(&w.pay), Some(&w.api), |_| {})
        .unwrap();

    let removed = w.s.delete_collection(&w.backend).unwrap();
    assert_eq!(
        removed
            .requests
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>(),
        vec![inner]
    );
    w.s.delete_project(&w.pay).unwrap();
    let cfg = w.s.snapshot().unwrap();
    assert!(cfg.request(&top).is_none());
    assert!(cfg.request(&home).is_some());
}

#[test]
fn a_save_past_the_read_cap_is_refused_and_writes_nothing() {
    use crate::config::model::{RequestBody, RequestDefinition};
    let (d, s) = store();
    let big = RequestDefinition {
        via_host_id: None,
        body: RequestBody::Raw {
            text: "x".repeat(1_000_000),
            content_type: String::new(),
        },
        ..RequestDefinition::default()
    };
    for i in 0..8 {
        s.create_request(None, None, &format!("r{i}"), Some(&big))
            .unwrap();
    }
    let before = raw(&d);
    match s.create_request(None, None, "r8", Some(&big)) {
        Err(ConfigError::InvalidInput(t)) => {
            assert_eq!(t.key, Some("errors.config.fileTooLarge"));
            assert_eq!(t.params["max"], "8 MiB");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(raw(&d), before);
    assert_eq!(s.snapshot().unwrap().nodes.len(), 8);
}

#[test]
fn a_request_is_sent_through_a_host_of_its_own_scope_only() {
    let (_d, s) = store();
    let p = s.create_project("Api").unwrap().id;
    let web = s.create_host(Some(&p), None, &input("web")).unwrap().id;
    let home = s.create_host(None, None, &input("home")).unwrap().id;
    let through = |host: &str| RequestDefinition {
        via_host_id: Some(host.into()),
        ..RequestDefinition::default()
    };

    let r = s
        .create_request(Some(&p), None, "r", Some(&through(&web)))
        .unwrap();
    assert_eq!(r.definition.via_host_id.as_deref(), Some(web.as_str()));
    let raw = fs::read_to_string(_d.path().join(FILE_NAME)).unwrap();
    assert!(raw.contains("\"viaHostId\""));

    assert!(matches!(
        s.create_request(Some(&p), None, "r2", Some(&through(&home))),
        Err(ConfigError::InvalidInput(_))
    ));
    assert!(matches!(
        s.update_request(&r.id, &through(&home)),
        Err(ConfigError::InvalidInput(_))
    ));
    assert!(matches!(
        s.update_request(&r.id, &through("00000000-0000-4000-8000-00000000dead")),
        Err(ConfigError::NotFound("host"))
    ));
    assert!(matches!(
        s.update_request(&r.id, &through("  ")),
        Err(ConfigError::InvalidInput(_))
    ));

    // A host deleted since does not block saving the request's other edits.
    s.delete_host(&web).unwrap();
    let mut edited = through(&web);
    edited.url = "https://example.com/".into();
    s.update_request(&r.id, &edited).unwrap();

    let direct = s
        .update_request(&r.id, &RequestDefinition::default())
        .unwrap();
    assert_eq!(direct.definition.via_host_id, None);
    let raw = fs::read_to_string(_d.path().join(FILE_NAME)).unwrap();
    assert!(!raw.contains("viaHostId"));
}

fn through(name: &str, jump: &str) -> HostInput {
    HostInput {
        jump_host_id: Some(jump.into()),
        ..input(name)
    }
}

fn refused<T: std::fmt::Debug>(r: Result<T, ConfigError>, key: &str) {
    match r {
        Err(ConfigError::InvalidInput(t)) => assert_eq!(t.key, Some(key)),
        other => panic!("{other:?}"),
    }
}

fn version(d: &tempfile::TempDir) -> u64 {
    let v: serde_json::Value = serde_json::from_slice(&raw(d)).unwrap();
    v["version"].as_u64().unwrap()
}

#[test]
fn a_jump_host_is_checked_when_it_is_saved() {
    let w = world();
    let bastion =
        w.s.create_host(Some(&w.pay), None, &input("bastion"))
            .unwrap();
    let home = w.s.create_host(None, None, &input("home")).unwrap();
    let db =
        w.s.create_host(Some(&w.pay), None, &through("db", &bastion.id))
            .unwrap();
    assert_eq!(db.jump_host_id.as_deref(), Some(bastion.id.as_str()));

    let create = |jump: &str| w.s.create_host(Some(&w.pay), None, &through("x", jump));
    refused(create(&home.id), "errors.config.jumpHostScope");
    refused(create("gone"), "errors.config.jumpHostScope");
    refused(create(""), "errors.config.jumpHostScope");
    let update = |id: &str, name: &str, jump: &str| w.s.update_host(id, &through(name, jump));
    refused(
        update(&bastion.id, "bastion", &db.id),
        "errors.config.jumpHostLoop",
    );
    refused(update(&db.id, "db", &db.id), "errors.config.jumpHostLoop");
    let direct = w.s.update_host(&db.id, &input("db")).unwrap();
    assert_eq!(direct.jump_host_id, None);
}

#[test]
fn a_fifth_jump_host_is_refused() {
    let w = world();
    let mut last = w.s.create_host(None, None, &input("h0")).unwrap().id;
    for i in 1..=4 {
        last =
            w.s.create_host(None, None, &through(&format!("h{i}"), &last))
                .unwrap()
                .id;
    }
    refused(
        w.s.create_host(None, None, &through("h5", &last)),
        "errors.config.jumpHostTooLong",
    );
}

#[test]
fn a_host_whose_jump_host_is_gone_keeps_the_reference_and_its_other_edits() {
    let w = world();
    let gw = w.s.create_host(None, None, &input("gw")).unwrap();
    let db = w.s.create_host(None, None, &through("db", &gw.id)).unwrap();
    w.s.delete_host(&gw.id).unwrap();
    let renamed = w.s.update_host(&db.id, &through("db2", &gw.id)).unwrap();
    assert_eq!(renamed.jump_host_id.as_deref(), Some(gw.id.as_str()));
    // Moving apart and back repairs the link: the id is kept.
    let gw = w.s.create_host(None, None, &input("gw")).unwrap();
    w.s.update_host(&db.id, &through("db2", &gw.id)).unwrap();
    w.s.move_node(&gw.id, Some(&w.pay), None, |_| {}).unwrap();
    let cfg = w.s.snapshot().unwrap();
    assert_eq!(cfg.host(&db.id).unwrap().jump_host_id, Some(gw.id.clone()));
}

#[test]
fn only_a_file_with_a_jump_host_has_the_version_older_builds_refuse() {
    let w = world();
    let gw = w.s.create_host(None, None, &input("gw")).unwrap();
    assert_eq!(version(&w.d), 5);
    let db = w.s.create_host(None, None, &through("db", &gw.id)).unwrap();
    assert_eq!(version(&w.d), 6);
    assert_eq!(
        w.s.snapshot().unwrap().host(&db.id).unwrap().jump_host_id,
        Some(gw.id)
    );
    w.s.update_host(&db.id, &input("db")).unwrap();
    assert_eq!(version(&w.d), 5);
    assert!(!String::from_utf8(raw(&w.d)).unwrap().contains("jumpHostId"));
}

#[test]
fn a_looping_file_loads() {
    let w = world();
    let a = w.s.create_host(None, None, &input("a")).unwrap();
    let b = w.s.create_host(None, None, &through("b", &a.id)).unwrap();
    let mut v: serde_json::Value = serde_json::from_slice(&raw(&w.d)).unwrap();
    for n in v["nodes"].as_array_mut().unwrap() {
        if n["id"] == a.id.as_str() {
            n["jumpHostId"] = b.id.as_str().into();
        }
    }
    fs::write(w.d.path().join(FILE_NAME), v.to_string()).unwrap();
    let cfg = w.s.snapshot().unwrap();
    let route = crate::config::jump::Routes::of(&cfg).jumps(cfg.host(&b.id).unwrap());
    assert!(matches!(
        route,
        Err(crate::config::jump::RouteError::Loop { .. })
    ));
}

#[test]
fn a_new_authentication_keeps_every_other_field_as_saved_now() {
    let (_d, s) = store();
    let jump = s.create_host(None, None, &input("bastion")).unwrap().id;
    let id = s.create_host(None, None, &input("web")).unwrap().id;
    let mut edited = input("web-2");
    edited.hostname = "10.0.0.9".into();
    edited.jump_host_id = Some(jump);
    let before = s.update_host(&id, &edited).unwrap();
    let auth = AuthMethod::Key {
        key_path: "~/.ssh/new".into(),
        passphrase: None,
    };
    let after = s.set_host_auth(&id, auth.clone()).unwrap();
    assert_eq!(after, Host { auth, ..before });
    let blank = AuthMethod::Key {
        key_path: " ".into(),
        passphrase: None,
    };
    invalid(s.set_host_auth(&id, blank));
    not_found(s.set_host_auth("gone", AuthMethod::Agent), "host");
}

#[test]
fn only_a_file_with_an_api_key_has_the_version_older_builds_refuse() {
    use crate::config::model::{ApiKeyPlace, RequestAuth};
    let w = world();
    let gw = w.s.create_host(None, None, &input("gw")).unwrap();
    w.s.create_host(None, None, &through("db", &gw.id)).unwrap();
    let r = w.s.create_request(None, None, "r", None).unwrap();
    assert_eq!(version(&w.d), 6);
    let keyed = RequestDefinition {
        auth: RequestAuth::ApiKey {
            place: ApiKeyPlace::Query,
            name: "api_key".into(),
            value: Some("${token}".into()),
        },
        ..RequestDefinition::default()
    };
    w.s.update_request(&r.id, &keyed).unwrap();
    assert_eq!(version(&w.d), 7);
    let again = ConfigStore::new(w.d.path().to_path_buf());
    let cfg = again.snapshot().unwrap();
    assert_eq!(cfg.request(&r.id).unwrap().definition, keyed);
    w.s.update_request(&r.id, &RequestDefinition::default())
        .unwrap();
    assert_eq!(version(&w.d), 6);
}

#[test]
fn an_api_key_value_is_one_secret_reference() {
    use crate::config::model::{ApiKeyPlace, RequestAuth};
    let (_d, s) = store();
    let r = s.create_request(None, None, "r", None).unwrap();
    let with = |name: &str, value: &str| RequestDefinition {
        auth: RequestAuth::ApiKey {
            place: ApiKeyPlace::Header,
            name: name.into(),
            value: Some(value.into()),
        },
        ..RequestDefinition::default()
    };
    s.update_request(&r.id, &with("X-${env}", "${token}"))
        .unwrap();
    assert!(s.update_request(&r.id, &with("X", "typed-key")).is_err());
    assert!(s.update_request(&r.id, &with("X-${", "${token}")).is_err());
}

fn command(name: &str, text: &str) -> CommandInput {
    CommandInput {
        name: name.into(),
        text: text.into(),
        description: None,
    }
}

#[test]
fn commands_have_their_own_names_and_go_with_their_collection_and_project() {
    let w = world();
    let (pay, backend) = (Some(w.pay.as_str()), Some(w.backend.as_str()));
    host(&w, pay, backend, "logs");
    request(&w, pay, backend, "logs");
    let c = w.s.create_command(pay, backend, &command("logs", "x"));
    let c = c.unwrap();
    conflict(w.s.create_command(pay, backend, &command("LOGS", "y")));
    let d =
        w.s.create_command(pay, backend, &command("disk", "df"))
            .unwrap();
    conflict(w.s.update_command(&d.id, &command("Logs", "df")));
    conflict(w.s.duplicate_command(&d.id, "logs"));
    not_found(w.s.update_command(&w.api, &command("a", "b")), "command");
    invalid(w.s.create_command(pay, Some(&c.id), &command("a", "b")));

    w.s.create_command(None, None, &command("disk", "df"))
        .unwrap();
    match w.s.move_node(&d.id, None, None, |_| panic!("refused")) {
        Err(ConfigError::NameTaken(t)) => {
            assert_eq!(t.key, Some("errors.config.commandTakenInHome"));
        }
        other => panic!("{other:?}"),
    }
    name_taken(
        {
            w.s.create_command(pay, None, &command("logs", "x"))
                .unwrap();
            w.s.move_node(&c.id, pay, None, |_| ())
        },
        "a command named \"logs\" already exists in Payments",
    );
    let moved = w.s.move_node(&d.id, None, Some(&w.tools), |_| ()).unwrap();
    assert!(moved.scope_changed);

    let removed = w.s.delete_collection(&w.backend).unwrap();
    assert_eq!(removed.commands, vec![c]);
    w.s.delete_project(&w.pay).unwrap();
    let left = w.s.snapshot().unwrap();
    assert_eq!(left.nodes.iter().filter_map(Node::as_command).count(), 2);
}

#[test]
fn only_a_file_with_a_command_has_the_version_older_builds_refuse() {
    let w = world();
    assert_eq!(version(&w.d), 5);
    let gw = w.s.create_host(None, None, &input("gw")).unwrap();
    w.s.create_host(None, None, &through("db", &gw.id)).unwrap();
    assert_eq!(version(&w.d), 6);
    let a = w.s.create_command(None, None, &command("a", "x")).unwrap();
    let b = w.s.create_command(None, None, &command("b", "x")).unwrap();
    assert_eq!(version(&w.d), 8);
    assert!(
        !String::from_utf8(raw(&w.d))
            .unwrap()
            .contains("description")
    );
    w.s.delete_command(&a.id).unwrap();
    assert_eq!(version(&w.d), 8);
    w.s.delete_command(&b.id).unwrap();
    assert_eq!(version(&w.d), 6);
}

#[test]
fn saving_a_command_unchanged_does_not_rewrite_the_file() {
    let w = world();
    let c = w.s.create_command(None, None, &command("a", "x")).unwrap();
    let file = w.d.path().join(FILE_NAME);
    let compact: serde_json::Value = serde_json::from_slice(&raw(&w.d)).unwrap();
    fs::write(&file, compact.to_string()).unwrap();
    w.s.update_command(&c.id, &command(" a ", "x\n")).unwrap();
    assert_eq!(raw(&w.d), compact.to_string().into_bytes());
}
