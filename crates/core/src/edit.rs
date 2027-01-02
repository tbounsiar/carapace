//! Edits of projects, collections, hosts, variables and environments with their side effects:
//! keychain cleanup, closing the connections of removed or moved hosts, forgetting their
//! external edits. Shared by the Tauri commands and the native app.

use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use crate::analytics::{Analytics, Auth, Count, Event, Scope};
use crate::config::model::AuthMethod;
use crate::config::{
    ConfigFile, ConfigStore, Environment, EnvironmentKind, HostInput, Moved, Node, Project,
    Variable, VariableKind, VariableScope,
};
use crate::error::CommandError;
use crate::external::ExternalEdits;
use crate::keychain::{check_secret, environment_ids, forget_saved, forget_variables, secret_keys};
use crate::resolve::required;
use crate::secrets::{SavedKey, SecretError, SecretKind, SecretStore, VarKey, fits_keychain};
use crate::ssh::{ConnectionInfo, SshManager};

type Res<T> = Result<T, CommandError>;

/// `value` is null for a secret; `hasValue` tells whether the keychain holds one.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VariableView {
    pub name: String,
    pub kind: VariableKind,
    pub value: Option<String>,
    pub has_value: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentView {
    pub id: String,
    pub name: String,
    pub kind: EnvironmentKind,
    pub variables: Vec<VariableView>,
}

/// `environments` in file order; `activeEnvironmentId` is null for no environment.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectView {
    pub id: String,
    pub name: String,
    pub variables: Vec<VariableView>,
    pub environments: Vec<EnvironmentView>,
    pub active_environment_id: Option<String>,
}

/// `nodes` serialize as `CollectionView` / `HostView`, discriminated by `kind`; they hold no
/// secret value (auth fields are null or a `${name}` reference).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    pub variables: Vec<VariableView>,
    pub projects: Vec<ProjectView>,
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletedNodes {
    pub collection_ids: Vec<String>,
    pub host_ids: Vec<String>,
    pub request_ids: Vec<String>,
    pub command_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveResult {
    pub nodes: Vec<Node>,
    pub scope_changed: bool,
}

/// `secretValue` sets a secret's value; null or absent keeps the stored one (by exact name).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VariableInput {
    pub name: String,
    pub kind: VariableKind,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub secret_value: Option<SecretString>,
}

fn views(
    secrets: &SecretStore,
    variables: &[Variable],
    key: impl Fn(&str) -> Result<VarKey, SecretError>,
) -> Vec<VariableView> {
    variables
        .iter()
        .map(|v| {
            let has_value = match v.kind {
                VariableKind::Plain => true,
                VariableKind::Secret => key(&v.name)
                    .and_then(|k| secrets.has_var(&k))
                    .unwrap_or_else(|_| {
                        log::warn!("could not check a secret variable in the keychain");
                        false
                    }),
            };
            VariableView {
                name: v.name.clone(),
                kind: v.kind,
                value: v.value.clone(),
                has_value,
            }
        })
        .collect()
}

pub fn environment_view(secrets: &SecretStore, e: &Environment) -> EnvironmentView {
    EnvironmentView {
        id: e.id.clone(),
        name: e.name.clone(),
        kind: e.kind,
        variables: views(secrets, &e.variables, |n| VarKey::environment(&e.id, n)),
    }
}

pub fn project_view(secrets: &SecretStore, p: &Project) -> ProjectView {
    ProjectView {
        id: p.id.clone(),
        name: p.name.clone(),
        variables: views(secrets, &p.variables, |n| VarKey::project(&p.id, n)),
        environments: p
            .environments
            .iter()
            .map(|e| environment_view(secrets, e))
            .collect(),
        active_environment_id: p.active_environment_id.clone(),
    }
}

pub fn config_view(store: &ConfigStore, secrets: &SecretStore) -> Res<ConfigView> {
    let cfg = store.snapshot()?;
    Ok(ConfigView {
        variables: views(secrets, &cfg.variables, VarKey::global),
        projects: cfg
            .projects
            .iter()
            .map(|p| project_view(secrets, p))
            .collect(),
        nodes: cfg.nodes,
    })
}

/// A nullable id argument: null is fine, an empty string is not.
pub fn optional<'a>(name: &str, value: &'a Option<String>) -> Res<Option<&'a str>> {
    match value.as_deref() {
        Some(v) => required(name, v).map(|()| Some(v)),
        None => Ok(None),
    }
}

/// The stored value of secret variable `name` in `scope`, so the editor can show it on demand.
pub fn secret_variable(
    secrets: &SecretStore,
    scope: &VariableScope,
    name: &str,
) -> Res<Option<SecretString>> {
    Ok(secrets.get_var(&scope_key(scope, name)?)?)
}

fn scope_key(scope: &VariableScope, name: &str) -> Result<VarKey, SecretError> {
    match scope {
        VariableScope::Global => VarKey::global(name),
        VariableScope::Project { project_id } => VarKey::project(project_id, name),
        VariableScope::Environment { environment_id, .. } => {
            VarKey::environment(environment_id, name)
        }
    }
}

fn scope_id(scope: &VariableScope) -> &str {
    match scope {
        VariableScope::Global => "global",
        VariableScope::Project { project_id } => project_id,
        VariableScope::Environment { environment_id, .. } => environment_id,
    }
}

fn is_secret_named(list: &[Variable], name: &str) -> bool {
    list.iter()
        .any(|v| v.kind == VariableKind::Secret && v.name == name)
}

/// Saves the config first, then deletes the keychain values that no longer belong to a secret
/// of that name, then stores the new values. Deleting first matters where account names are
/// case-insensitive (Windows): a case-only rename would otherwise delete the value just set.
///
/// Refused with `conflict` when the scope no longer holds `expected`, the list the inputs were
/// made from: they replace it whole, so what was added meanwhile would be lost.
pub fn save_variables_over(
    store: &ConfigStore,
    secrets: &SecretStore,
    scope: &VariableScope,
    expected: &[Variable],
    inputs: Vec<VariableInput>,
) -> Res<Vec<VariableView>> {
    write_variables(store, secrets, scope, Some(expected), inputs)
}

#[cfg(test)]
pub(crate) fn save_variables(
    store: &ConfigStore,
    secrets: &SecretStore,
    scope: &VariableScope,
    inputs: Vec<VariableInput>,
) -> Res<Vec<VariableView>> {
    write_variables(store, secrets, scope, None, inputs)
}

fn write_variables(
    store: &ConfigStore,
    secrets: &SecretStore,
    scope: &VariableScope,
    expected: Option<&[Variable]>,
    inputs: Vec<VariableInput>,
) -> Res<Vec<VariableView>> {
    let mut values = Vec::new();
    let mut list = Vec::with_capacity(inputs.len());
    for input in inputs {
        // Names are quoted in the messages below, so they are checked first.
        if !crate::vars::is_valid_name(&input.name) {
            return Err(CommandError::new(
                "invalid_input",
                crate::config::validate::invalid_variable_name(),
            ));
        }
        match (input.kind, input.secret_value) {
            (VariableKind::Plain, Some(_)) => {
                return Err(CommandError::new(
                    "invalid_input",
                    crate::text!(
                        "errors.config.plainWithSecretValue",
                        "plain variable {name} cannot take a secret value",
                        name = input.name.as_str()
                    ),
                ));
            }
            (VariableKind::Secret, Some(value)) => {
                check_secret(&value)?;
                if !fits_keychain(&value) {
                    return Err(CommandError::new(
                        "invalid_input",
                        crate::text!(
                            "errors.config.secretValueTooLong",
                            "the value of {name} is too long for the system keychain",
                            name = input.name.as_str()
                        ),
                    ));
                }
                values.push((input.name.clone(), value));
            }
            _ => {}
        }
        list.push(Variable {
            name: input.name,
            kind: input.kind,
            value: input.value,
        });
    }
    let given_names: Vec<String> = values.iter().map(|(n, _)| n.clone()).collect();
    // Validated before saving, so a scope id that cannot hold keychain entries changes nothing.
    let keyed: Vec<(VarKey, SecretString)> = values
        .into_iter()
        .map(|(name, v)| scope_key(scope, &name).map(|k| (k, v)))
        .collect::<Result<_, _>>()?;
    let _lifecycle = secrets.lifecycle();
    let (old, new) = store.replace_variables(scope, expected, &list)?;

    let mut stale: Vec<VarKey> = Vec::new();
    for v in old.iter().chain(new.iter()) {
        let (was, is) = (
            is_secret_named(&old, &v.name),
            is_secret_named(&new, &v.name),
        );
        let given = given_names.contains(&v.name);
        // Removed, made plain or renamed; or a new secret without value whose account may
        // still hold a leftover from a failed cleanup.
        if (was || is)
            && !(was && is)
            && !given
            && let Ok(key) = scope_key(scope, &v.name)
            && !stale.contains(&key)
        {
            stale.push(key);
        }
    }
    forget_variables(secrets, scope_id(scope), &stale);
    for (key, value) in &keyed {
        secrets.set_var(key, value)?;
    }
    Ok(views(secrets, &new, |n| scope_key(scope, n)))
}

/// The config and keychain part of the delete; returns the removed host ids, whose connections
/// the caller closes once the locks are released.
pub fn remove_project(
    store: &ConfigStore,
    secrets: &SecretStore,
    project_id: &str,
) -> Res<Vec<String>> {
    required("projectId", project_id)?;
    let _lifecycle = secrets.lifecycle();
    let (p, hosts) = store.delete_project(project_id)?;
    forget_variables(
        secrets,
        &p.id,
        &secret_keys(&p.variables, |n| VarKey::project(&p.id, n).ok()),
    );
    for e in &p.environments {
        forget_environment_variables(secrets, e);
    }
    let envs: Vec<String> = p.environments.iter().map(|e| e.id.clone()).collect();
    for h in &hosts {
        forget_saved(secrets, &h.id, &envs);
    }
    Ok(hosts.into_iter().map(|h| h.id).collect())
}

fn forget_environment_variables(secrets: &SecretStore, e: &Environment) {
    forget_variables(
        secrets,
        &e.id,
        &secret_keys(&e.variables, |n| VarKey::environment(&e.id, n).ok()),
    );
}

/// The environments of the project `node_id` is in. Read under the caller's lifecycle lock,
/// which every store operation of the app takes too, so none can appear before the removal
/// or move of the node is saved.
fn node_environments(store: &ConfigStore, node_id: &str) -> Res<Vec<String>> {
    let config: ConfigFile = store.snapshot()?;
    let project = config.node(node_id).and_then(Node::project_id);
    Ok(environment_ids(&config, project))
}

pub fn remove_host(store: &ConfigStore, secrets: &SecretStore, host_id: &str) -> Res<Vec<String>> {
    required("hostId", host_id)?;
    let _lifecycle = secrets.lifecycle();
    let envs = node_environments(store, host_id)?;
    let h = store.delete_host(host_id)?;
    forget_saved(secrets, &h.id, &envs);
    Ok(vec![h.id])
}

pub fn remove_collection(
    store: &ConfigStore,
    secrets: &SecretStore,
    collection_id: &str,
) -> Res<DeletedNodes> {
    required("collectionId", collection_id)?;
    let _lifecycle = secrets.lifecycle();
    let envs = node_environments(store, collection_id)?;
    let removed = store.delete_collection(collection_id)?;
    for h in &removed.hosts {
        forget_saved(secrets, &h.id, &envs);
    }
    Ok(DeletedNodes {
        collection_ids: removed.collections.into_iter().map(|c| c.id).collect(),
        host_ids: removed.hosts.into_iter().map(|h| h.id).collect(),
        request_ids: removed.requests.into_iter().map(|r| r.id).collect(),
        command_ids: removed.commands.into_iter().map(|c| c.id).collect(),
    })
}

/// A host keeps its saved connection secret account across scopes, so a cross-scope move deletes
/// them before the file is written; the new scope's variables may resolve to another target.
fn relocate(
    store: &ConfigStore,
    secrets: &SecretStore,
    node_id: &str,
    project_id: Option<&str>,
    parent_id: Option<&str>,
) -> Res<Moved> {
    let _lifecycle = secrets.lifecycle();
    let envs = node_environments(store, node_id)?;
    Ok(store.move_node(node_id, project_id, parent_id, |m| {
        if m.scope_changed {
            for h in m.host_ids() {
                forget_saved(secrets, &h, &envs);
            }
        }
    })?)
}

/// Connections of the moved hosts are closed before the move (they were resolved with the old
/// scope's variables) and once more after it, for a connect that slipped in between.
pub async fn move_node_in(
    store: &ConfigStore,
    secrets: &SecretStore,
    ssh: &SshManager,
    node_id: &str,
    project_id: Option<&str>,
    parent_id: Option<&str>,
) -> Res<MoveResult> {
    required("nodeId", node_id)?;
    let plan = store.plan_move(node_id, project_id, parent_id)?;
    if plan.scope_changed {
        close_hosts(ssh, &plan.host_ids()).await;
    }
    let moved = relocate(store, secrets, node_id, project_id, parent_id)?;
    if moved.scope_changed {
        close_hosts(ssh, &moved.host_ids()).await;
    }
    Ok(MoveResult {
        nodes: moved.nodes,
        scope_changed: moved.scope_changed,
    })
}

pub fn auth_of(auth: &AuthMethod) -> Auth {
    match auth {
        AuthMethod::Password { .. } => Auth::Password,
        AuthMethod::Key { .. } => Auth::Key,
        AuthMethod::Agent => Auth::Agent,
    }
}

/// Closes every open connection to these hosts, whatever environment it was opened with.
pub async fn close_hosts(ssh: &SshManager, host_ids: &[String]) {
    if host_ids.is_empty() {
        return;
    }
    close_where(ssh, |c| host_ids.contains(&c.host_id)).await;
}

/// Closes every open connection made under this environment.
pub async fn close_environment(ssh: &SshManager, environment_id: &str) {
    close_where(ssh, |c| c.environment_id.as_deref() == Some(environment_id)).await;
}

async fn close_where(ssh: &SshManager, pick: impl Fn(&ConnectionInfo) -> bool) {
    for c in ssh.list().await {
        if pick(&c) && ssh.disconnect(&c.connection_id).await.is_err() {
            log::warn!("could not close connection {}", c.connection_id);
        }
    }
}

pub fn create_project(store: &ConfigStore, secrets: &SecretStore, name: &str) -> Res<ProjectView> {
    Ok(project_view(secrets, &store.create_project(name)?))
}

pub fn rename_project(
    store: &ConfigStore,
    secrets: &SecretStore,
    project_id: &str,
    name: &str,
) -> Res<ProjectView> {
    Ok(project_view(
        secrets,
        &store.rename_project(project_id, name)?,
    ))
}

/// `edits` is `None` where no external edit can be open.
pub async fn delete_project(
    store: &ConfigStore,
    secrets: &SecretStore,
    ssh: &SshManager,
    edits: Option<&ExternalEdits>,
    project_id: &str,
) -> Res<()> {
    let hosts = remove_project(store, secrets, project_id)?;
    close_hosts(ssh, &hosts).await;
    if let Some(edits) = edits {
        edits.forget_hosts(&hosts);
    }
    Ok(())
}

/// `analytics` is `None` where usage analytics are not wired.
pub fn set_variables_in(
    store: &ConfigStore,
    secrets: &SecretStore,
    analytics: Option<&Analytics>,
    scope: &VariableScope,
    expected: &[Variable],
    variables: Vec<VariableInput>,
) -> Res<Vec<VariableView>> {
    let saved = save_variables_over(store, secrets, scope, expected, variables)?;
    if let Some(analytics) = analytics {
        analytics.record(Event::VariablesSaved {
            // The catalogue has no environment scope.
            scope: match scope {
                VariableScope::Global => Scope::Global,
                VariableScope::Project { .. } | VariableScope::Environment { .. } => Scope::Project,
            },
            count: Count::of(saved.len()),
        });
    }
    Ok(saved)
}

/// A nullable id that is given must not be blank.
pub(crate) fn given<'a>(name: &str, value: Option<&'a str>) -> Res<Option<&'a str>> {
    match value {
        Some(v) => required(name, v).map(|()| Some(v)),
        None => Ok(None),
    }
}

pub fn create_collection(
    store: &ConfigStore,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    name: &str,
) -> Res<Node> {
    let project_id = given("projectId", project_id)?;
    let parent_id = given("parentId", parent_id)?;
    Ok(Node::Collection(
        store.create_collection(project_id, parent_id, name)?,
    ))
}

pub fn rename_collection(store: &ConfigStore, collection_id: &str, name: &str) -> Res<Node> {
    required("collectionId", collection_id)?;
    Ok(Node::Collection(
        store.rename_collection(collection_id, name)?,
    ))
}

pub async fn delete_collection(
    store: &ConfigStore,
    secrets: &SecretStore,
    ssh: &SshManager,
    edits: Option<&ExternalEdits>,
    collection_id: &str,
) -> Res<DeletedNodes> {
    let deleted = remove_collection(store, secrets, collection_id)?;
    close_hosts(ssh, &deleted.host_ids).await;
    if let Some(edits) = edits {
        edits.forget_hosts(&deleted.host_ids);
    }
    Ok(deleted)
}

/// `project_id` and `parent_id` `None` move the node to the top level of Home.
pub async fn move_node(
    store: &ConfigStore,
    secrets: &SecretStore,
    ssh: &SshManager,
    node_id: &str,
    project_id: Option<&str>,
    parent_id: Option<&str>,
) -> Res<MoveResult> {
    let project_id = given("projectId", project_id)?;
    let parent_id = given("parentId", parent_id)?;
    move_node_in(store, secrets, ssh, node_id, project_id, parent_id).await
}

pub fn create_host_in(
    store: &ConfigStore,
    analytics: Option<&Analytics>,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    host: &HostInput,
) -> Res<Node> {
    let project_id = given("projectId", project_id)?;
    let parent_id = given("parentId", parent_id)?;
    let created = store.create_host(project_id, parent_id, host)?;
    if let Some(analytics) = analytics {
        analytics.record(Event::HostCreated {
            auth: auth_of(&created.auth),
        });
    }
    Ok(Node::Host(created))
}

/// Saved connection secrets are bound to their resolved target, so an edit that changes the
/// endpoint or key path invalidates them without explicit cleanup.
pub fn update_host(
    store: &ConfigStore,
    secrets: &SecretStore,
    host_id: &str,
    host: &HostInput,
) -> Res<Node> {
    required("hostId", host_id)?;
    let _lifecycle = secrets.lifecycle();
    Ok(Node::Host(store.update_host(host_id, host)?))
}

/// [`update_host`] for the authentication alone: edits saved meanwhile are kept.
pub fn set_host_auth(
    store: &ConfigStore,
    secrets: &SecretStore,
    host_id: &str,
    auth: AuthMethod,
) -> Res<Node> {
    required("hostId", host_id)?;
    let _lifecycle = secrets.lifecycle();
    Ok(Node::Host(store.set_host_auth(host_id, auth)?))
}

pub async fn delete_host(
    store: &ConfigStore,
    secrets: &SecretStore,
    ssh: &SshManager,
    edits: Option<&ExternalEdits>,
    host_id: &str,
) -> Res<()> {
    let hosts = remove_host(store, secrets, host_id)?;
    close_hosts(ssh, &hosts).await;
    if let Some(edits) = edits {
        edits.forget_hosts(&hosts);
    }
    Ok(())
}

/// A new environment: its id is fresh, so the keychain holds no value for its secrets.
pub fn fresh_view(e: &Environment) -> EnvironmentView {
    EnvironmentView {
        id: e.id.clone(),
        name: e.name.clone(),
        kind: e.kind,
        variables: e
            .variables
            .iter()
            .map(|v| VariableView {
                name: v.name.clone(),
                kind: v.kind,
                value: v.value.clone(),
                has_value: v.kind == VariableKind::Plain,
            })
            .collect(),
    }
}

pub fn create_environment(
    store: &ConfigStore,
    project_id: &str,
    name: &str,
    kind: EnvironmentKind,
) -> Res<EnvironmentView> {
    required("projectId", project_id)?;
    Ok(fresh_view(
        &store.create_environment(project_id, name, kind)?,
    ))
}

pub fn update_environment(
    store: &ConfigStore,
    secrets: &SecretStore,
    project_id: &str,
    environment_id: &str,
    name: &str,
    kind: EnvironmentKind,
) -> Res<EnvironmentView> {
    required("projectId", project_id)?;
    required("environmentId", environment_id)?;
    let env = store.update_environment(project_id, environment_id, name, kind)?;
    Ok(environment_view(secrets, &env))
}

pub fn duplicate_environment(
    store: &ConfigStore,
    project_id: &str,
    environment_id: &str,
    name: &str,
    kind: EnvironmentKind,
) -> Res<EnvironmentView> {
    required("projectId", project_id)?;
    required("environmentId", environment_id)?;
    Ok(fresh_view(&store.duplicate_environment(
        project_id,
        environment_id,
        name,
        kind,
    )?))
}

/// The config and keychain part of the delete: the environment's secret values and the saved
/// connection secrets of every host of the project for it. Returns the environment id, whose
/// connections the caller closes once the locks are released.
pub fn remove_environment(
    store: &ConfigStore,
    secrets: &SecretStore,
    project_id: &str,
    environment_id: &str,
) -> Res<String> {
    required("projectId", project_id)?;
    required("environmentId", environment_id)?;
    let _lifecycle = secrets.lifecycle();
    let (env, hosts) = store.delete_environment(project_id, environment_id)?;
    forget_environment_variables(secrets, &env);
    for h in &hosts {
        forget_saved_for(secrets, h, &env.id);
    }
    Ok(env.id)
}

/// Best effort, logged by id only.
fn forget_saved_for(secrets: &SecretStore, host_id: &str, environment_id: &str) {
    let Ok(key) = SavedKey::of(host_id, Some(environment_id)) else {
        return;
    };
    for kind in SecretKind::ALL {
        if secrets.delete_saved(&key, kind).is_err() {
            log::warn!(
                "could not delete the saved {kind} of host {host_id} for environment {environment_id} from the keychain"
            );
        }
    }
}

pub async fn delete_environment(
    store: &ConfigStore,
    secrets: &SecretStore,
    ssh: &SshManager,
    edits: Option<&ExternalEdits>,
    project_id: &str,
    environment_id: &str,
) -> Res<()> {
    let env = remove_environment(store, secrets, project_id, environment_id)?;
    close_environment(ssh, &env).await;
    if let Some(edits) = edits {
        edits.forget_environment(&env);
    }
    Ok(())
}

/// `environment_id` `None` is "no environment". Open connections keep the environment they
/// were opened with.
pub fn set_active_environment(
    store: &ConfigStore,
    project_id: &str,
    environment_id: Option<&str>,
) -> Res<()> {
    required("projectId", project_id)?;
    let environment_id = given("environmentId", environment_id)?;
    Ok(store.set_active_environment(project_id, environment_id)?)
}

#[cfg(test)]
mod tests;
