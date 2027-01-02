use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::export::references;
use super::format::{self, DataFile, FileEnvironment, FileProject, FileScope, FileVariable};
use super::jumps::{self, Links};
use crate::config::model::{
    AuthMethod, ConfigFile, Environment, EnvironmentKind, Host, KeyEntry, KeyOrigin, Node, Project,
    Request, RequestDefinition, Variable, VariableKind,
};
use crate::config::same_path;
use crate::config::validate::{
    self, MAX_DEPTH, MAX_ENVIRONMENTS, MAX_NODES, MAX_VARIABLES, same_name,
};
use crate::keys::KeyInfo;
use crate::text::{Localized, Text};
use crate::vars::{Layers, Level, request_references, resolve_host, resolve_request};

const MAX_ITEMS: usize = 500;
const MAX_NAME: usize = 100;
const MAX_KEY_NAME: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Merge,
    Replace,
    Duplicate,
}

impl Strategy {
    pub const ALL: [Strategy; 3] = [Strategy::Merge, Strategy::Replace, Strategy::Duplicate];
}

/// The English name of the strategy, for the fallback message; the interface gets the code.
impl std::fmt::Display for Strategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Strategy::Merge => "Merge",
            Strategy::Replace => "Replace",
            Strategy::Duplicate => "Keep both",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    Project,
    Environment,
    Collection,
    Host,
    Request,
    Command,
    Variable,
    Key,
}

impl ItemKind {
    const ALL: [ItemKind; 8] = [
        ItemKind::Project,
        ItemKind::Environment,
        ItemKind::Collection,
        ItemKind::Host,
        ItemKind::Request,
        ItemKind::Command,
        ItemKind::Variable,
        ItemKind::Key,
    ];

    fn of(n: &Node) -> Self {
        match n {
            Node::Collection(_) => Self::Collection,
            Node::Host(_) => Self::Host,
            Node::Request(_) => Self::Request,
            Node::Command(_) => Self::Command,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Update,
    Copy,
    Rename,
    Remove,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    SameId,
    SameName,
    #[allow(
        dead_code,
        reason = "part of the IPC contract; fresh ids are not listed"
    )]
    IdInUse,
    NameTaken,
    KeptSecret,
    BecomesSecret,
    VariableExists,
    KeyFileMissing,
    KeyFileMismatch,
    NotInFile,
    /// A new variable that changes where existing hosts connect.
    RedirectsHosts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Field {
    Name,
    Address,
    Location,
    Auth,
    Value,
    Kind,
    Method,
    Url,
    /// Query, headers, body, auth or settings of a request; `from` and `to` are empty.
    Definition,
    /// The text or the description of a saved command; `from` and `to` are empty.
    Command,
    /// The saved tunnels of a host; `from` and `to` are empty.
    Tunnels,
    /// The jump host of a host, as `ChangeValue::Jump`.
    #[serde(rename = "jumpHost")]
    JumpHost,
    /// The host a request is sent through, as `ChangeValue::Jump`.
    #[serde(rename = "viaHost")]
    ViaHost,
}

/// Plain data only: names, raw templates, plain values, kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub field: Field,
    pub from: ChangeValue,
    pub to: ChangeValue,
}

/// A string for every field but `auth`, which is the authentication as the host stores it,
/// `jumpHost` and `viaHost`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ChangeValue {
    Text(String),
    Auth(AuthView),
    Jump(JumpView),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum JumpView {
    /// A direct connection.
    None,
    /// The host named is not in the scope: connecting, or sending, is refused.
    Missing,
    Host {
        name: String,
    },
}

impl From<String> for ChangeValue {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}

impl PartialEq<&str> for ChangeValue {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Self::Text(s) if s == other)
    }
}

/// Same shape as a host's `auth`; secret fields are `${name}` references, never values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AuthView {
    Password {
        password: Option<String>,
    },
    Key {
        key_path: String,
        passphrase: Option<String>,
    },
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanItem {
    pub kind: ItemKind,
    pub action: Action,
    pub name: String,
    pub new_name: Option<String>,
    /// Scope first, then collections; empty for projects and keys. Environments: their
    /// project; variables of an environment: project then environment.
    pub location: Vec<String>,
    pub reason: Reason,
    pub changes: Vec<Change>,
    /// Keys only: the path as written in the file (`~/…` under the home directory).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Keys only: the algorithm the file announced (`key_file_mismatch`), or `outside_home`
    /// for a path that was not inspected (`key_file_missing`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Variables only: hosts whose address this variable change moves.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub redirects: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub kind: ItemKind,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub copied: usize,
    pub removed: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SecretScope {
    Global,
    Project {
        project_id: String,
        project_name: String,
    },
    /// Ids are those of the result: a new environment's id in a preview is not the one the
    /// apply creates.
    Environment {
        project_id: String,
        project_name: String,
        environment_id: String,
        environment_name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NeedsSecret {
    pub scope: SecretScope,
    pub name: String,
    pub host_count: usize,
    pub request_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Undefined {
    pub name: String,
    pub host_count: usize,
    pub request_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPlan {
    pub rows: Vec<Row>,
    pub items: Vec<PlanItem>,
    pub more_items: usize,
    pub removed_host_ids: Vec<String>,
    pub moved_host_ids: Vec<String>,
    pub affected_connected_hosts: Vec<String>,
    pub secret_values_deleted: usize,
    pub saved_secret_hosts: usize,
    pub needs_secret: Vec<NeedsSecret>,
    pub undefined_variables: Vec<Undefined>,
    /// Per project the file touches, in result order; projects without environments on either
    /// side are left out.
    pub environments: Vec<EnvironmentRow>,
    /// Environments that disappear (Replace), their projects' removed ones included: their
    /// connections are closed.
    pub removed_environment_ids: Vec<String>,
    /// Hosts that would send a secret with a value on this computer to a target it does not
    /// go to today (new host, new address, or another secret variable).
    pub secrets_sent_to: Vec<SecretSent>,
    /// Hosts that will not connect after the import because their jump host is not in their
    /// scope: those the file placed, and those here that lose it.
    pub missing_jump_hosts: Vec<MissingJumpHost>,
    /// Hosts here whose jump host changes, and requests whose host to send through does: all of
    /// them, `items` is cut.
    pub route_changes: Vec<RouteChange>,
    pub blocking: Vec<Text>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteChange {
    pub kind: SentBy,
    /// The item's name.
    pub host: String,
    pub location: Vec<String>,
    pub from: ChangeValue,
    pub to: ChangeValue,
}

impl RouteChange {
    pub fn makes_direct(&self) -> bool {
        self.to == ChangeValue::Jump(JumpView::None)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingJumpHost {
    pub host: String,
    pub location: Vec<String>,
}

/// Where a secret goes: `address` is `user@host:port` or an origin, `via` the jump hosts in
/// connect order (empty for a direct connection), the host a request is sent through included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Destination {
    pub address: String,
    pub via: Vec<Hop>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hop {
    pub id: String,
    pub name: String,
    pub address: String,
}

impl Destination {
    /// Same address through the same hosts at the same addresses, whatever their names.
    fn same_as(&self, other: &Self) -> bool {
        self.address == other.address
            && self.via.len() == other.via.len()
            && self
                .via
                .iter()
                .zip(&other.via)
                .all(|(a, b)| (&a.id, &a.address) == (&b.id, &b.address))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SentBy {
    Host,
    Request,
}

/// `from` / `to`: resolved `user@host:port` for a host, the origin `scheme://host[:port]` for
/// a request, plain values only; `from` is null for an item, or an environment of its project,
/// that does not exist here, or that did not resolve. `host` is the item's name.
/// `environment`: the environment name the connection is made under, null for none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretSent {
    pub kind: SentBy,
    pub host: String,
    pub location: Vec<String>,
    pub environment: Option<String>,
    pub variable: String,
    pub from: Option<Destination>,
    pub to: Destination,
}

/// Environment counts of one project; `project` is its name after the import (before it for
/// a removed project).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentRow {
    pub project: String,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Renamed {
    pub kind: ItemKind,
    pub from: String,
    pub to: String,
}

/// What the key file at a file entry's path turned out to be on this computer.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyProbe {
    /// Canonical path and the key read from it.
    Found(String, KeyInfo),
    Missing,
    Mismatch,
    /// Not inspected: outside the home directory and not a registered key path.
    Refused,
}

/// A secret variable account: `project_id: None` is global; with `environment_id` it is that
/// environment's account (`project_id` is then its project).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VarAccount {
    pub project_id: Option<String>,
    pub environment_id: Option<String>,
    pub name: String,
}

/// Open connections: (host id, environment id or none).
pub type Connections = HashSet<(String, Option<String>)>;

/// Keychain deletes the apply must make before writing; every one of them must succeed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeychainWork {
    pub variables: Vec<VarAccount>,
    /// Hosts removed or moved to another scope: their saved connection secrets go.
    pub saved_hosts: Vec<String>,
    /// (host id, environment id): hosts that stay, under an environment the import removes.
    pub saved_environments: Vec<(String, String)>,
}

pub struct Context<'a> {
    pub local: &'a ConfigFile,
    pub file: &'a DataFile,
    /// One per `file.keys` entry, in order.
    pub keys: &'a [KeyProbe],
    pub connected: &'a Connections,
    /// Whether the keychain holds a value for that account.
    pub has_value: &'a dyn Fn(&VarAccount) -> bool,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub plan: ImportPlan,
    pub result: ConfigFile,
    pub keychain: KeychainWork,
    pub renamed: Vec<Renamed>,
    pub skipped: Vec<PlanItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Matched(Reason),
    Copied(Reason),
    New,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VarMode {
    Merge,
    Replace,
    Duplicate,
}

/// The scope a variable list belongs to: (project id, environment id) for an environment.
#[derive(Debug, Clone, Copy)]
enum Owner<'s> {
    Global,
    Project(&'s str),
    Environment(&'s str, &'s str),
}

impl Owner<'_> {
    fn account(self, name: &str) -> VarAccount {
        let (project_id, environment_id) = match self {
            Owner::Global => (None, None),
            Owner::Project(p) => (Some(p.to_owned()), None),
            Owner::Environment(p, e) => (Some(p.to_owned()), Some(e.to_owned())),
        };
        VarAccount {
            project_id,
            environment_id,
            name: name.to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Slot {
    Project,
    Node,
}

struct Touched {
    slot: Slot,
    kind: ItemKind,
    id: String,
    origin: Origin,
    desired: String,
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

fn suffixed(base: &str, n: usize, max: usize) -> String {
    let tag = if n == 1 {
        " (imported)".to_owned()
    } else {
        format!(" (imported {n})")
    };
    let room = max.saturating_sub(tag.chars().count());
    let cut: String = base.chars().take(room).collect();
    format!("{}{tag}", cut.trim_end())
}

/// Claims `desired` in `taken`, else the first free suffixed form; true when suffixed.
fn claim(taken: &mut HashSet<String>, desired: &str, max: usize) -> (String, bool) {
    if taken.insert(lower(desired)) {
        return (desired.to_owned(), false);
    }
    let mut n = 1;
    loop {
        let candidate = suffixed(desired, n, max);
        if taken.insert(lower(&candidate)) {
            return (candidate, true);
        }
        n += 1;
    }
}

fn address(h: &Host) -> String {
    format!("{}@{}:{}", h.username, h.hostname, h.port)
}

/// Secret fields are `${name}` references once validated; anything else (a hand-edited
/// `data.json`) is shown as unset rather than echoed to the page.
fn reference(secret: &Option<String>) -> Option<String> {
    secret
        .as_deref()
        .filter(|s| crate::vars::single_reference(s).is_some())
        .map(str::to_owned)
}

fn auth_view(a: &AuthMethod) -> ChangeValue {
    ChangeValue::Auth(match a {
        AuthMethod::Password { password } => AuthView::Password {
            password: reference(password),
        },
        AuthMethod::Key {
            key_path,
            passphrase,
        } => AuthView::Key {
            key_path: key_path.clone(),
            passphrase: reference(passphrase),
        },
        AuthMethod::Agent => AuthView::Agent,
    })
}

/// The host `id` as seen from the scope `project_id`.
fn jump_view(cfg: &ConfigFile, project_id: &Option<String>, id: Option<&str>) -> ChangeValue {
    let Some(id) = id else {
        return ChangeValue::Jump(JumpView::None);
    };
    ChangeValue::Jump(match cfg.host(id).filter(|j| j.project_id == *project_id) {
        Some(j) => JumpView::Host {
            name: j.name.clone(),
        },
        None => JumpView::Missing,
    })
}

fn algorithm_text(a: crate::config::KeyAlgorithm) -> String {
    match a {
        crate::config::KeyAlgorithm::Ed25519 => "ed25519".into(),
        crate::config::KeyAlgorithm::Rsa => "rsa".into(),
    }
}

fn kind_text(k: VariableKind) -> String {
    match k {
        VariableKind::Plain => "plain".into(),
        VariableKind::Secret => "secret".into(),
    }
}

fn environment_kind_text(k: EnvironmentKind) -> String {
    match k {
        EnvironmentKind::Production => "production".into(),
        EnvironmentKind::Staging => "staging".into(),
        EnvironmentKind::Development => "development".into(),
        EnvironmentKind::Other => "other".into(),
    }
}

/// Same variables, whatever their order.
fn same_variables(a: &[Variable], b: &[Variable]) -> bool {
    a.len() == b.len() && a.iter().all(|v| b.contains(v))
}

/// Scope name then collection names, root first, of the place `parent_id` designates.
fn place(
    cfg: &ConfigFile,
    index: &HashMap<&str, usize>,
    project_id: Option<&str>,
    parent_id: Option<&str>,
) -> Vec<String> {
    let scope = project_id
        .and_then(|p| cfg.project(p))
        .map_or_else(|| "Home".to_owned(), |p| p.name.clone());
    let mut chain = Vec::new();
    let mut next = parent_id;
    while let Some(id) = next {
        let Some(n) = index.get(id).map(|i| &cfg.nodes[*i]) else {
            break;
        };
        if chain.len() > MAX_DEPTH {
            break;
        }
        chain.push(n.name().to_owned());
        next = n.parent_id();
    }
    chain.reverse();
    std::iter::once(scope).chain(chain).collect()
}

fn index(cfg: &ConfigFile) -> HashMap<&str, usize> {
    cfg.nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id(), i))
        .collect()
}

fn file_depth(file: &DataFile, id: &str) -> usize {
    let by_id: HashMap<&str, &Node> = file.nodes.iter().map(|n| (n.id(), n)).collect();
    let mut depth = 0;
    let mut next = by_id.get(id).and_then(|n| n.parent_id());
    while let Some(p) = next {
        depth += 1;
        if depth > MAX_DEPTH {
            break;
        }
        next = by_id.get(p).and_then(|n| n.parent_id());
    }
    depth
}

struct Builder<'a> {
    ctx: &'a Context<'a>,
    strategy: Strategy,
    result: ConfigFile,
    used: HashSet<String>,
    matched: HashSet<String>,
    project_map: HashMap<String, String>,
    node_map: HashMap<String, String>,
    /// Projects and environments created by this import with an id never seen here: no
    /// keychain value can exist.
    fresh: HashSet<String>,
    /// Per result project id, in the order they were met.
    environment_rows: Vec<(String, EnvironmentRow)>,
    removed_environments: Vec<String>,
    touched: Vec<Touched>,
    touched_ids: HashSet<String>,
    items: Vec<PlanItem>,
    rows: HashMap<ItemKind, Row>,
    keychain: KeychainWork,
    secret_values_deleted: usize,
    renamed: Vec<Renamed>,
    /// Final names of file items that had to be suffixed.
    suffix: HashMap<(Slot, String), String>,
    removed_hosts: Vec<Host>,
}

impl<'a> Builder<'a> {
    fn new(ctx: &'a Context<'a>, strategy: Strategy) -> Self {
        let local = ctx.local;
        // Environment ids share the id space of the data file.
        let used: HashSet<String> = local
            .projects
            .iter()
            .flat_map(|p| {
                std::iter::once(p.id.clone()).chain(p.environments.iter().map(|e| e.id.clone()))
            })
            .chain(local.nodes.iter().map(|n| n.id().to_owned()))
            .collect();
        let mut matched = HashSet::new();
        for p in &ctx.file.projects {
            if local.project(&p.id).is_some() {
                matched.insert(p.id.clone());
            }
        }
        for n in &ctx.file.nodes {
            if local.node(n.id()).is_some_and(|l| l.same_kind(n)) {
                matched.insert(n.id().to_owned());
            }
        }
        let rows = ItemKind::ALL
            .iter()
            .map(|k| {
                (
                    *k,
                    Row {
                        kind: *k,
                        added: 0,
                        updated: 0,
                        unchanged: 0,
                        copied: 0,
                        removed: 0,
                        skipped: 0,
                    },
                )
            })
            .collect();
        Self {
            ctx,
            strategy,
            result: local.clone(),
            used,
            matched,
            project_map: HashMap::new(),
            node_map: HashMap::new(),
            fresh: HashSet::new(),
            environment_rows: Vec::new(),
            removed_environments: Vec::new(),
            touched: Vec::new(),
            touched_ids: HashSet::new(),
            items: Vec::new(),
            rows,
            keychain: KeychainWork::default(),
            secret_values_deleted: 0,
            renamed: Vec::new(),
            suffix: HashMap::new(),
            removed_hosts: Vec::new(),
        }
    }

    fn row(&mut self, kind: ItemKind) -> &mut Row {
        self.rows.get_mut(&kind).expect("every kind has a row")
    }

    fn item(&mut self, item: PlanItem) {
        self.items.push(item);
    }

    /// The file id when nobody uses it here, else a new one.
    fn take_id(&mut self, wanted: &str) -> (String, bool) {
        let id = if self.used.contains(wanted) {
            new_id()
        } else {
            wanted.to_owned()
        };
        self.used.insert(id.clone());
        let reused = id == wanted;
        (id, reused)
    }

    fn fresh_id(&mut self) -> String {
        let id = new_id();
        self.used.insert(id.clone());
        id
    }

    fn touch(&mut self, slot: Slot, kind: ItemKind, id: String, origin: Origin, desired: &str) {
        self.touched_ids.insert(id.clone());
        self.touched.push(Touched {
            slot,
            kind,
            id,
            origin,
            desired: desired.to_owned(),
        });
    }

    fn delete_account(&mut self, account: VarAccount, counted: bool) {
        if counted && (self.ctx.has_value)(&account) {
            self.secret_values_deleted += 1;
        }
        if !self.keychain.variables.contains(&account) {
            self.keychain.variables.push(account);
        }
    }

    fn is_fresh(&self, a: &VarAccount) -> bool {
        [&a.project_id, &a.environment_id]
            .into_iter()
            .flatten()
            .any(|id| self.fresh.contains(id))
    }

    fn var_item(
        &mut self,
        action: Action,
        name: &str,
        location: &[String],
        reason: Reason,
        changes: Vec<Change>,
    ) {
        self.item(PlanItem {
            kind: ItemKind::Variable,
            action,
            name: name.to_owned(),
            new_name: None,
            location: location.to_vec(),
            reason,
            changes,
            path: None,
            detail: None,
            redirects: Vec::new(),
        });
    }

    /// The variables of one scope after the import, with their rows, items and keychain work.
    /// `owner`: the scope's ids in the result; `fresh`: no account can hold a value yet.
    fn merge_vars(
        &mut self,
        local: &[Variable],
        file: &[FileVariable],
        mode: VarMode,
        owner: Owner<'_>,
        fresh: bool,
        scope: &[String],
    ) -> Vec<Variable> {
        let account = |name: &str| owner.account(name);
        let file = format::to_variables(file);
        let mut out: Vec<Variable> = if mode == VarMode::Replace {
            Vec::new()
        } else {
            local.to_vec()
        };
        let put = |out: &mut Vec<Variable>, v: Variable| match out
            .iter_mut()
            .find(|o| o.name == v.name)
        {
            Some(slot) => *slot = v,
            None => out.push(v),
        };
        for fv in file {
            let exact = local.iter().find(|v| v.name == fv.name).cloned();
            let case_only = exact.is_none() && local.iter().any(|v| same_name(&v.name, &fv.name));
            let Some(lv) = exact else {
                if case_only && mode != VarMode::Replace {
                    self.row(ItemKind::Variable).skipped += 1;
                    self.var_item(
                        Action::Skip,
                        &fv.name,
                        scope,
                        Reason::VariableExists,
                        Vec::new(),
                    );
                    continue;
                }
                self.row(ItemKind::Variable).added += 1;
                if fv.kind == VariableKind::Secret && !fresh {
                    self.delete_account(account(&fv.name), false);
                }
                out.push(fv);
                continue;
            };
            let kept = match (fv.kind, lv.kind, mode) {
                (VariableKind::Secret, VariableKind::Secret, _) => None,
                (VariableKind::Plain, VariableKind::Plain, _) if lv.value == fv.value => None,
                (_, _, VarMode::Duplicate) => Some(Reason::VariableExists),
                (VariableKind::Plain, VariableKind::Secret, VarMode::Merge) => {
                    Some(Reason::KeptSecret)
                }
                _ => {
                    let mut changes = Vec::new();
                    let reason = if fv.kind != lv.kind {
                        changes.push(Change {
                            field: Field::Kind,
                            from: kind_text(lv.kind).into(),
                            to: kind_text(fv.kind).into(),
                        });
                        self.delete_account(account(&fv.name), lv.kind == VariableKind::Secret);
                        if fv.kind == VariableKind::Secret {
                            Reason::BecomesSecret
                        } else {
                            Reason::SameName
                        }
                    } else {
                        Reason::SameName
                    };
                    if fv.kind == VariableKind::Plain {
                        changes.push(Change {
                            field: Field::Value,
                            from: lv.value.clone().unwrap_or_default().into(),
                            to: fv.value.clone().unwrap_or_default().into(),
                        });
                    }
                    self.row(ItemKind::Variable).updated += 1;
                    self.var_item(Action::Update, &fv.name, scope, reason, changes);
                    put(&mut out, fv);
                    continue;
                }
            };
            match kept {
                None => self.row(ItemKind::Variable).unchanged += 1,
                Some(reason) => {
                    self.row(ItemKind::Variable).skipped += 1;
                    self.var_item(Action::Skip, &fv.name, scope, reason, Vec::new());
                }
            }
            put(&mut out, lv);
        }
        if mode == VarMode::Replace {
            for lv in local {
                if out.iter().any(|v| v.name == lv.name) {
                    continue;
                }
                self.row(ItemKind::Variable).removed += 1;
                self.var_item(
                    Action::Remove,
                    &lv.name,
                    scope,
                    Reason::NotInFile,
                    Vec::new(),
                );
                if lv.kind == VariableKind::Secret {
                    self.delete_account(account(&lv.name), true);
                }
            }
        }
        out
    }

    fn global_mode(&self) -> VarMode {
        match (self.strategy, &self.ctx.file.scope) {
            (Strategy::Duplicate, _) => VarMode::Duplicate,
            // A project file only adds or updates the globals it carries.
            (_, FileScope::Project { .. }) | (Strategy::Merge, _) => VarMode::Merge,
            (Strategy::Replace, _) => VarMode::Replace,
        }
    }

    fn globals(&mut self) {
        let local = self.ctx.local.variables.clone();
        let mode = self.global_mode();
        self.result.variables = self.merge_vars(
            &local,
            &self.ctx.file.variables,
            mode,
            Owner::Global,
            false,
            &["Global".to_owned()],
        );
    }

    fn projects(&mut self) {
        let ctx = self.ctx;
        for fp in &ctx.file.projects {
            let found = match ctx.local.project(&fp.id) {
                Some(lp) => Some((lp, Reason::SameId)),
                None => ctx
                    .local
                    .projects
                    .iter()
                    .find(|lp| !self.matched.contains(&lp.id) && same_name(&lp.name, &fp.name))
                    .map(|lp| (lp, Reason::SameName)),
            };
            if let Some((lp, _)) = found {
                self.matched.insert(lp.id.clone());
            }
            let id = match (found, self.strategy) {
                (Some((lp, reason)), Strategy::Merge | Strategy::Replace) => {
                    let mode = if self.strategy == Strategy::Replace {
                        VarMode::Replace
                    } else {
                        VarMode::Merge
                    };
                    let vars = self.merge_vars(
                        &lp.variables,
                        &fp.variables,
                        mode,
                        Owner::Project(&lp.id),
                        false,
                        std::slice::from_ref(&fp.name),
                    );
                    let environments = self.merge_environments(lp, fp, mode);
                    let slot = self
                        .result
                        .projects
                        .iter_mut()
                        .find(|p| p.id == lp.id)
                        .expect("a matched project is in the result");
                    slot.variables = vars;
                    slot.environments = environments;
                    if slot
                        .active_environment_id
                        .as_deref()
                        .is_some_and(|a| slot.environment(a).is_none())
                    {
                        slot.active_environment_id = None;
                    }
                    self.touch(
                        Slot::Project,
                        ItemKind::Project,
                        lp.id.clone(),
                        Origin::Matched(reason),
                        &fp.name,
                    );
                    lp.id.clone()
                }
                (found, _) => {
                    let (id, fresh) = match found {
                        Some(_) => (self.fresh_id(), true),
                        None => {
                            let (id, reused) = self.take_id(&fp.id);
                            (id, !reused)
                        }
                    };
                    if fresh {
                        self.fresh.insert(id.clone());
                    }
                    let vars = self.merge_vars(
                        &[],
                        &fp.variables,
                        VarMode::Merge,
                        Owner::Project(&id),
                        fresh,
                        std::slice::from_ref(&fp.name),
                    );
                    // A new project starts on no environment.
                    let mut project = Project::new(id.clone(), fp.name.clone(), vars);
                    for fe in fp.envs() {
                        let env = self.new_environment(&id, fp, fe);
                        project.environments.push(env);
                        self.environment_row(&id).added += 1;
                    }
                    self.result.projects.push(project);
                    let origin = match found {
                        Some((_, reason)) => Origin::Copied(reason),
                        None => Origin::New,
                    };
                    self.touch(
                        Slot::Project,
                        ItemKind::Project,
                        id.clone(),
                        origin,
                        &fp.name,
                    );
                    id
                }
            };
            self.project_map.insert(fp.id.clone(), id);
        }
    }

    fn environment_row(&mut self, project_id: &str) -> &mut EnvironmentRow {
        let at = match self
            .environment_rows
            .iter()
            .position(|(id, _)| id == project_id)
        {
            Some(i) => i,
            None => {
                self.environment_rows
                    .push((project_id.to_owned(), EnvironmentRow::default()));
                self.environment_rows.len() - 1
            }
        };
        &mut self.environment_rows[at].1
    }

    /// A file environment as a new one of `project_id`. Its id is always new: an id from a
    /// file could name a keychain account of another environment.
    fn new_environment(
        &mut self,
        project_id: &str,
        fp: &FileProject,
        fe: &FileEnvironment,
    ) -> Environment {
        let id = self.fresh_id();
        self.fresh.insert(id.clone());
        self.row(ItemKind::Environment).added += 1;
        let variables = self.merge_vars(
            &[],
            &fe.variables,
            VarMode::Merge,
            Owner::Environment(project_id, &id),
            true,
            &[fp.name.clone(), fe.name.clone()],
        );
        Environment {
            id,
            name: fe.name.clone(),
            kind: fe.kind,
            variables,
        }
    }

    /// The environments of a matched project after the import: matched by name within the
    /// project; Replace removes the local ones the file does not have, unless the file predates
    /// environments.
    fn merge_environments(
        &mut self,
        lp: &Project,
        fp: &FileProject,
        mode: VarMode,
    ) -> Vec<Environment> {
        let replace = mode == VarMode::Replace && fp.environments.is_some();
        let mut out: Vec<Environment> = if replace {
            Vec::new()
        } else {
            lp.environments.clone()
        };
        let mut kept: HashSet<&str> = HashSet::new();
        for fe in fp.envs() {
            let found = lp
                .environments
                .iter()
                .find(|le| !kept.contains(le.id.as_str()) && same_name(&le.name, &fe.name));
            let Some(le) = found else {
                let env = self.new_environment(&lp.id, fp, fe);
                self.environment_row(&lp.id).added += 1;
                out.push(env);
                continue;
            };
            kept.insert(&le.id);
            let variables = self.merge_vars(
                &le.variables,
                &fe.variables,
                mode,
                Owner::Environment(&lp.id, &le.id),
                false,
                &[fp.name.clone(), fe.name.clone()],
            );
            let mut changes = Vec::new();
            if le.name != fe.name {
                changes.push(Change {
                    field: Field::Name,
                    from: le.name.clone().into(),
                    to: fe.name.clone().into(),
                });
            }
            if le.kind != fe.kind {
                changes.push(Change {
                    field: Field::Kind,
                    from: environment_kind_text(le.kind).into(),
                    to: environment_kind_text(fe.kind).into(),
                });
            }
            let changed = !changes.is_empty() || !same_variables(&variables, &le.variables);
            if changed {
                self.row(ItemKind::Environment).updated += 1;
                self.environment_row(&lp.id).updated += 1;
            } else {
                self.row(ItemKind::Environment).unchanged += 1;
                self.environment_row(&lp.id).unchanged += 1;
            }
            if !changes.is_empty() {
                self.item(PlanItem {
                    kind: ItemKind::Environment,
                    action: Action::Update,
                    name: fe.name.clone(),
                    new_name: None,
                    location: vec![fp.name.clone()],
                    reason: Reason::SameName,
                    changes,
                    path: None,
                    detail: None,
                    redirects: Vec::new(),
                });
            }
            let env = Environment {
                id: le.id.clone(),
                name: fe.name.clone(),
                kind: fe.kind,
                variables,
            };
            match out.iter_mut().find(|e| e.id == le.id) {
                Some(slot) => *slot = env,
                None => out.push(env),
            }
        }
        if replace {
            for le in &lp.environments {
                if !kept.contains(le.id.as_str()) {
                    self.remove_environment(lp, le, true);
                }
            }
        }
        out
    }

    /// Plans the deletion of a local environment's secret values and, for the hosts of `lp`,
    /// of their saved connection secrets under it; `listed` adds a Details item.
    fn remove_environment(&mut self, lp: &Project, le: &Environment, listed: bool) {
        self.row(ItemKind::Environment).removed += 1;
        self.environment_row(&lp.id).removed += 1;
        if listed {
            self.item(PlanItem {
                kind: ItemKind::Environment,
                action: Action::Remove,
                name: le.name.clone(),
                new_name: None,
                location: vec![lp.name.clone()],
                reason: Reason::NotInFile,
                changes: Vec::new(),
                path: None,
                detail: None,
                redirects: Vec::new(),
            });
        }
        for v in &le.variables {
            self.row(ItemKind::Variable).removed += 1;
            if v.kind == VariableKind::Secret {
                let account = Owner::Environment(&lp.id, &le.id).account(&v.name);
                self.delete_account(account, true);
            }
        }
        self.removed_environments.push(le.id.clone());
        let hosts: Vec<String> = self
            .ctx
            .local
            .nodes
            .iter()
            .filter_map(Node::as_host)
            .filter(|h| h.project_id.as_deref() == Some(lp.id.as_str()))
            .map(|h| h.id.clone())
            .collect();
        for h in hosts {
            self.keychain.saved_environments.push((h, le.id.clone()));
        }
    }

    fn nodes(&mut self) {
        let ctx = self.ctx;
        let mut collections: Vec<&Node> = ctx
            .file
            .nodes
            .iter()
            .filter(|n| n.is_collection())
            .collect();
        let depth: HashMap<&str, usize> = collections
            .iter()
            .map(|n| (n.id(), file_depth(ctx.file, n.id())))
            .collect();
        collections.sort_by_key(|n| depth[n.id()]);
        let hosts = ctx.file.nodes.iter().filter(|n| !n.is_collection());
        for fnode in collections.into_iter().chain(hosts) {
            self.node(fnode);
        }
    }

    fn node(&mut self, fnode: &Node) {
        let ctx = self.ctx;
        let project = fnode
            .project_id()
            .and_then(|p| self.project_map.get(p))
            .cloned();
        let parent = fnode
            .parent_id()
            .and_then(|p| self.node_map.get(p))
            .cloned();
        let kind = ItemKind::of(fnode);
        let by_id = ctx
            .local
            .node(fnode.id())
            .filter(|l| l.same_kind(fnode))
            .map(|l| (l, Reason::SameId));
        let found = by_id.or_else(|| {
            ctx.local
                .nodes
                .iter()
                .filter(|l| l.same_kind(fnode) && !self.matched.contains(l.id()))
                .filter(|l| l.project_id() == project.as_deref())
                .filter(|l| l.parent_id() == parent.as_deref())
                .find(|l| same_name(l.name(), fnode.name()))
                .map(|l| (l, Reason::SameName))
        });
        if let Some((l, _)) = found {
            self.matched.insert(l.id().to_owned());
        }
        let mut placed = fnode.clone();
        placed.set_location(project, parent);
        let id = match (found, self.strategy) {
            (Some((l, reason)), Strategy::Merge | Strategy::Replace) => {
                let id = l.id().to_owned();
                set_id(&mut placed, &id);
                let slot = self
                    .result
                    .nodes
                    .iter_mut()
                    .find(|n| n.id() == id)
                    .expect("a matched node is in the result");
                *slot = placed;
                self.touch(
                    Slot::Node,
                    kind,
                    id.clone(),
                    Origin::Matched(reason),
                    fnode.name(),
                );
                id
            }
            (found, _) => {
                let (id, origin) = match found {
                    Some((_, reason)) => (self.fresh_id(), Origin::Copied(reason)),
                    None => (self.take_id(fnode.id()).0, Origin::New),
                };
                set_id(&mut placed, &id);
                self.result.nodes.push(placed);
                self.touch(Slot::Node, kind, id.clone(), origin, fnode.name());
                id
            }
        };
        self.node_map.insert(fnode.id().to_owned(), id);
    }

    /// Imported requests send through the imported host under its id here. A host that is not
    /// in the result, or not in the request's scope there, keeps the file's id: the request
    /// shows its host as missing and refuses to send. Going direct instead would send its
    /// headers and body from this computer to whatever the URL resolves to here.
    fn via_hosts(&mut self) {
        let imported: HashSet<&str> = self.node_map.values().map(String::as_str).collect();
        let decided: Vec<(String, Option<String>)> = self
            .result
            .nodes
            .iter()
            .filter_map(Node::as_request)
            .filter(|r| imported.contains(r.id.as_str()))
            .filter_map(|r| {
                let via = r.definition.via_host_id.as_deref()?;
                let mapped = self.node_map.get(via).map_or(via, String::as_str);
                let kept = self
                    .result
                    .host(mapped)
                    .filter(|h| h.project_id == r.project_id)
                    .map_or(via, |h| h.id.as_str());
                Some((r.id.clone(), Some(kept.to_owned())))
            })
            .collect();
        for (id, via) in decided {
            if let Some(Node::Request(r)) = self.result.nodes.iter_mut().find(|n| n.id() == id) {
                r.definition.via_host_id = via;
            }
        }
    }

    /// Imported hosts connect through the imported or matched host under its id here. One that
    /// is not in the result, or not in the host's scope there, keeps the file's id: the host
    /// shows its jump host as missing and refuses to connect, never directly.
    ///
    /// A file of an earlier version cannot say that a host had a jump host: a merge keeps the one
    /// the matched host has here, rather than make it direct.
    fn jump_hosts(&mut self) {
        let imported: HashSet<&str> = self.node_map.values().map(String::as_str).collect();
        let scopes: HashMap<&str, Option<&str>> = self
            .result
            .nodes
            .iter()
            .filter_map(Node::as_host)
            .map(|h| (h.id.as_str(), h.project_id.as_deref()))
            .collect();
        let mapped: HashMap<String, String> = self
            .result
            .nodes
            .iter()
            .filter_map(Node::as_host)
            .filter(|h| imported.contains(h.id.as_str()))
            .filter_map(|h| {
                let here = self.node_map.get(h.jump_host_id.as_deref()?)?;
                (scopes.get(here.as_str()) == Some(&h.project_id.as_deref()))
                    .then(|| (h.id.clone(), here.clone()))
            })
            .collect();
        let keeps =
            self.strategy == Strategy::Merge && self.ctx.file.version < format::JUMP_HOSTS_SINCE;
        for node in &mut self.result.nodes {
            let Node::Host(h) = node else { continue };
            if let Some(jump) = mapped.get(&h.id) {
                h.jump_host_id = Some(jump.clone());
            } else if keeps
                && h.jump_host_id.is_none()
                && let Some(here) = self.ctx.local.host(&h.id)
            {
                h.jump_host_id = here.jump_host_id.clone();
            }
        }
    }

    fn missing_jump_hosts(&self) -> Vec<MissingJumpHost> {
        let (before, after) = (Links::of(self.ctx.local), Links::of(&self.result));
        let places = Places::new(self.ctx.local, &self.result);
        self.result
            .nodes
            .iter()
            .filter_map(|n| Some((n, n.as_host()?)))
            .filter(|(_, h)| after.is_missing(h))
            .filter(|(_, h)| {
                self.touched_ids.contains(&h.id)
                    || !self
                        .ctx
                        .local
                        .host(&h.id)
                        .is_some_and(|l| before.is_missing(l))
            })
            .map(|(n, h)| MissingJumpHost {
                host: h.name.clone(),
                location: places.result(n),
            })
            .collect()
    }

    /// An imported tunnel that is new here, or differs from the local one of the same id,
    /// never starts at connect until the user turns it on: a shared file could otherwise
    /// point a local port the user's tools already use at a target of its choosing.
    fn imported_tunnels(&mut self) {
        let imported: HashSet<String> = self.node_map.values().cloned().collect();
        let local = self.ctx.local;
        for node in &mut self.result.nodes {
            let Node::Host(h) = node else { continue };
            if !imported.contains(&h.id) {
                continue;
            }
            let before = local.host(&h.id).map_or(&[][..], |l| l.tunnels.as_slice());
            for t in &mut h.tunnels {
                if !before.contains(t) {
                    t.start_at_connect = false;
                }
            }
        }
        // An unchanged tunnel whose `${var}` target the imported variables move elsewhere.
        let result = &self.result;
        let moved: Vec<(String, String)> = result
            .nodes
            .iter()
            .filter_map(Node::as_host)
            .flat_map(|h| {
                h.tunnels
                    .iter()
                    .filter(|t| t.start_at_connect && target_moved(local, result, h, t))
                    .map(|t| (h.id.clone(), t.id.clone()))
            })
            .collect();
        for (host, tunnel) in moved {
            if let Some(Node::Host(h)) = self.result.nodes.iter_mut().find(|n| n.id() == host)
                && let Some(t) = h.tunnels.iter_mut().find(|t| t.id == tunnel)
            {
                t.start_at_connect = false;
            }
        }
    }

    fn covered(&self, project_id: Option<&str>) -> bool {
        match &self.ctx.file.scope {
            FileScope::All => true,
            FileScope::Home => project_id.is_none(),
            FileScope::Project {
                project_id: file_id,
                ..
            } => {
                let target = self.project_map.get(file_id);
                project_id.is_some_and(|p| {
                    target.is_some_and(|t| t == p) && self.ctx.local.project(p).is_some()
                })
            }
        }
    }

    fn remove_missing(&mut self) {
        if self.strategy != Strategy::Replace {
            return;
        }
        let ctx = self.ctx;
        let local_index = index(ctx.local);
        let gone_projects: Vec<Project> = if ctx.file.scope == FileScope::All {
            ctx.local
                .projects
                .iter()
                .filter(|p| !self.matched.contains(&p.id))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let gone_ids: HashSet<&str> = gone_projects.iter().map(|p| p.id.as_str()).collect();
        let doomed: Vec<Node> = ctx
            .local
            .nodes
            .iter()
            .filter(|n| !self.matched.contains(n.id()))
            .filter(|n| {
                n.project_id().is_some_and(|p| gone_ids.contains(p)) || self.covered(n.project_id())
            })
            .cloned()
            .collect();
        let doomed_ids: HashSet<String> = doomed.iter().map(|n| n.id().to_owned()).collect();
        self.result.nodes.retain(|n| !doomed_ids.contains(n.id()));
        for n in &doomed {
            let kind = ItemKind::of(n);
            self.row(kind).removed += 1;
            let location = place(ctx.local, &local_index, n.project_id(), n.parent_id());
            self.item(PlanItem {
                kind,
                action: Action::Remove,
                name: n.name().to_owned(),
                new_name: None,
                location,
                reason: Reason::NotInFile,
                changes: Vec::new(),
                path: None,
                detail: None,
                redirects: Vec::new(),
            });
            if let Node::Host(h) = n {
                self.removed_hosts.push(h.clone());
                self.keychain.saved_hosts.push(h.id.clone());
            }
        }
        for p in &gone_projects {
            self.row(ItemKind::Project).removed += 1;
            self.item(PlanItem {
                kind: ItemKind::Project,
                action: Action::Remove,
                name: p.name.clone(),
                new_name: None,
                location: Vec::new(),
                reason: Reason::NotInFile,
                changes: Vec::new(),
                path: None,
                detail: None,
                redirects: Vec::new(),
            });
            for v in &p.variables {
                self.row(ItemKind::Variable).removed += 1;
                if v.kind == VariableKind::Secret {
                    let account = Owner::Project(&p.id).account(&v.name);
                    self.delete_account(account, true);
                }
            }
            for e in &p.environments {
                self.remove_environment(p, e, false);
            }
        }
        self.result
            .projects
            .retain(|p| !gone_ids.contains(p.id.as_str()));
    }

    /// Nodes left alone by the file follow a parent that moved to another scope, as a moved
    /// collection's subtree does. Returns them.
    fn cascade(&mut self) -> Vec<String> {
        let mut moved = Vec::new();
        for _ in 0..=MAX_DEPTH + 1 {
            let idx = index(&self.result);
            let mut changes: Vec<(usize, Option<String>, Option<String>)> = Vec::new();
            for (i, n) in self.result.nodes.iter().enumerate() {
                if self.touched_ids.contains(n.id()) {
                    continue;
                }
                let Some(parent) = n.parent_id() else {
                    continue;
                };
                match idx.get(parent).map(|j| &self.result.nodes[*j]) {
                    Some(p) if p.project_id() != n.project_id() => changes.push((
                        i,
                        p.project_id().map(str::to_owned),
                        Some(parent.to_owned()),
                    )),
                    Some(_) => {}
                    None => changes.push((i, n.project_id().map(str::to_owned), None)),
                }
            }
            if changes.is_empty() {
                break;
            }
            for (i, project, parent) in changes {
                let n = &mut self.result.nodes[i];
                n.set_location(project, parent);
                if !moved.contains(&n.id().to_owned()) {
                    moved.push(n.id().to_owned());
                }
            }
        }
        moved
    }

    /// Resolves name collisions: what the import leaves alone keeps its name, then file items
    /// in file order, then nodes that followed a moved parent.
    fn claims(&mut self, cascaded: &[String]) {
        let mut projects: HashSet<String> = HashSet::new();
        let mut names = NodeNames::default();
        for p in &self.result.projects {
            if !self.touched_ids.contains(&p.id) {
                projects.insert(lower(&p.name));
            }
        }
        let later: HashSet<&str> = cascaded.iter().map(String::as_str).collect();
        for n in &self.result.nodes {
            if self.touched_ids.contains(n.id()) || later.contains(n.id()) {
                continue;
            }
            names.of(n).insert(lower(n.name()));
        }
        let touched = std::mem::take(&mut self.touched);
        let mut suffixed: Vec<(usize, String)> = Vec::new();
        for (i, t) in touched.iter().enumerate() {
            let (name, renamed) = match t.slot {
                Slot::Project => claim(&mut projects, &t.desired, MAX_NAME),
                Slot::Node => {
                    let n = self
                        .result
                        .nodes
                        .iter()
                        .find(|n| n.id() == t.id)
                        .expect("placed");
                    claim(names.of(n), &t.desired, MAX_NAME)
                }
            };
            self.set_name(t.slot, &t.id, &name);
            if renamed {
                self.suffix.insert((t.slot, t.id.clone()), name.clone());
                suffixed.push((i, name));
            }
        }
        self.touched = touched;
        for id in cascaded {
            let n = self
                .result
                .nodes
                .iter()
                .find(|n| n.id() == id)
                .expect("placed")
                .clone();
            let (name, renamed) = claim(names.of(&n), n.name(), MAX_NAME);
            if renamed {
                self.set_name(Slot::Node, id, &name);
            }
        }
        for (i, name) in suffixed {
            let t = &self.touched[i];
            self.renamed.push(Renamed {
                kind: t.kind,
                from: t.desired.clone(),
                to: name,
            });
        }
    }

    fn set_name(&mut self, slot: Slot, id: &str, name: &str) {
        match slot {
            Slot::Project => {
                if let Some(p) = self.result.projects.iter_mut().find(|p| p.id == id) {
                    p.name = name.to_owned();
                }
            }
            Slot::Node => {
                if let Some(n) = self.result.nodes.iter_mut().find(|n| n.id() == id) {
                    n.set_name(name.to_owned());
                }
            }
        }
    }

    fn node_changes(&self, before: &Node, after: &Node, places: &Places<'_>) -> Vec<Change> {
        let mut out = Vec::new();
        if before.project_id() != after.project_id() || before.parent_id() != after.parent_id() {
            out.push(Change {
                field: Field::Location,
                from: places.local(before).join(" / ").into(),
                to: places.result(after).join(" / ").into(),
            });
        }
        if let (Node::Host(a), Node::Host(b)) = (before, after) {
            if address(a) != address(b) {
                out.push(Change {
                    field: Field::Address,
                    from: address(a).into(),
                    to: address(b).into(),
                });
            }
            if a.auth != b.auth {
                out.push(Change {
                    field: Field::Auth,
                    from: auth_view(&a.auth),
                    to: auth_view(&b.auth),
                });
            }
            if a.jump_host_id != b.jump_host_id {
                out.push(Change {
                    field: Field::JumpHost,
                    from: jump_view(places.local, &a.project_id, a.jump_host_id.as_deref()),
                    to: jump_view(places.result, &b.project_id, b.jump_host_id.as_deref()),
                });
            }
            if a.tunnels != b.tunnels {
                out.push(Change {
                    field: Field::Tunnels,
                    from: String::new().into(),
                    to: String::new().into(),
                });
            }
        }
        if let (Node::Request(a), Node::Request(b)) = (before, after) {
            let (from, to) = (&a.project_id, &b.project_id);
            let (a, b) = (&a.definition, &b.definition);
            if a.via_host_id != b.via_host_id {
                out.push(Change {
                    field: Field::ViaHost,
                    from: jump_view(places.local, from, a.via_host_id.as_deref()),
                    to: jump_view(places.result, to, b.via_host_id.as_deref()),
                });
            }
            if a.method != b.method {
                out.push(Change {
                    field: Field::Method,
                    from: a.method.as_str().to_owned().into(),
                    to: b.method.as_str().to_owned().into(),
                });
            }
            if a.url != b.url {
                out.push(Change {
                    field: Field::Url,
                    from: a.url.clone().into(),
                    to: b.url.clone().into(),
                });
            }
            let rest = |d: &RequestDefinition| {
                (
                    d.query.clone(),
                    d.headers.clone(),
                    d.body.clone(),
                    d.auth.clone(),
                    d.settings,
                )
            };
            if rest(a) != rest(b) {
                out.push(Change {
                    field: Field::Definition,
                    from: String::new().into(),
                    to: String::new().into(),
                });
            }
        }
        if let (Node::Command(a), Node::Command(b)) = (before, after)
            && (&a.text, &a.description) != (&b.text, &b.description)
        {
            out.push(Change {
                field: Field::Command,
                from: String::new().into(),
                to: String::new().into(),
            });
        }
        out
    }

    fn report_touched(&mut self, cascaded: &[String]) {
        let snapshot = self.result.clone();
        let places = Places::new(self.ctx.local, &snapshot);
        let mut items = Vec::new();
        let mut counts: Vec<(ItemKind, Origin, bool)> = Vec::new();
        for t in &self.touched {
            let suffix = self.suffix.get(&(t.slot, t.id.clone())).cloned();
            let (location, mut changes) = match t.slot {
                Slot::Project => {
                    let before = self.ctx.local.project(&t.id);
                    let after = self.result.project(&t.id).expect("placed");
                    let mut changes = Vec::new();
                    if let (Origin::Matched(_), Some(b)) = (t.origin, before)
                        && b.name != after.name
                        && suffix.is_none()
                    {
                        changes.push(Change {
                            field: Field::Name,
                            from: b.name.clone().into(),
                            to: after.name.clone().into(),
                        });
                    }
                    (Vec::new(), changes)
                }
                Slot::Node => {
                    let after = self.result.node(&t.id).expect("placed");
                    let before = self.ctx.local.node(&t.id);
                    let mut changes = Vec::new();
                    if let (Origin::Matched(_), Some(b)) = (t.origin, before) {
                        if b.name() != after.name() && suffix.is_none() {
                            changes.push(Change {
                                field: Field::Name,
                                from: b.name().to_owned().into(),
                                to: after.name().to_owned().into(),
                            });
                        }
                        changes.extend(self.node_changes(b, after, &places));
                    }
                    (places.result(after), changes)
                }
            };
            let action = match (t.origin, &suffix) {
                (Origin::Copied(_), _) => Some(Action::Copy),
                (_, Some(_)) => Some(Action::Rename),
                (Origin::Matched(_), None) if !changes.is_empty() => Some(Action::Update),
                _ => None,
            };
            let reason = match (t.origin, &suffix, action) {
                (Origin::Copied(r), _, _) => r,
                (_, Some(_), _) => Reason::NameTaken,
                (Origin::Matched(r), _, _) => r,
                (Origin::New, None, _) => Reason::SameId,
            };
            counts.push((t.kind, t.origin, !changes.is_empty() || suffix.is_some()));
            if let Some(action) = action {
                if t.slot == Slot::Project && action == Action::Copy {
                    changes.clear();
                }
                items.push(PlanItem {
                    kind: t.kind,
                    action,
                    name: t.desired.clone(),
                    new_name: suffix,
                    location,
                    reason,
                    changes,
                    path: None,
                    detail: None,
                    redirects: Vec::new(),
                });
            }
        }
        for (kind, origin, changed) in counts {
            let row = self.row(kind);
            match origin {
                Origin::Matched(_) if changed => row.updated += 1,
                Origin::Matched(_) => row.unchanged += 1,
                Origin::Copied(_) => row.copied += 1,
                Origin::New => row.added += 1,
            }
        }
        for id in cascaded {
            let (Some(before), Some(after)) = (self.ctx.local.node(id), self.result.node(id))
            else {
                continue;
            };
            let kind = ItemKind::of(after);
            let renamed = (before.name() != after.name()).then(|| after.name().to_owned());
            let changes = self.node_changes(before, after, &places);
            items.push(PlanItem {
                kind,
                action: if renamed.is_some() {
                    Action::Rename
                } else {
                    Action::Update
                },
                name: before.name().to_owned(),
                new_name: renamed.clone(),
                location: places.result(after),
                reason: Reason::NotInFile,
                changes,
                path: None,
                detail: None,
                redirects: Vec::new(),
            });
            if let Some(to) = renamed {
                self.renamed.push(Renamed {
                    kind,
                    from: before.name().to_owned(),
                    to,
                });
            }
            self.row(kind).updated += 1;
        }
        self.items.extend(items);
    }

    fn keys(&mut self) {
        let ctx = self.ctx;
        for (fk, probe) in ctx.file.keys.iter().zip(ctx.keys) {
            let skip = |reason| PlanItem {
                kind: ItemKind::Key,
                action: Action::Skip,
                name: fk.name.clone(),
                new_name: None,
                location: Vec::new(),
                reason,
                changes: Vec::new(),
                path: Some(fk.path.clone()),
                detail: (reason == Reason::KeyFileMismatch).then(|| algorithm_text(fk.algorithm)),
                redirects: Vec::new(),
            };
            let (path, info) = match probe {
                KeyProbe::Found(path, info) => (path, info),
                KeyProbe::Missing => {
                    self.row(ItemKind::Key).skipped += 1;
                    self.item(skip(Reason::KeyFileMissing));
                    continue;
                }
                KeyProbe::Refused => {
                    self.row(ItemKind::Key).skipped += 1;
                    let mut item = skip(Reason::KeyFileMissing);
                    item.detail = Some("outside_home".into());
                    self.item(item);
                    continue;
                }
                KeyProbe::Mismatch => {
                    self.row(ItemKind::Key).skipped += 1;
                    self.item(skip(Reason::KeyFileMismatch));
                    continue;
                }
            };
            let existing = self
                .result
                .keys
                .iter()
                .position(|k| same_path(&k.path, path));
            let mut taken: HashSet<String> = self
                .result
                .keys
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != existing)
                .map(|(_, k)| lower(&k.name))
                .collect();
            match existing {
                Some(_) if self.strategy == Strategy::Duplicate => {
                    self.row(ItemKind::Key).skipped += 1;
                    self.item(skip(Reason::SameId));
                }
                Some(i) => {
                    let before = self.result.keys[i].name.clone();
                    if before == fk.name {
                        self.row(ItemKind::Key).unchanged += 1;
                        continue;
                    }
                    let (name, renamed) = claim(&mut taken, &fk.name, MAX_KEY_NAME);
                    if name == before {
                        self.row(ItemKind::Key).unchanged += 1;
                        continue;
                    }
                    self.result.keys[i].name = name.clone();
                    self.row(ItemKind::Key).updated += 1;
                    self.item(PlanItem {
                        kind: ItemKind::Key,
                        action: if renamed {
                            Action::Rename
                        } else {
                            Action::Update
                        },
                        name: fk.name.clone(),
                        new_name: renamed.then(|| name.clone()),
                        location: Vec::new(),
                        reason: if renamed {
                            Reason::NameTaken
                        } else {
                            Reason::SameId
                        },
                        changes: vec![Change {
                            field: Field::Name,
                            from: before.into(),
                            to: name.clone().into(),
                        }],
                        path: Some(fk.path.clone()),
                        detail: None,
                        redirects: Vec::new(),
                    });
                    if renamed {
                        self.renamed.push(Renamed {
                            kind: ItemKind::Key,
                            from: fk.name.clone(),
                            to: name,
                        });
                    }
                }
                None => {
                    let (name, renamed) = claim(&mut taken, &fk.name, MAX_KEY_NAME);
                    self.result.keys.push(KeyEntry {
                        id: new_id(),
                        name: name.clone(),
                        path: path.clone(),
                        managed: false,
                        origin: KeyOrigin::Imported,
                        algorithm: info.algorithm,
                        bits: info.bits,
                        public_key: info.public_key.clone(),
                        fingerprint: info.fingerprint.clone(),
                        comment: info.comment.clone(),
                        encrypted: info.encrypted,
                    });
                    self.row(ItemKind::Key).added += 1;
                    if renamed {
                        self.item(PlanItem {
                            kind: ItemKind::Key,
                            action: Action::Rename,
                            name: fk.name.clone(),
                            new_name: Some(name.clone()),
                            location: Vec::new(),
                            reason: Reason::NameTaken,
                            changes: Vec::new(),
                            path: Some(fk.path.clone()),
                            detail: None,
                            redirects: Vec::new(),
                        });
                        self.renamed.push(Renamed {
                            kind: ItemKind::Key,
                            from: fk.name.clone(),
                            to: name,
                        });
                    }
                }
            }
        }
    }

    /// Hosts that would send a stored secret somewhere it does not go today, without an
    /// environment and under each environment of their project, and the plain variable
    /// changes that move existing hosts (attached to the variable's item). Never reads a
    /// value: `has_value` only.
    fn redirects(&mut self) -> Vec<SecretSent> {
        let snapshot = self.result.clone();
        let places = Places::new(self.ctx.local, &snapshot);
        let local = self.ctx.local;
        let deleted: HashSet<VarAccount> = self.keychain.variables.iter().cloned().collect();
        let (links, local_links) = (Links::of(&snapshot), Links::of(local));
        let mut sent = Vec::new();
        let mut moves: Vec<(Vec<String>, String, String)> = Vec::new();
        for node in &snapshot.nodes {
            let h = match node {
                Node::Host(h) => h,
                Node::Request(r) => {
                    self.request_sent(node, r, &links, &local_links, &places, &deleted, &mut sent);
                    continue;
                }
                Node::Collection(_) | Node::Command(_) => continue,
            };
            let before = local.host(&h.id);
            for env in connections(&snapshot, h) {
                let Some(address) = target(&snapshot, h, env) else {
                    continue;
                };
                let was = before.and_then(|l| same_connection(local, l, env));
                let from_address = was.and_then(|(l, le)| target(local, l, le));
                // Without a usable route nothing connects, so nothing is sent.
                if let Some(account) = password_account(&snapshot, h, env)
                    && let Some(to) = destination(&snapshot, &links, h, env)
                {
                    let from = was.and_then(|(l, le)| destination(local, &local_links, l, le));
                    let had = was.and_then(|(l, le)| password_account(local, l, le));
                    let same = from.as_ref().is_some_and(|f| f.same_as(&to))
                        && had.as_ref() == Some(&account);
                    if !same
                        && !self.is_fresh(&account)
                        && !deleted.contains(&account)
                        && (self.ctx.has_value)(&account)
                    {
                        sent.push(SecretSent {
                            kind: SentBy::Host,
                            host: h.name.clone(),
                            location: places.result(node),
                            environment: env.map(|e| e.name.clone()),
                            variable: account.name.clone(),
                            from,
                            to,
                        });
                    }
                }
                let Some((l, le)) = was else { continue };
                let same_fields =
                    (&l.hostname, &l.port, &l.username) == (&h.hostname, &h.port, &h.username);
                if !same_fields || from_address.as_ref() == Some(&address) {
                    continue;
                }
                for name in address_references(h) {
                    let (old, new) = (winner(local, l, le, name), winner(&snapshot, h, env, name));
                    if old == new {
                        continue;
                    }
                    let level = new.or(old).map_or(Level::Global, |(level, _)| level);
                    let label = level_location(&snapshot, local, &level);
                    let host = h.name.clone();
                    if !moves
                        .iter()
                        .any(|m| m.0 == label && m.1 == name && m.2 == host)
                    {
                        moves.push((label, name.to_owned(), host));
                    }
                }
            }
        }
        for (label, name, host) in moves {
            let found = self
                .items
                .iter_mut()
                .find(|i| i.kind == ItemKind::Variable && i.name == name && i.location == label);
            match found {
                Some(i) if i.redirects.contains(&host) => {}
                Some(i) => i.redirects.push(host),
                None => self.items.push(PlanItem {
                    kind: ItemKind::Variable,
                    action: Action::Update,
                    name,
                    new_name: None,
                    location: label,
                    reason: Reason::RedirectsHosts,
                    changes: Vec::new(),
                    path: None,
                    detail: None,
                    redirects: vec![host],
                }),
            }
        }
        sent
    }

    fn blocking(&self) -> Vec<Text> {
        let mut out = Vec::new();
        let r = &self.result;
        if r.nodes.len() > MAX_NODES {
            out.push(crate::text!(
                "errors.dataTransfer.wouldHaveTooManyNodes",
                "there would be {count} hosts, requests, commands and collections (max {max})",
                count = r.nodes.len(),
                max = MAX_NODES
            ));
        }
        if r.projects.len() > format::MAX_PROJECTS {
            out.push(crate::text!(
                "errors.dataTransfer.wouldHaveTooManyProjects",
                "there would be {count} projects (max {max})",
                count = r.projects.len(),
                max = format::MAX_PROJECTS
            ));
        }
        if r.keys.len() > format::MAX_KEYS {
            out.push(crate::text!(
                "errors.dataTransfer.wouldHaveTooManyKeys",
                "there would be {count} SSH keys (max {max})",
                count = r.keys.len(),
                max = format::MAX_KEYS
            ));
        }
        if r.variables.len() > MAX_VARIABLES {
            out.push(crate::text!(
                "errors.dataTransfer.wouldHaveTooManyGlobals",
                "there would be {count} global variables (max {max})",
                count = r.variables.len(),
                max = MAX_VARIABLES
            ));
        }
        for p in &r.projects {
            if p.variables.len() > MAX_VARIABLES {
                out.push(crate::text!(
                    "errors.dataTransfer.projectWouldHaveTooManyVariables",
                    "{project} would have {count} variables (max {max})",
                    project = &p.name,
                    count = p.variables.len(),
                    max = MAX_VARIABLES
                ));
            }
            if p.environments.len() > MAX_ENVIRONMENTS {
                out.push(crate::text!(
                    "errors.config.tooManyEnvironments",
                    "a project holds at most {max} environments",
                    max = MAX_ENVIRONMENTS
                ));
            }
            for e in &p.environments {
                if e.variables.len() > MAX_VARIABLES {
                    out.push(crate::text!(
                        "errors.dataTransfer.projectWouldHaveTooManyVariables",
                        "{project} would have {count} variables (max {max})",
                        project = format!("{} / {}", p.name, e.name),
                        count = e.variables.len(),
                        max = MAX_VARIABLES
                    ));
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
        let lists = std::iter::once(&r.variables)
            .chain(r.projects.iter().map(|p| &p.variables))
            .chain(
                r.projects
                    .iter()
                    .flat_map(|p| p.environments.iter().map(|e| &e.variables)),
            );
        for list in lists {
            if let Err(e) = validate::variables(list) {
                out.push(e.text());
            }
        }
        if let Err(e) = validate::structure(r) {
            out.push(if e.key == Some("errors.config.structureTooDeep") {
                crate::text!(
                    "errors.dataTransfer.wouldBeTooDeep",
                    "a collection would be nested deeper than {max} levels",
                    max = MAX_DEPTH
                )
            } else {
                crate::text!(
                    "errors.dataTransfer.wouldBeInconsistent",
                    "the result would not be consistent ({error})",
                    error = e
                )
            });
        }
        out.extend(jumps::blocking(self.ctx.local, r));
        out
    }

    /// Secret variables the placed hosts and requests use that have no value here, without an
    /// environment and under each environment of their project (environment winners only
    /// there, so a project or global secret is listed once); and names no layer defines,
    /// environments included. For a host only its secret fields count; a request may send a
    /// secret from any value it resolves.
    fn secrets(&self) -> (Vec<NeedsSecret>, Vec<Undefined>) {
        let mut needs: Vec<NeedsSecret> = Vec::new();
        let mut undefined: Vec<Undefined> = Vec::new();
        let deleted: HashSet<&VarAccount> = self.keychain.variables.iter().collect();
        let mut known: HashMap<VarAccount, bool> = HashMap::new();
        for t in self.touched.iter().filter(|t| t.slot == Slot::Node) {
            let (project_id, names, secret_fields, request) = match self.result.node(&t.id) {
                Some(Node::Host(h)) => {
                    let secret_fields: Vec<&str> = match &h.auth {
                        AuthMethod::Password { password } => password.iter().collect(),
                        AuthMethod::Key { passphrase, .. } => passphrase.iter().collect(),
                        AuthMethod::Agent => Vec::new(),
                    }
                    .into_iter()
                    .filter_map(|t| crate::vars::single_reference(t))
                    .collect();
                    let mut names: Vec<&str> = Vec::new();
                    for name in references(h) {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                    (h.project_id.as_deref(), names, Some(secret_fields), false)
                }
                Some(Node::Request(r)) => (
                    r.project_id.as_deref(),
                    request_references(&r.definition, false),
                    None,
                    true,
                ),
                _ => continue,
            };
            let count = |host: &mut usize, req: &mut usize| {
                if request {
                    *req += 1;
                } else {
                    *host += 1;
                }
            };
            let project = project_id.and_then(|p| self.result.project(p));
            for env in environments_of(&self.result, project_id) {
                let layers = Layers::of(&self.result, project, env);
                for &name in &names {
                    let Some((level, v)) = layers.lookup(name) else {
                        let in_env = project.is_some_and(|p| {
                            p.environments
                                .iter()
                                .any(|e| e.variables.iter().any(|v| v.name == name))
                        });
                        if env.is_none() && !in_env {
                            match undefined.iter_mut().find(|u| u.name == name) {
                                Some(u) => count(&mut u.host_count, &mut u.request_count),
                                None => {
                                    let mut u = Undefined {
                                        name: name.to_owned(),
                                        host_count: 0,
                                        request_count: 0,
                                    };
                                    count(&mut u.host_count, &mut u.request_count);
                                    undefined.push(u);
                                }
                            }
                        }
                        continue;
                    };
                    let counted = secret_fields.as_ref().is_none_or(|f| f.contains(&name));
                    if v.kind != VariableKind::Secret || !counted {
                        continue;
                    }
                    let project_name = || project.map(|p| p.name.clone()).unwrap_or_default();
                    let (owner, scope) = match (&level, env) {
                        (Level::Global, None) => (Owner::Global, SecretScope::Global),
                        (Level::Project(id), None) => (
                            Owner::Project(id),
                            SecretScope::Project {
                                project_id: id.clone(),
                                project_name: project_name(),
                            },
                        ),
                        (Level::Environment(id), Some(e)) => (
                            Owner::Environment(project_id.unwrap_or_default(), id),
                            SecretScope::Environment {
                                project_id: project_id.unwrap_or_default().to_owned(),
                                project_name: project_name(),
                                environment_id: id.clone(),
                                environment_name: e.name.clone(),
                            },
                        ),
                        _ => continue,
                    };
                    let account = owner.account(name);
                    let has = !self.is_fresh(&account)
                        && !deleted.contains(&account)
                        && *known
                            .entry(account.clone())
                            .or_insert_with(|| (self.ctx.has_value)(&account));
                    if has {
                        continue;
                    }
                    match needs
                        .iter_mut()
                        .find(|n| n.scope == scope && n.name == name)
                    {
                        Some(n) => count(&mut n.host_count, &mut n.request_count),
                        None => {
                            let mut n = NeedsSecret {
                                scope,
                                name: name.to_owned(),
                                host_count: 0,
                                request_count: 0,
                            };
                            count(&mut n.host_count, &mut n.request_count);
                            needs.push(n);
                        }
                    }
                }
            }
        }
        (needs, undefined)
    }

    /// The request's secrets that would go to an origin they do not go to today, or by another
    /// route (new request, new origin, another host to send through, or another secret
    /// variable), per environment; same rules as hosts.
    #[allow(clippy::too_many_arguments)]
    fn request_sent(
        &self,
        node: &Node,
        r: &Request,
        links: &Links<'_>,
        local_links: &Links<'_>,
        places: &Places<'_>,
        deleted: &HashSet<VarAccount>,
        sent: &mut Vec<SecretSent>,
    ) {
        let (local, result) = (self.ctx.local, places.result);
        let before = local.request(&r.id);
        for env in environments_of(result, r.project_id.as_deref()) {
            let Some((to, accounts)) = request_target(result, links, r, env) else {
                continue;
            };
            let old = before.and_then(|l| {
                let le = same_environment(local, l.project_id.as_deref(), env)?;
                request_target(local, local_links, l, le)
            });
            for account in accounts {
                let same = old
                    .as_ref()
                    .is_some_and(|(from, had)| from.same_as(&to) && had.contains(&account));
                if !same
                    && !self.is_fresh(&account)
                    && !deleted.contains(&account)
                    && (self.ctx.has_value)(&account)
                {
                    sent.push(SecretSent {
                        kind: SentBy::Request,
                        host: r.name.clone(),
                        location: places.result(node),
                        environment: env.map(|e| e.name.clone()),
                        variable: account.name.clone(),
                        from: old.as_ref().map(|(from, _)| from.clone()),
                        to: to.clone(),
                    });
                }
            }
        }
    }
}

/// No environment, then each environment of the project `project_id` in `cfg`.
fn environments_of<'c>(
    cfg: &'c ConfigFile,
    project_id: Option<&str>,
) -> Vec<Option<&'c Environment>> {
    let project = project_id.and_then(|p| cfg.project(p));
    std::iter::once(None)
        .chain(
            project
                .into_iter()
                .flat_map(|p| p.environments.iter().map(Some)),
        )
        .collect()
}

/// The environment with `env`'s id in the local project `project_id`: `Some(None)` for no
/// environment, `None` when the local project does not have it.
fn same_environment<'c>(
    local: &'c ConfigFile,
    project_id: Option<&str>,
    env: Option<&Environment>,
) -> Option<Option<&'c Environment>> {
    let Some(e) = env else {
        return Some(None);
    };
    let project = project_id.and_then(|p| local.project(p))?;
    project.environment(&e.id).map(Some)
}

/// Where a request sends, by which route, and the secret variable accounts it sends. `None` when
/// it does not resolve, or when the host it is sent through cannot be reached: nothing is sent.
fn request_target<'c>(
    cfg: &'c ConfigFile,
    links: &Links<'c>,
    r: &Request,
    env: Option<&Environment>,
) -> Option<(Destination, Vec<VarAccount>)> {
    let project = r.project_id.as_deref().and_then(|p| cfg.project(p));
    let resolved = resolve_request(&r.definition, Layers::of(cfg, project, env)).ok()?;
    let address = crate::http::target::origin_of(&resolved.url)?;
    let via = match r.definition.via_host_id.as_deref() {
        Some(id) => {
            let host = cfg.host(id).filter(|h| h.project_id == r.project_id)?;
            let mut route = links.route(host)?;
            route.push(host);
            hops(cfg, &route, env)?
        }
        None => Vec::new(),
    };
    let project_id = r.project_id.as_deref().unwrap_or_default();
    let mut accounts: Vec<VarAccount> = Vec::new();
    for s in resolved.secret_refs() {
        let owner = match &s.level {
            Level::Global => Owner::Global,
            Level::Project(id) => Owner::Project(id),
            Level::Environment(id) => Owner::Environment(project_id, id),
        };
        let account = owner.account(&s.name);
        if !accounts.contains(&account) {
            accounts.push(account);
        }
    }
    Some((Destination { address, via }, accounts))
}

/// The connections a host can be opened as: without an environment, then under each
/// environment of its project in `cfg`.
fn connections<'c>(cfg: &'c ConfigFile, h: &Host) -> Vec<Option<&'c Environment>> {
    environments_of(cfg, h.project_id.as_deref())
}

/// The local host `l` under the environment with `env`'s id, when its project has it here.
fn same_connection<'c>(
    local: &'c ConfigFile,
    l: &'c Host,
    env: Option<&Environment>,
) -> Option<(&'c Host, Option<&'c Environment>)> {
    let Some(e) = env else {
        return Some((l, None));
    };
    let project = l.project_id.as_deref().and_then(|p| local.project(p))?;
    project.environment(&e.id).map(|le| (l, Some(le)))
}

/// `env` is one of the environments of `h`'s project in `cfg`.
fn layers_in<'c>(cfg: &'c ConfigFile, h: &Host, env: Option<&'c Environment>) -> Layers<'c> {
    let project = h.project_id.as_deref().and_then(|p| cfg.project(p));
    Layers::of(cfg, project, env)
}

/// `user@host:port` from plain values only (the resolver refuses a secret in those fields).
fn target(cfg: &ConfigFile, h: &Host, env: Option<&Environment>) -> Option<String> {
    let r = resolve_host(h, layers_in(cfg, h, env));
    Some(format!("{}@{}:{}", r.username?, r.hostname?, r.port?))
}

/// The address and route a host connects by, `None` when connecting is refused or an address
/// does not resolve. A jump host resolves under the environment of the host it serves.
fn destination<'c>(
    cfg: &'c ConfigFile,
    links: &Links<'c>,
    h: &'c Host,
    env: Option<&Environment>,
) -> Option<Destination> {
    let address = target(cfg, h, env)?;
    let via = hops(cfg, &links.route(h)?, env)?;
    Some(Destination { address, via })
}

fn hops(cfg: &ConfigFile, route: &[&Host], env: Option<&Environment>) -> Option<Vec<Hop>> {
    route
        .iter()
        .map(|j| {
            Some(Hop {
                id: j.id.clone(),
                name: j.name.clone(),
                address: target(cfg, j, env)?,
            })
        })
        .collect()
}

/// The secret variable account a host's password field sends, if any. A key passphrase only
/// unlocks a local file and is never sent.
fn password_account(cfg: &ConfigFile, h: &Host, env: Option<&Environment>) -> Option<VarAccount> {
    let AuthMethod::Password { password: Some(t) } = &h.auth else {
        return None;
    };
    let name = crate::vars::single_reference(t)?;
    let (level, v) = layers_in(cfg, h, env).lookup(name)?;
    if v.kind != VariableKind::Secret {
        return None;
    }
    let project = h.project_id.as_deref().unwrap_or_default();
    let owner = match &level {
        Level::Global => Owner::Global,
        Level::Project(id) => Owner::Project(id),
        Level::Environment(id) => Owner::Environment(project, id),
    };
    Some(owner.account(name))
}

/// Which layer defines `name` for `h` and its plain value.
fn winner(
    cfg: &ConfigFile,
    h: &Host,
    env: Option<&Environment>,
    name: &str,
) -> Option<(Level, Option<String>)> {
    let (level, v) = layers_in(cfg, h, env).lookup(name)?;
    Some((level, v.value.clone()))
}

/// The location of a variable item of that layer: `["Global"]`, `[project]` or
/// `[project, environment]`, by the names of the result (else of the local data).
fn level_location(result: &ConfigFile, local: &ConfigFile, level: &Level) -> Vec<String> {
    let projects = || result.projects.iter().chain(&local.projects);
    match level {
        Level::Global => vec!["Global".to_owned()],
        Level::Project(id) => vec![
            projects()
                .find(|p| &p.id == id)
                .map(|p| p.name.clone())
                .unwrap_or_default(),
        ],
        Level::Environment(id) => projects()
            .find_map(|p| {
                p.environment(id)
                    .map(|e| vec![p.name.clone(), e.name.clone()])
            })
            .unwrap_or_default(),
    }
}

fn address_references(h: &Host) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for t in [&h.hostname, &h.port, &h.username] {
        for s in crate::vars::parse(t).unwrap_or_default() {
            if let crate::vars::Segment::Reference(r) = s
                && !out.contains(&r)
            {
                out.push(r);
            }
        }
    }
    out
}

fn set_id(node: &mut Node, id: &str) {
    node.set_id(id.to_owned());
}

/// Lowercased names per (project, parent).
type SiblingNames = HashMap<(Option<String>, Option<String>), HashSet<String>>;

/// One name set per node kind: a host may share a collection's or a request's name.
#[derive(Default)]
struct NodeNames {
    collections: SiblingNames,
    hosts: SiblingNames,
    requests: SiblingNames,
    commands: SiblingNames,
}

impl NodeNames {
    fn of(&mut self, n: &Node) -> &mut HashSet<String> {
        let names = match n {
            Node::Collection(_) => &mut self.collections,
            Node::Host(_) => &mut self.hosts,
            Node::Request(_) => &mut self.requests,
            Node::Command(_) => &mut self.commands,
        };
        names
            .entry((
                n.project_id().map(str::to_owned),
                n.parent_id().map(str::to_owned),
            ))
            .or_default()
    }
}

struct Places<'a> {
    local: &'a ConfigFile,
    local_index: HashMap<&'a str, usize>,
    result: &'a ConfigFile,
    result_index: HashMap<&'a str, usize>,
}

impl<'a> Places<'a> {
    fn new(local: &'a ConfigFile, result: &'a ConfigFile) -> Self {
        Self {
            local,
            local_index: index(local),
            result,
            result_index: index(result),
        }
    }

    fn local(&self, n: &Node) -> Vec<String> {
        place(self.local, &self.local_index, n.project_id(), n.parent_id())
    }

    fn result(&self, n: &Node) -> Vec<String> {
        place(
            self.result,
            &self.result_index,
            n.project_id(),
            n.parent_id(),
        )
    }
}

fn group(item: &PlanItem) -> u8 {
    match (item.action, item.reason) {
        (Action::Update, _) => 0,
        (Action::Copy, _) => 1,
        (Action::Rename, _) => 2,
        (Action::Remove, _) => 3,
        (Action::Skip, Reason::KeyFileMissing | Reason::KeyFileMismatch) => 5,
        (Action::Skip, _) => 4,
    }
}

/// Whether `t` of `host` resolves to another target with the variables of `after` than with
/// those of `before`, under no environment or any environment of the host's project. An
/// environment that exists on one side only compares against no environment layer: changed.
fn target_moved(
    before: &ConfigFile,
    after: &ConfigFile,
    host: &Host,
    t: &crate::config::Tunnel,
) -> bool {
    use crate::vars::{Layers, resolve_forward};
    fn project<'a>(cfg: &'a ConfigFile, id: Option<&str>) -> Option<&'a Project> {
        id.and_then(|id| cfg.projects.iter().find(|p| p.id == id))
    }
    let id = host.project_id.as_deref();
    let (old_project, new_project) = (project(before, id), project(after, id));
    let mut envs: Vec<Option<&str>> = vec![None];
    for p in [old_project, new_project].into_iter().flatten() {
        envs.extend(p.environments.iter().map(|e| Some(e.id.as_str())));
    }
    envs.iter().any(|env| {
        let at = |cfg: &ConfigFile, p: Option<&Project>| {
            let e = p.and_then(|p| env.and_then(|id| p.environments.iter().find(|e| e.id == id)));
            resolve_forward(t, Layers::of(cfg, p, e)).ok()
        };
        at(before, old_project) != at(after, new_project)
    })
}

/// The result of importing `ctx.file` with `strategy` into `ctx.local`, and how it reads.
pub fn plan(ctx: &Context<'_>, strategy: Strategy) -> Outcome {
    let mut b = Builder::new(ctx, strategy);
    b.globals();
    b.projects();
    b.nodes();
    b.remove_missing();
    let cascaded = b.cascade();
    b.via_hosts();
    b.jump_hosts();
    b.imported_tunnels();
    b.claims(&cascaded);
    b.report_touched(&cascaded);
    b.keys();

    let local_hosts: HashMap<&str, &Host> = ctx
        .local
        .nodes
        .iter()
        .filter_map(Node::as_host)
        .map(|h| (h.id.as_str(), h))
        .collect();
    let mut moved: Vec<String> = Vec::new();
    for h in b.result.nodes.iter().filter_map(Node::as_host) {
        if let Some(l) = local_hosts.get(h.id.as_str())
            && l.project_id != h.project_id
        {
            moved.push(h.id.clone());
        }
    }
    b.keychain.saved_hosts.extend(moved.iter().cloned());
    let whole: HashSet<String> = b.keychain.saved_hosts.iter().cloned().collect();
    b.keychain
        .saved_environments
        .retain(|(host, _)| !whole.contains(host));
    let removed: Vec<String> = b.removed_hosts.iter().map(|h| h.id.clone()).collect();
    let gone_envs: HashSet<&str> = b.removed_environments.iter().map(String::as_str).collect();
    let mut closing: Vec<&str> = Vec::new();
    for id in removed.iter().chain(&moved) {
        if ctx.connected.iter().any(|(h, _)| h == id) && !closing.contains(&id.as_str()) {
            closing.push(id);
        }
    }
    for (h, env) in ctx.connected {
        if env.as_deref().is_some_and(|e| gone_envs.contains(e)) && !closing.contains(&h.as_str()) {
            closing.push(h);
        }
    }
    // A jump host takes the hosts connected through it with it.
    let gone: HashSet<&str> = removed.iter().chain(&moved).map(String::as_str).collect();
    let links = Links::of(ctx.local);
    for (h, _) in ctx.connected {
        let route = local_hosts.get(h.as_str()).and_then(|l| links.route(l));
        if !closing.contains(&h.as_str())
            && route.is_some_and(|r| r.iter().any(|j| gone.contains(j.id.as_str())))
        {
            closing.push(h);
        }
    }
    let affected = closing
        .iter()
        .filter_map(|id| local_hosts.get(id).map(|h| h.name.clone()))
        .collect();
    let mut saved_hosts: HashSet<&str> = whole.iter().map(String::as_str).collect();
    saved_hosts.extend(
        b.keychain
            .saved_environments
            .iter()
            .map(|(h, _)| h.as_str()),
    );
    let saved_secret_hosts = saved_hosts.len();
    let environments = b
        .environment_rows
        .iter()
        .map(|(id, row)| EnvironmentRow {
            project: b
                .result
                .project(id)
                .or_else(|| ctx.local.project(id))
                .map(|p| p.name.clone())
                .unwrap_or_default(),
            ..row.clone()
        })
        .collect();
    let blocking = b.blocking();
    let missing_jump_hosts = b.missing_jump_hosts();
    let (needs_secret, undefined_variables) = b.secrets();
    let secrets_sent_to = b.redirects();

    let mut items = std::mem::take(&mut b.items);
    items.sort_by_key(group);
    let route_changes = items
        .iter()
        .flat_map(|i| i.changes.iter().map(move |c| (i, c)))
        .filter_map(|(i, c)| {
            let kind = match c.field {
                Field::JumpHost => SentBy::Host,
                Field::ViaHost => SentBy::Request,
                _ => return None,
            };
            Some(RouteChange {
                kind,
                host: i.name.clone(),
                location: i.location.clone(),
                from: c.from.clone(),
                to: c.to.clone(),
            })
        })
        .collect();
    let skipped: Vec<PlanItem> = items
        .iter()
        .filter(|i| i.action == Action::Skip)
        .take(MAX_ITEMS)
        .cloned()
        .collect();
    let more_items = items.len().saturating_sub(MAX_ITEMS);
    items.truncate(MAX_ITEMS);
    let rows = ItemKind::ALL.iter().map(|k| b.rows[k]).collect();
    let plan = ImportPlan {
        rows,
        items,
        more_items,
        saved_secret_hosts,
        removed_host_ids: removed,
        moved_host_ids: moved,
        affected_connected_hosts: affected,
        secret_values_deleted: b.secret_values_deleted,
        needs_secret,
        undefined_variables,
        environments,
        removed_environment_ids: b.removed_environments.clone(),
        secrets_sent_to,
        missing_jump_hosts,
        route_changes,
        blocking,
    };
    Outcome {
        plan,
        result: b.result,
        keychain: b.keychain,
        renamed: b.renamed,
        skipped,
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
pub(super) mod tests;
