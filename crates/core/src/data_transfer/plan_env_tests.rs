use std::cell::RefCell;

use super::*;
use crate::config::model::{Environment, EnvironmentKind};

fn env(n: u32, name: &str, kind: EnvironmentKind, vars: Vec<Variable>) -> Environment {
    Environment {
        id: id(n),
        name: name.into(),
        kind,
        variables: vars,
    }
}

fn with_envs(mut p: Project, envs: Vec<Environment>, active: Option<u32>) -> Project {
    p.environments = envs;
    p.active_environment_id = active.map(id);
    p
}

fn run_ctx(
    local: &ConfigFile,
    file: &DataFile,
    strategy: Strategy,
    has_value: &dyn Fn(&VarAccount) -> bool,
    connected: &Connections,
) -> Outcome {
    let keys = vec![KeyProbe::Missing; file.keys.len()];
    let ctx = Context {
        local,
        file,
        keys: &keys,
        connected,
        has_value,
    };
    let out = plan(&ctx, strategy);
    assert!(out.plan.blocking.is_empty(), "{:?}", out.plan.blocking);
    validate::structure(&out.result).unwrap();
    out
}

fn env_account(project: u32, env: &str, name: &str) -> VarAccount {
    VarAccount {
        project_id: Some(id(project)),
        environment_id: Some(env.to_owned()),
        name: name.into(),
    }
}

fn erow(
    project: &str,
    added: usize,
    updated: usize,
    unchanged: usize,
    removed: usize,
) -> EnvironmentRow {
    EnvironmentRow {
        project: project.into(),
        added,
        updated,
        unchanged,
        removed,
    }
}

/// Project P (10) with Prod (20: plain `h`, secret `pw`) and Dev (21: secret `dpw`), host `api`
/// (1) in P; `active` is the active environment.
fn here(active: Option<u32>) -> ConfigFile {
    let p = with_envs(
        project(10, "P", vec![]),
        vec![
            env(
                20,
                "Prod",
                EnvironmentKind::Production,
                vec![plain("h", "a"), secret("pw")],
            ),
            env(21, "Dev", EnvironmentKind::Development, vec![secret("dpw")]),
        ],
        active,
    );
    local(vec![], vec![p], vec![host(1, "api", Some(10), None)])
}

fn project_file(envs: Vec<Environment>) -> DataFile {
    let theirs = local(
        vec![],
        vec![with_envs(project(10, "P", vec![]), envs, None)],
        vec![host(1, "api", Some(10), None)],
    );
    file(
        FileScope::Project {
            project_id: id(10),
            include_shared: false,
        },
        &theirs,
        vec![],
    )
}

fn result_env<'a>(out: &'a Outcome, project: u32, name: &str) -> &'a Environment {
    out.result
        .project(&id(project))
        .unwrap()
        .environments
        .iter()
        .find(|e| e.name == name)
        .unwrap()
}

#[test]
fn merge_matches_environments_by_name_and_keeps_the_others() {
    let local = here(Some(20));
    let f = project_file(vec![
        env(
            30,
            "prod",
            EnvironmentKind::Staging,
            vec![plain("h", "b"), secret("pw"), plain("n", "x")],
        ),
        env(31, "QA", EnvironmentKind::Other, vec![]),
    ]);
    let out = run_ctx(&local, &f, Strategy::Merge, &|_| true, &Connections::new());
    let p = out.result.project(&id(10)).unwrap();
    assert_eq!(p.environments.len(), 3);
    assert_eq!(p.active_environment_id, Some(id(20)));
    let prod = result_env(&out, 10, "prod");
    assert_eq!(prod.id, id(20));
    assert_eq!(prod.kind, EnvironmentKind::Staging);
    assert_eq!(
        prod.variables,
        vec![plain("h", "b"), secret("pw"), plain("n", "x")]
    );
    assert_eq!(result_env(&out, 10, "Dev").id, id(21));
    let qa = result_env(&out, 10, "QA");
    assert!(
        ![id(30), id(31), id(20), id(21)].contains(&qa.id),
        "a new environment never takes an id from the file or from here"
    );
    assert_eq!(
        row(&out, ItemKind::Environment),
        r(ItemKind::Environment, 1, 1, 0, 0, 0, 0)
    );
    assert_eq!(out.plan.environments, vec![erow("P", 1, 1, 0, 0)]);
    let item = out
        .plan
        .items
        .iter()
        .find(|i| i.kind == ItemKind::Environment)
        .unwrap();
    assert_eq!(item.action, Action::Update);
    assert_eq!(item.location, vec!["P".to_string()]);
    let fields: Vec<Field> = item.changes.iter().map(|c| c.field).collect();
    assert_eq!(fields, vec![Field::Name, Field::Kind]);
    let var = out
        .plan
        .items
        .iter()
        .find(|i| i.kind == ItemKind::Variable && i.name == "h")
        .unwrap();
    assert_eq!(var.location, vec!["P".to_string(), "prod".to_string()]);
    assert!(out.keychain.variables.is_empty());
    assert!(out.plan.removed_environment_ids.is_empty());
}

#[test]
fn an_unchanged_environment_counts_as_unchanged() {
    let local = here(None);
    let f = file(
        FileScope::Project {
            project_id: id(10),
            include_shared: false,
        },
        &local,
        vec![],
    );
    let out = run_ctx(&local, &f, Strategy::Merge, &|_| true, &Connections::new());
    assert_eq!(out.plan.environments, vec![erow("P", 0, 0, 2, 0)]);
    assert!(
        !out.plan
            .items
            .iter()
            .any(|i| i.kind == ItemKind::Environment)
    );
    assert_eq!(out.result, local);
}

#[test]
fn replace_removes_the_environments_the_file_lacks_with_their_secrets() {
    let local = here(Some(21));
    let f = project_file(vec![env(
        30,
        "Prod",
        EnvironmentKind::Production,
        vec![plain("h", "a"), secret("pw")],
    )]);
    let connected: Connections = [(id(1), Some(id(21)))].into_iter().collect();
    let out = run_ctx(&local, &f, Strategy::Replace, &|_| true, &connected);
    let p = out.result.project(&id(10)).unwrap();
    assert_eq!(p.environments.len(), 1);
    assert_eq!(p.active_environment_id, None, "the active one was removed");
    assert_eq!(out.plan.removed_environment_ids, vec![id(21)]);
    assert_eq!(
        out.keychain.variables,
        vec![env_account(10, &id(21), "dpw")]
    );
    assert_eq!(out.keychain.saved_environments, vec![(id(1), id(21))]);
    assert_eq!(out.plan.secret_values_deleted, 1);
    assert_eq!(out.plan.saved_secret_hosts, 1);
    assert_eq!(out.plan.affected_connected_hosts, vec!["api".to_string()]);
    assert_eq!(out.plan.environments, vec![erow("P", 0, 0, 1, 1)]);
    assert!(
        out.plan
            .items
            .iter()
            .any(|i| i.kind == ItemKind::Environment
                && i.action == Action::Remove
                && i.name == "Dev")
    );

    let merged = run_ctx(&local, &f, Strategy::Merge, &|_| true, &connected);
    assert!(merged.plan.removed_environment_ids.is_empty());
    assert!(merged.plan.affected_connected_hosts.is_empty());
    assert_eq!(
        merged
            .result
            .project(&id(10))
            .unwrap()
            .active_environment_id,
        Some(id(21))
    );
}

#[test]
fn replace_all_removing_a_project_deletes_its_environment_secrets() {
    let local = here(Some(20));
    let f = file(FileScope::All, &ConfigFile::default(), vec![]);
    let out = run_ctx(
        &local,
        &f,
        Strategy::Replace,
        &|_| true,
        &Connections::new(),
    );
    assert!(out.result.projects.is_empty());
    let mut accounts = out.keychain.variables.clone();
    accounts.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(
        accounts,
        vec![
            env_account(10, &id(21), "dpw"),
            env_account(10, &id(20), "pw")
        ]
    );
    assert_eq!(out.keychain.saved_hosts, vec![id(1)]);
    assert!(
        out.keychain.saved_environments.is_empty(),
        "a removed host already forgets every environment"
    );
    assert_eq!(out.plan.removed_environment_ids, vec![id(20), id(21)]);
    assert_eq!(out.plan.environments, vec![erow("P", 0, 0, 0, 2)]);
    assert_eq!(out.plan.secret_values_deleted, 2);
}

#[test]
fn copied_and_new_projects_get_new_environment_ids_and_no_active_one() {
    let local = here(Some(20));
    let f = project_file(vec![env(
        20,
        "Prod",
        EnvironmentKind::Production,
        vec![secret("pw")],
    )]);
    let out = run_ctx(
        &local,
        &f,
        Strategy::Duplicate,
        &|_| true,
        &Connections::new(),
    );
    let copy = out.result.projects.iter().find(|p| p.id != id(10)).unwrap();
    assert_eq!(copy.active_environment_id, None);
    assert_eq!(copy.environments.len(), 1);
    assert_ne!(copy.environments[0].id, id(20));
    assert_eq!(out.plan.environments, vec![erow(&copy.name, 1, 0, 0, 0)]);
    assert_eq!(
        out.plan.needs_secret,
        vec![],
        "no host of the copy uses the secret"
    );

    let empty = ConfigFile::default();
    let out = run_ctx(&empty, &f, Strategy::Merge, &|_| true, &Connections::new());
    let p = out.result.project(&id(10)).unwrap();
    assert_eq!(p.active_environment_id, None);
    assert_ne!(p.environments[0].id, id(20));
    assert!(out.keychain.variables.is_empty(), "no leftover can exist");
}

#[test]
fn crafted_environment_ids_never_alias_another_environment() {
    let a = with_envs(
        project(10, "A", vec![]),
        vec![env(
            20,
            "Prod",
            EnvironmentKind::Production,
            vec![secret("pw")],
        )],
        Some(20),
    );
    let local = local(vec![], vec![a.clone(), project(11, "B", vec![])], vec![]);
    let raw = serde_json::json!({
        "format": "carapace-data",
        "version": 1,
        "scope": {"kind": "project", "projectId": id(11), "includeShared": false},
        "projects": [{
            "id": id(11), "name": "B", "activeEnvironmentId": id(20),
            "environments": [{"id": id(20), "name": "Prod", "kind": "production",
                              "variables": [{"name": "pw", "kind": "secret"}]}]
        }],
        "nodes": [{"kind": "host", "id": id(2), "name": "b1", "projectId": id(11),
                   "parentId": null, "hostname": "h", "port": "22", "username": "u",
                   "auth": {"kind": "password", "password": "${pw}"}}]
    });
    let f = format::parse(&serde_json::to_vec(&raw).unwrap()).unwrap();
    let asked: RefCell<Vec<VarAccount>> = RefCell::default();
    let has = |a: &VarAccount| {
        asked.borrow_mut().push(a.clone());
        true
    };
    for strategy in Strategy::ALL {
        let out = run_ctx(&local, &f, strategy, &has, &Connections::new());
        assert_eq!(out.result.project(&id(10)), Some(&a), "{strategy}");
        let b = out
            .result
            .projects
            .iter()
            .find(|p| p.name.starts_with('B') && !p.environments.is_empty())
            .unwrap();
        assert_eq!(b.active_environment_id, None);
        assert_ne!(b.environments[0].id, id(20));
        assert!(
            !out.keychain
                .variables
                .iter()
                .any(|v| v.environment_id == Some(id(20)))
        );
        assert!(out.plan.secrets_sent_to.is_empty());
        let scope = &out
            .plan
            .needs_secret
            .first()
            .unwrap_or_else(|| panic!("{strategy}: {:?}", out.plan))
            .scope;
        assert!(
            matches!(scope, SecretScope::Environment { environment_id, .. } if environment_id == &b.environments[0].id),
            "{scope:?}"
        );
    }
    assert!(
        !asked
            .borrow()
            .iter()
            .any(|v| v.environment_id == Some(id(20))),
        "the other project's account is never even looked up"
    );
}

fn redirect_case(envs: Vec<Environment>) -> ConfigFile {
    let p = with_envs(
        project(10, "P", vec![plain("h", "10.0.0.1"), secret("pw")]),
        envs,
        None,
    );
    let api = with_password(
        with_hostname(host(1, "api", Some(10), None), "${h}"),
        "${pw}",
    );
    local(vec![], vec![p], vec![api])
}

#[test]
fn an_imported_environment_that_sends_a_stored_secret_elsewhere_is_listed() {
    let here = redirect_case(vec![env(
        20,
        "Staging",
        EnvironmentKind::Staging,
        vec![plain("h", "10.0.0.2")],
    )]);
    let theirs = redirect_case(vec![
        env(
            30,
            "staging",
            EnvironmentKind::Staging,
            vec![plain("h", "10.9.9.8")],
        ),
        env(
            31,
            "Prod",
            EnvironmentKind::Production,
            vec![plain("h", "10.9.9.9")],
        ),
    ]);
    let f = file(FileScope::All, &theirs, vec![]);
    let out = run_ctx(&here, &f, Strategy::Merge, &|_| true, &Connections::new());
    let mut sent: Vec<(Option<String>, Option<String>, String)> = out
        .plan
        .secrets_sent_to
        .iter()
        .map(|s| {
            (
                s.environment.clone(),
                s.from.clone().map(|f| f.address),
                s.to.address.clone(),
            )
        })
        .collect();
    sent.sort();
    assert_eq!(
        sent,
        vec![
            (Some("Prod".to_string()), None, "u@10.9.9.9:22".to_string()),
            (
                Some("staging".to_string()),
                Some("u@10.0.0.2:22".to_string()),
                "u@10.9.9.8:22".to_string()
            ),
        ]
    );
    assert!(out.plan.secrets_sent_to.iter().all(|s| s.variable == "pw"));
    let item = out
        .plan
        .items
        .iter()
        .find(|i| i.kind == ItemKind::Variable && i.name == "h")
        .unwrap();
    assert_eq!(item.location, vec!["P".to_string(), "staging".to_string()]);
    assert_eq!(item.redirects, vec!["api".to_string()]);

    let none = run_ctx(&here, &f, Strategy::Merge, &|_| false, &Connections::new());
    assert!(
        none.plan.secrets_sent_to.is_empty(),
        "a secret with no value here goes nowhere"
    );
}

#[test]
fn environment_values_count_as_defined_and_environment_secrets_are_listed() {
    let here = ConfigFile::default();
    let p = with_envs(
        project(10, "P", vec![]),
        vec![env(
            20,
            "Prod",
            EnvironmentKind::Production,
            vec![plain("h", "10.0.0.1"), secret("pw")],
        )],
        None,
    );
    let api = with_password(
        with_hostname(host(1, "api", Some(10), None), "${h}"),
        "${pw}",
    );
    let theirs = local(vec![], vec![p], vec![api]);
    let out = run_ctx(
        &here,
        &file(FileScope::All, &theirs, vec![]),
        Strategy::Merge,
        &|_| true,
        &Connections::new(),
    );
    assert_eq!(out.plan.undefined_variables, vec![], "both live in Prod");
    let env_id = out.result.projects[0].environments[0].id.clone();
    assert_eq!(
        out.plan.needs_secret,
        vec![NeedsSecret {
            scope: SecretScope::Environment {
                project_id: id(10),
                project_name: "P".into(),
                environment_id: env_id,
                environment_name: "Prod".into(),
            },
            name: "pw".into(),
            host_count: 1,
            request_count: 0,
        }]
    );
    let json = serde_json::to_value(&out.plan.needs_secret[0].scope).unwrap();
    assert_eq!(json["kind"], "environment");
    assert_eq!(json["environmentName"], "Prod");
    assert_eq!(json["projectName"], "P");
}
