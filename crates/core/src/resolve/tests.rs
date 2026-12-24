use super::*;
use crate::config::model::AuthMethod;
use crate::config::{Variable, VariableKind, VariableScope};

struct World {
    _dir: tempfile::TempDir,
    store: ConfigStore,
    project: String,
}

fn input(name: &str, hostname: &str, jump: Option<&str>) -> HostInput {
    HostInput {
        name: name.into(),
        hostname: hostname.into(),
        port: "22".into(),
        username: "me".into(),
        auth: AuthMethod::Password { password: None },
        jump_host_id: jump.map(str::to_owned),
    }
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        let project = store.create_project("p").unwrap().id;
        Self {
            _dir: dir,
            store,
            project,
        }
    }

    fn host(&self, name: &str, hostname: &str, jump: Option<&str>) -> String {
        self.store
            .create_host(Some(&self.project), None, &input(name, hostname, jump))
            .unwrap()
            .id
    }

    fn edit(&self, id: &str, name: &str, hostname: &str, jump: Option<&str>) {
        self.store
            .update_host(id, &input(name, hostname, jump))
            .unwrap();
    }

    fn set(&self, name: &str, value: &str) {
        self.store
            .set_variables(
                &VariableScope::Project {
                    project_id: self.project.clone(),
                },
                &[Variable {
                    name: name.into(),
                    kind: VariableKind::Plain,
                    value: Some(value.into()),
                }],
            )
            .unwrap();
    }
}

#[test]
fn a_route_resolves_each_hop_with_the_ones_before_it() {
    let w = World::new();
    w.set("gw", "gw.internal");
    let bastion = w.host("bastion", "bastion.example", None);
    let gw = w.host("app-gw", "${gw}", Some(&bastion));
    let db = w.host("db-1", "10.0.0.5", Some(&gw));
    let legs = route(&w.store, &db, None).unwrap();
    let names: Vec<_> = legs.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["bastion", "app-gw", "db-1"]);
    assert!(legs[0].target.route.is_empty());
    let hops: Vec<_> = legs[2]
        .target
        .route
        .iter()
        .map(|h| (h.connection_id.as_str(), h.hostname.as_str()))
        .collect();
    assert_eq!(
        hops,
        [
            (bastion.as_str(), "bastion.example"),
            (gw.as_str(), "gw.internal")
        ]
    );
    assert_eq!(legs[1].target.route, legs[2].target.route[..1]);
    assert_eq!(legs[0].target, target(&w.store, &bastion, None).unwrap());
    assert_eq!(legs[2].target, target(&w.store, &db, None).unwrap());
    let saved: Vec<_> = legs.iter().map(|l| l.target.saved.clone()).collect();
    assert_ne!(saved[0], saved[1]);
    assert_ne!(saved[1], saved[2]);
}

#[test]
fn an_edited_route_makes_a_target_stale_and_a_renamed_hop_does_not() {
    let w = World::new();
    let bastion = w.host("bastion", "bastion.example", None);
    let db = w.host("db-1", "10.0.0.5", Some(&bastion));
    let before = target(&w.store, &db, None).unwrap();
    w.edit(&bastion, "renamed", "bastion.example", None);
    assert_eq!(target(&w.store, &db, None).unwrap(), before);
    w.edit(&bastion, "renamed", "other.example", None);
    assert_ne!(target(&w.store, &db, None).unwrap(), before);
    w.edit(&bastion, "renamed", "bastion.example", None);
    w.edit(&db, "db-1", "10.0.0.5", None);
    assert_ne!(target(&w.store, &db, None).unwrap(), before);
}

#[test]
fn a_missing_variable_names_the_hop_that_uses_it() {
    let w = World::new();
    let bastion = w.host("bastion", "${nowhere}", None);
    let db = w.host("db-1", "10.0.0.5", Some(&bastion));
    let e = route(&w.store, &db, None).unwrap_err();
    assert_eq!(e.error.code, "missing_variables");
    assert_eq!(
        e.hop,
        Some(Place {
            name: "bastion".into(),
            n: 1,
            total: 2
        })
    );
    assert_eq!(route(&w.store, &bastion, None).unwrap_err().hop, None);
}

#[test]
fn a_deleted_jump_host_refuses_the_connect() {
    let w = World::new();
    let bastion = w.host("bastion", "b", None);
    let gw = w.host("gw", "g", Some(&bastion));
    let db = w.host("db-1", "10.0.0.5", Some(&gw));
    w.store.delete_host(&bastion).unwrap();
    for id in [&gw, &db] {
        let e = target(&w.store, id, None).unwrap_err();
        assert_eq!(e.code, "jump_missing");
        assert_eq!(
            e.message,
            "Not connected: the jump host of gw is missing. Edit gw to choose another."
        );
    }
}

#[test]
fn looping_and_too_long_files_load_and_refuse_to_connect() {
    let w = World::new();
    let ids: Vec<String> = (0..6)
        .map(|i| w.host(&format!("h{i}"), "h", None))
        .collect();
    let link = |jumps: &dyn Fn(usize) -> Option<String>| {
        let path = w._dir.path().join("data.json");
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        json["version"] = 6.into();
        for node in json["nodes"].as_array_mut().unwrap() {
            let i = ids
                .iter()
                .position(|id| node["id"].as_str() == Some(id))
                .unwrap();
            node["jumpHostId"] = jumps(i).into();
        }
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        ConfigStore::new(w._dir.path().to_path_buf())
    };
    let looping = link(&|i| (i < 2).then(|| ids[1 - i].clone()));
    let e = target(&looping, &ids[0], None).unwrap_err();
    assert_eq!(e.code, "jump_loop");
    assert_eq!(
        e.message,
        "Not connected: the route of h0 loops through h0."
    );
    assert!(target(&looping, &ids[2], None).is_ok());
    let long = link(&|i| i.checked_sub(1).map(|j| ids[j].clone()));
    assert_eq!(
        target(&long, &ids[5], None).unwrap_err().code,
        "jump_too_long"
    );
    assert_eq!(target(&long, &ids[4], None).unwrap().route.len(), 4);
}

#[test]
fn a_draft_uses_the_jump_host_of_the_form() {
    let w = World::new();
    let p = Some(w.project.as_str());
    let bastion = w.host("bastion", "b", None);
    let db = w.host("db-1", "10.0.0.5", None);
    let typed = input("db-1", "10.0.0.5", Some(&bastion));
    for id in [None, Some(db.as_str())] {
        let legs = draft_route(&w.store, &typed, p, id, None).unwrap();
        assert_eq!(legs.len(), 2);
        assert_eq!(legs[1].target.route[0].host_id, bastion);
        assert!(legs[0].target.saved.is_some());
        assert_eq!(legs[1].target.saved.is_some(), id.is_some());
    }
    let itself = input("db-1", "10.0.0.5", Some(&db));
    let e = draft_route(&w.store, &itself, p, Some(&db), None).unwrap_err();
    assert_eq!(e.error.code, "jump_loop");
    let gone = input("new", "10.0.0.5", Some("gone"));
    let e = draft_route(&w.store, &gone, p, None, None).unwrap_err();
    assert_eq!(e.error.code, "jump_missing");
    assert!(e.error.message.contains("Edit new to"));
}
