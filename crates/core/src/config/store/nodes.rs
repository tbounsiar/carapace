use std::collections::{HashMap, HashSet};

use super::super::jump;
use super::super::model::{
    AuthMethod, Collection, CommandInput, ConfigFile, Host, HostInput, Node, Request,
    RequestDefinition, SavedCommand, Tunnel, TunnelInput,
};
use super::super::validate::{self, MAX_DEPTH, MAX_NODES, collection_chain, same_name};
use super::{ConfigError, ConfigStore, new_id};

/// What a collection delete took out of the config, for keychain cleanup and closing
/// connections.
#[derive(Debug, Clone, PartialEq)]
pub struct Removed {
    pub collections: Vec<Collection>,
    pub hosts: Vec<Host>,
    pub requests: Vec<Request>,
    pub commands: Vec<SavedCommand>,
}

/// `nodes` is the moved node and its subtree, after the move.
#[derive(Debug, Clone, PartialEq)]
pub struct Moved {
    pub nodes: Vec<Node>,
    pub scope_changed: bool,
}

impl Moved {
    pub fn host_ids(&self) -> Vec<String> {
        self.nodes
            .iter()
            .filter_map(Node::as_host)
            .map(|h| h.id.clone())
            .collect()
    }
}

fn by_id(cfg: &ConfigFile) -> HashMap<&str, &Node> {
    cfg.nodes.iter().map(|n| (n.id(), n)).collect()
}

/// The project name, `None` for Home.
fn project_name<'a>(cfg: &'a ConfigFile, project_id: Option<&str>) -> Option<&'a str> {
    project_id
        .and_then(|p| cfg.project(p))
        .map(|p| p.name.as_str())
}

fn collection_taken_in(name: &str, target: Option<&str>) -> ConfigError {
    ConfigError::NameTaken(match target {
        Some(target) => crate::text!(
            "errors.config.collectionTakenIn",
            "a collection named \"{name}\" already exists in {target}",
            name = name,
            target = target
        ),
        None => crate::text!(
            "errors.config.collectionTakenInHome",
            "a collection named \"{name}\" already exists in Home",
            name = name
        ),
    })
}

fn host_taken_in(name: &str, target: Option<&str>) -> ConfigError {
    ConfigError::NameTaken(match target {
        Some(target) => crate::text!(
            "errors.config.hostTakenIn",
            "a host named \"{name}\" already exists in {target}",
            name = name,
            target = target
        ),
        None => crate::text!(
            "errors.config.hostTakenInHome",
            "a host named \"{name}\" already exists in Home",
            name = name
        ),
    })
}

fn request_taken_in(name: &str, target: Option<&str>) -> ConfigError {
    ConfigError::NameTaken(match target {
        Some(target) => crate::text!(
            "errors.config.requestTakenIn",
            "a request named \"{name}\" already exists in {target}",
            name = name,
            target = target
        ),
        None => crate::text!(
            "errors.config.requestTakenInHome",
            "a request named \"{name}\" already exists in Home",
            name = name
        ),
    })
}

fn command_taken_in(name: &str, target: Option<&str>) -> ConfigError {
    ConfigError::NameTaken(match target {
        Some(target) => crate::text!(
            "errors.config.commandTakenIn",
            "a command named \"{name}\" already exists in {target}",
            name = name,
            target = target
        ),
        None => crate::text!(
            "errors.config.commandTakenInHome",
            "a command named \"{name}\" already exists in Home",
            name = name
        ),
    })
}

/// Checks that `parent_id` can hold nodes of `project_id`; returns how many collections deep
/// that location is.
pub(super) fn location_depth(
    cfg: &ConfigFile,
    project_id: Option<&str>,
    parent_id: Option<&str>,
) -> Result<usize, ConfigError> {
    if let Some(p) = project_id
        && cfg.project(p).is_none()
    {
        return Err(ConfigError::NotFound("project"));
    }
    let Some(parent) = parent_id else {
        return Ok(0);
    };
    let node = cfg
        .node(parent)
        .ok_or(ConfigError::NotFound("collection"))?;
    if !node.is_collection() {
        return Err(ConfigError::InvalidInput(crate::text!(
            "errors.config.parentNotCollection",
            "the parent must be a collection"
        )));
    }
    if node.project_id() != project_id {
        return Err(ConfigError::InvalidInput(crate::text!(
            "errors.config.parentOtherScope",
            "the parent collection belongs to another scope"
        )));
    }
    collection_chain(&by_id(cfg), Some(parent))
        .map(|c| c.len())
        .ok_or(ConfigError::Corrupt)
}

pub(super) fn too_deep() -> ConfigError {
    ConfigError::InvalidInput(crate::text!(
        "errors.config.tooDeep",
        "collections can be nested {max} levels deep at most",
        max = MAX_DEPTH
    ))
}

pub(super) fn too_many_nodes() -> ConfigError {
    ConfigError::InvalidInput(crate::text!(
        "errors.config.tooManyNodes",
        "the configuration holds at most {max} hosts, requests, commands and collections",
        max = MAX_NODES
    ))
}

fn check_room(cfg: &ConfigFile) -> Result<(), ConfigError> {
    if cfg.nodes.len() >= MAX_NODES {
        return Err(too_many_nodes());
    }
    Ok(())
}

fn collection_taken(
    cfg: &ConfigFile,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    name: &str,
    except: Option<&str>,
) -> bool {
    cfg.nodes.iter().any(|n| {
        n.is_collection()
            && Some(n.id()) != except
            && n.project_id() == project_id
            && n.parent_id() == parent_id
            && same_name(n.name(), name)
    })
}

fn host_taken(
    cfg: &ConfigFile,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    name: &str,
    except: Option<&str>,
) -> bool {
    cfg.nodes.iter().filter_map(Node::as_host).any(|h| {
        Some(h.id.as_str()) != except
            && h.project_id.as_deref() == project_id
            && h.parent_id.as_deref() == parent_id
            && same_name(&h.name, name)
    })
}

fn request_taken(
    cfg: &ConfigFile,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    name: &str,
    except: Option<&str>,
) -> bool {
    cfg.nodes.iter().filter_map(Node::as_request).any(|r| {
        Some(r.id.as_str()) != except
            && r.project_id.as_deref() == project_id
            && r.parent_id.as_deref() == parent_id
            && same_name(&r.name, name)
    })
}

fn command_taken(
    cfg: &ConfigFile,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    name: &str,
    except: Option<&str>,
) -> bool {
    cfg.nodes.iter().filter_map(Node::as_command).any(|c| {
        Some(c.id.as_str()) != except
            && c.project_id.as_deref() == project_id
            && c.parent_id.as_deref() == parent_id
            && same_name(&c.name, name)
    })
}

/// The parent collection's name, else the project's; `None` for Home.
fn location_name<'a>(
    cfg: &'a ConfigFile,
    project_id: Option<&str>,
    parent_id: Option<&str>,
) -> Option<&'a str> {
    match parent_id.and_then(|p| cfg.node(p)) {
        Some(parent) => Some(parent.name()),
        None => project_name(cfg, project_id),
    }
}

fn collection_mut<'a>(
    cfg: &'a mut ConfigFile,
    id: &str,
) -> Result<&'a mut Collection, ConfigError> {
    cfg.nodes
        .iter_mut()
        .find_map(|n| match n {
            Node::Collection(c) if c.id == id => Some(c),
            _ => None,
        })
        .ok_or(ConfigError::NotFound("collection"))
}

fn host_mut<'a>(cfg: &'a mut ConfigFile, id: &str) -> Result<&'a mut Host, ConfigError> {
    cfg.nodes
        .iter_mut()
        .find_map(|n| match n {
            Node::Host(h) if h.id == id => Some(h),
            _ => None,
        })
        .ok_or(ConfigError::NotFound("host"))
}

/// Sets checked tunnels on the host. An input id that names one of the host's tunnels keeps it;
/// any other id, a repeated one, or none gets a new one.
fn replace_tunnels(host: &mut Host, checked: Vec<TunnelInput>) {
    let mut kept = HashSet::new();
    let tunnels = checked
        .into_iter()
        .map(|t| {
            let id = t
                .id
                .filter(|id| host.tunnels.iter().any(|s| &s.id == id) && kept.insert(id.clone()))
                .unwrap_or_else(new_id);
            Tunnel {
                id,
                label: t.label,
                local_port: t.local_port,
                remote_host: t.remote_host,
                remote_port: t.remote_port,
                start_at_connect: t.start_at_connect,
            }
        })
        .collect();
    host.tunnels = tunnels;
}

fn request_mut<'a>(cfg: &'a mut ConfigFile, id: &str) -> Result<&'a mut Request, ConfigError> {
    cfg.nodes
        .iter_mut()
        .find_map(|n| match n {
            Node::Request(r) if r.id == id => Some(r),
            _ => None,
        })
        .ok_or(ConfigError::NotFound("request"))
}

fn command_mut<'a>(cfg: &'a mut ConfigFile, id: &str) -> Result<&'a mut SavedCommand, ConfigError> {
    cfg.nodes
        .iter_mut()
        .find_map(|n| match n {
            Node::Command(c) if c.id == id => Some(c),
            _ => None,
        })
        .ok_or(ConfigError::NotFound("command"))
}

/// Applies the move to `cfg`; the bool is false for a move to the current location.
fn apply_move(
    cfg: &mut ConfigFile,
    node_id: &str,
    project_id: Option<&str>,
    parent_id: Option<&str>,
) -> Result<(Moved, bool), ConfigError> {
    let node = cfg
        .node(node_id)
        .ok_or(ConfigError::NotFound("node"))?
        .clone();
    let depth = location_depth(cfg, project_id, parent_id)?;
    let subtree: Vec<Node> = cfg.subtree(node_id).into_iter().cloned().collect();
    if node.project_id() == project_id && node.parent_id() == parent_id {
        let moved = Moved {
            nodes: subtree,
            scope_changed: false,
        };
        return Ok((moved, false));
    }
    let ids: HashSet<&str> = subtree.iter().map(Node::id).collect();
    let map = by_id(cfg);
    let target_chain = collection_chain(&map, parent_id).ok_or(ConfigError::Corrupt)?;
    if target_chain.iter().any(|c| c.id() == node_id) {
        return Err(ConfigError::InvalidInput(crate::text!(
            "errors.config.moveIntoItself",
            "a collection cannot be moved into itself or one of its collections"
        )));
    }
    let height = subtree
        .iter()
        .filter(|n| n.is_collection())
        .filter_map(|n| collection_chain(&map, Some(n.id())))
        .filter_map(|chain| chain.iter().position(|c| c.id() == node_id).map(|i| i + 1))
        .max()
        .unwrap_or(0);
    if depth + height > MAX_DEPTH {
        return Err(too_deep());
    }
    // Only the moved node changes parent: the nodes below it keep their siblings, which move
    // with them.
    match &node {
        Node::Collection(c)
            if collection_taken(cfg, project_id, parent_id, &c.name, Some(node_id)) =>
        {
            let target = location_name(cfg, project_id, parent_id);
            return Err(collection_taken_in(&c.name, target));
        }
        Node::Host(h) if host_taken(cfg, project_id, parent_id, &h.name, Some(node_id)) => {
            let target = location_name(cfg, project_id, parent_id);
            return Err(host_taken_in(&h.name, target));
        }
        Node::Request(r) if request_taken(cfg, project_id, parent_id, &r.name, Some(node_id)) => {
            let target = location_name(cfg, project_id, parent_id);
            return Err(request_taken_in(&r.name, target));
        }
        Node::Command(c) if command_taken(cfg, project_id, parent_id, &c.name, Some(node_id)) => {
            let target = location_name(cfg, project_id, parent_id);
            return Err(command_taken_in(&c.name, target));
        }
        _ => {}
    }
    let scope_changed = node.project_id() != project_id;
    let ids: HashSet<String> = ids.into_iter().map(str::to_owned).collect();
    let target_project = project_id.map(str::to_owned);
    for n in &mut cfg.nodes {
        if n.id() == node_id {
            n.set_location(target_project.clone(), parent_id.map(str::to_owned));
        } else if ids.contains(n.id()) {
            let parent = n.parent_id().map(str::to_owned);
            n.set_location(target_project.clone(), parent);
        }
    }
    let nodes = cfg.subtree(node_id).into_iter().cloned().collect();
    let moved = Moved {
        nodes,
        scope_changed,
    };
    Ok((moved, true))
}

impl ConfigStore {
    pub fn create_collection(
        &self,
        project_id: Option<&str>,
        parent_id: Option<&str>,
        name: &str,
    ) -> Result<Collection, ConfigError> {
        let name = validate::name(name)?;
        self.mutate(|cfg| {
            let depth = location_depth(cfg, project_id, parent_id)?;
            if depth + 1 > MAX_DEPTH {
                return Err(too_deep());
            }
            check_room(cfg)?;
            if collection_taken(cfg, project_id, parent_id, &name, None) {
                return Err(ConfigError::Conflict("collection"));
            }
            let c = Collection {
                id: new_id(),
                name,
                project_id: project_id.map(str::to_owned),
                parent_id: parent_id.map(str::to_owned),
            };
            cfg.nodes.push(Node::Collection(c.clone()));
            Ok(c)
        })
    }

    /// Renaming to the exact current name changes nothing and does not rewrite the file.
    pub fn rename_collection(
        &self,
        collection_id: &str,
        name: &str,
    ) -> Result<Collection, ConfigError> {
        let name = validate::name(name)?;
        self.transact(|cfg| {
            let c = collection_mut(cfg, collection_id)?.clone();
            if c.name == name {
                return Ok((c, false));
            }
            if collection_taken(
                cfg,
                c.project_id.as_deref(),
                c.parent_id.as_deref(),
                &name,
                Some(collection_id),
            ) {
                return Err(ConfigError::Conflict("collection"));
            }
            let c = collection_mut(cfg, collection_id)?;
            c.name = name;
            Ok((c.clone(), true))
        })
    }

    /// Removes the collection and everything below it.
    pub fn delete_collection(&self, collection_id: &str) -> Result<Removed, ConfigError> {
        self.mutate(|cfg| {
            collection_mut(cfg, collection_id)?;
            let ids: HashSet<String> = cfg
                .subtree(collection_id)
                .into_iter()
                .map(|n| n.id().to_owned())
                .collect();
            let (gone, kept): (Vec<Node>, Vec<Node>) = std::mem::take(&mut cfg.nodes)
                .into_iter()
                .partition(|n| ids.contains(n.id()));
            cfg.nodes = kept;
            let mut removed = Removed {
                collections: Vec::new(),
                hosts: Vec::new(),
                requests: Vec::new(),
                commands: Vec::new(),
            };
            for n in gone {
                match n {
                    Node::Collection(c) => removed.collections.push(c),
                    Node::Host(h) => removed.hosts.push(h),
                    Node::Request(r) => removed.requests.push(r),
                    Node::Command(c) => removed.commands.push(c),
                }
            }
            Ok(removed)
        })
    }

    pub fn create_host(
        &self,
        project_id: Option<&str>,
        parent_id: Option<&str>,
        input: &HostInput,
    ) -> Result<Host, ConfigError> {
        let v = validate::host(input)?;
        self.mutate(|cfg| {
            location_depth(cfg, project_id, parent_id)?;
            check_room(cfg)?;
            if host_taken(cfg, project_id, parent_id, &v.name, None) {
                return Err(ConfigError::Conflict("host"));
            }
            if let Some(jump) = &v.jump_host_id {
                jump::validate(cfg, project_id, "", jump)?;
            }
            let host = Host {
                id: new_id(),
                name: v.name,
                project_id: project_id.map(str::to_owned),
                parent_id: parent_id.map(str::to_owned),
                hostname: v.hostname,
                port: v.port,
                username: v.username,
                auth: v.auth,
                jump_host_id: v.jump_host_id,
                tunnels: Vec::new(),
            };
            cfg.nodes.push(Node::Host(host.clone()));
            Ok(host)
        })
    }

    pub fn update_host(&self, host_id: &str, input: &HostInput) -> Result<Host, ConfigError> {
        let v = validate::host(input)?;
        self.mutate(|cfg| {
            let h = host_mut(cfg, host_id)?;
            let (project, parent) = (h.project_id.clone(), h.parent_id.clone());
            let jump_changed = h.jump_host_id != v.jump_host_id;
            if host_taken(
                cfg,
                project.as_deref(),
                parent.as_deref(),
                &v.name,
                Some(host_id),
            ) {
                return Err(ConfigError::Conflict("host"));
            }
            // Checked only when it changes: a host whose jump host was deleted since still saves
            // its other edits, and connecting is refused.
            if jump_changed && let Some(jump) = &v.jump_host_id {
                jump::validate(cfg, project.as_deref(), host_id, jump)?;
            }
            let host = host_mut(cfg, host_id)?;
            host.name = v.name;
            host.hostname = v.hostname;
            host.port = v.port;
            host.username = v.username;
            host.auth = v.auth;
            host.jump_host_id = v.jump_host_id;
            Ok(host.clone())
        })
    }

    /// Changes the authentication only, on the host as saved now.
    pub fn set_host_auth(&self, host_id: &str, auth: AuthMethod) -> Result<Host, ConfigError> {
        self.mutate(|cfg| {
            let host = host_mut(cfg, host_id)?;
            host.auth = validate::host(&HostInput {
                name: host.name.clone(),
                hostname: host.hostname.clone(),
                port: host.port.clone(),
                username: host.username.clone(),
                auth,
                jump_host_id: host.jump_host_id.clone(),
            })?
            .auth;
            Ok(host.clone())
        })
    }

    /// Replaces the host's tunnels. An input id that names one of the host's tunnels keeps it;
    /// any other id, or none, gets a new one.
    pub fn set_tunnels(&self, host_id: &str, input: &[TunnelInput]) -> Result<Host, ConfigError> {
        let checked = validate::tunnels(input)?;
        self.mutate(|cfg| {
            let host = host_mut(cfg, host_id)?;
            replace_tunnels(host, checked);
            Ok(host.clone())
        })
    }

    /// Applies `change` to the host's tunnels as saved, then saves the result as
    /// [`Self::set_tunnels`] does, under one lock: two quick edits never lose one another.
    pub fn edit_tunnels(
        &self,
        host_id: &str,
        change: impl FnOnce(&mut Vec<TunnelInput>) -> Result<(), ConfigError>,
    ) -> Result<Host, ConfigError> {
        self.mutate(|cfg| {
            let host = host_mut(cfg, host_id)?;
            let mut list: Vec<TunnelInput> = host.tunnels.iter().map(TunnelInput::from).collect();
            change(&mut list)?;
            replace_tunnels(host, validate::tunnels(&list)?);
            Ok(host.clone())
        })
    }

    pub fn delete_host(&self, host_id: &str) -> Result<Host, ConfigError> {
        self.mutate(|cfg| {
            let i = cfg
                .nodes
                .iter()
                .position(|n| n.as_host().is_some_and(|h| h.id == host_id))
                .ok_or(ConfigError::NotFound("host"))?;
            match cfg.nodes.remove(i) {
                Node::Host(h) => Ok(h),
                _ => Err(ConfigError::NotFound("host")),
            }
        })
    }

    /// `definition` absent: GET, empty URL, default settings.
    pub fn create_request(
        &self,
        project_id: Option<&str>,
        parent_id: Option<&str>,
        name: &str,
        definition: Option<&RequestDefinition>,
    ) -> Result<Request, ConfigError> {
        let name = validate::name(name)?;
        let definition = definition.cloned().unwrap_or_default();
        validate::request_definition(&definition)?;
        self.mutate(|cfg| {
            location_depth(cfg, project_id, parent_id)?;
            check_room(cfg)?;
            if request_taken(cfg, project_id, parent_id, &name, None) {
                return Err(ConfigError::Conflict("request"));
            }
            if let Some(via) = &definition.via_host_id {
                validate::via_host(cfg, project_id, via)?;
            }
            let request = Request {
                id: new_id(),
                name,
                project_id: project_id.map(str::to_owned),
                parent_id: parent_id.map(str::to_owned),
                definition,
            };
            cfg.nodes.push(Node::Request(request.clone()));
            Ok(request)
        })
    }

    /// An unchanged definition does not rewrite the file.
    pub fn update_request(
        &self,
        request_id: &str,
        definition: &RequestDefinition,
    ) -> Result<Request, ConfigError> {
        validate::request_definition(definition)?;
        self.transact(|cfg| {
            let r = request_mut(cfg, request_id)?;
            // Checked only when it changes: a request whose host was deleted since still saves
            // its other edits, and the send refuses it.
            if r.definition.via_host_id != definition.via_host_id
                && let Some(via) = &definition.via_host_id
            {
                let project_id = r.project_id.clone();
                validate::via_host(cfg, project_id.as_deref(), via)?;
            }
            let r = request_mut(cfg, request_id)?;
            let changed = r.definition != *definition;
            r.definition = definition.clone();
            Ok((r.clone(), changed))
        })
    }

    /// Renaming to the exact current name changes nothing and does not rewrite the file.
    pub fn rename_request(&self, request_id: &str, name: &str) -> Result<Request, ConfigError> {
        let name = validate::name(name)?;
        self.transact(|cfg| {
            let r = request_mut(cfg, request_id)?.clone();
            if r.name == name {
                return Ok((r, false));
            }
            if request_taken(
                cfg,
                r.project_id.as_deref(),
                r.parent_id.as_deref(),
                &name,
                Some(request_id),
            ) {
                return Err(ConfigError::Conflict("request"));
            }
            let r = request_mut(cfg, request_id)?;
            r.name = name;
            Ok((r.clone(), true))
        })
    }

    /// A copy of the saved request, with a new id, next to it.
    pub fn duplicate_request(&self, request_id: &str, name: &str) -> Result<Request, ConfigError> {
        let name = validate::name(name)?;
        self.mutate(|cfg| {
            let source = request_mut(cfg, request_id)?.clone();
            check_room(cfg)?;
            let (project, parent) = (source.project_id.as_deref(), source.parent_id.as_deref());
            if request_taken(cfg, project, parent, &name, None) {
                return Err(ConfigError::Conflict("request"));
            }
            let copy = Request {
                id: new_id(),
                name,
                ..source
            };
            cfg.nodes.push(Node::Request(copy.clone()));
            Ok(copy)
        })
    }

    pub fn delete_request(&self, request_id: &str) -> Result<Request, ConfigError> {
        self.mutate(|cfg| {
            let i = cfg
                .nodes
                .iter()
                .position(|n| n.as_request().is_some_and(|r| r.id == request_id))
                .ok_or(ConfigError::NotFound("request"))?;
            match cfg.nodes.remove(i) {
                Node::Request(r) => Ok(r),
                _ => Err(ConfigError::NotFound("request")),
            }
        })
    }

    /// Refused when the text uses a variable that is secret somewhere in the scope; checked
    /// under the store lock, on the variables as saved.
    pub fn create_command(
        &self,
        project_id: Option<&str>,
        parent_id: Option<&str>,
        input: &CommandInput,
    ) -> Result<SavedCommand, ConfigError> {
        let input = validate::command(input)?;
        self.mutate(|cfg| {
            location_depth(cfg, project_id, parent_id)?;
            check_room(cfg)?;
            validate::command_secrets(cfg, project_id, &input.text)?;
            if command_taken(cfg, project_id, parent_id, &input.name, None) {
                return Err(ConfigError::Conflict("command"));
            }
            let command = SavedCommand {
                id: new_id(),
                name: input.name,
                project_id: project_id.map(str::to_owned),
                parent_id: parent_id.map(str::to_owned),
                text: input.text,
                description: input.description,
            };
            cfg.nodes.push(Node::Command(command.clone()));
            Ok(command)
        })
    }

    /// Replaces the name, the text and the description. No change does not rewrite the file.
    pub fn update_command(
        &self,
        command_id: &str,
        input: &CommandInput,
    ) -> Result<SavedCommand, ConfigError> {
        let input = validate::command(input)?;
        self.transact(|cfg| {
            let before = command_mut(cfg, command_id)?.clone();
            let (project, parent) = (before.project_id.as_deref(), before.parent_id.as_deref());
            validate::command_secrets(cfg, project, &input.text)?;
            if command_taken(cfg, project, parent, &input.name, Some(command_id)) {
                return Err(ConfigError::Conflict("command"));
            }
            let after = SavedCommand {
                name: input.name,
                text: input.text,
                description: input.description,
                ..before.clone()
            };
            *command_mut(cfg, command_id)? = after.clone();
            let changed = after != before;
            Ok((after, changed))
        })
    }

    /// A copy of the saved command, with a new id, next to it.
    pub fn duplicate_command(
        &self,
        command_id: &str,
        name: &str,
    ) -> Result<SavedCommand, ConfigError> {
        self.mutate(|cfg| {
            let source = command_mut(cfg, command_id)?.clone();
            let name = validate::name(&crate::commands::clean_line(name))?;
            check_room(cfg)?;
            let (project, parent) = (source.project_id.as_deref(), source.parent_id.as_deref());
            validate::command_secrets(cfg, project, &source.text)?;
            if command_taken(cfg, project, parent, &name, None) {
                return Err(ConfigError::Conflict("command"));
            }
            let copy = SavedCommand {
                id: new_id(),
                name,
                ..source
            };
            cfg.nodes.push(Node::Command(copy.clone()));
            Ok(copy)
        })
    }

    pub fn delete_command(&self, command_id: &str) -> Result<SavedCommand, ConfigError> {
        self.mutate(|cfg| {
            let command = command_mut(cfg, command_id)?.clone();
            cfg.nodes.retain(|n| n.id() != command_id);
            Ok(command)
        })
    }

    /// Validates a move without saving it.
    pub fn plan_move(
        &self,
        node_id: &str,
        project_id: Option<&str>,
        parent_id: Option<&str>,
    ) -> Result<Moved, ConfigError> {
        let _guard = self.guard()?;
        let mut cfg = self.load()?;
        apply_move(&mut cfg, node_id, project_id, parent_id).map(|(m, _)| m)
    }

    /// Moves a node with its subtree. `before_save` runs under the store lock once the move is
    /// known to be valid and only if something changes; the file is written after it returns.
    pub fn move_node(
        &self,
        node_id: &str,
        project_id: Option<&str>,
        parent_id: Option<&str>,
        before_save: impl FnOnce(&Moved),
    ) -> Result<Moved, ConfigError> {
        let _guard = self.guard()?;
        let mut cfg = self.load()?;
        let (moved, changed) = apply_move(&mut cfg, node_id, project_id, parent_id)?;
        if changed {
            validate::structure(&cfg).map_err(ConfigError::InvalidInput)?;
            before_save(&moved);
            self.save(&cfg)?;
        }
        Ok(moved)
    }
}

/// A collection or request to create under a location, ids and final names decided by the store.
#[derive(Debug, Clone, PartialEq)]
pub enum TreeNode {
    Folder {
        name: String,
        children: Vec<TreeNode>,
    },
    Request {
        name: String,
        definition: RequestDefinition,
    },
}

impl TreeNode {
    fn height(&self) -> usize {
        match self {
            TreeNode::Request { .. } => 0,
            TreeNode::Folder { children, .. } => {
                1 + children.iter().map(TreeNode::height).max().unwrap_or(0)
            }
        }
    }

    fn count(&self) -> usize {
        match self {
            TreeNode::Request { .. } => 1,
            TreeNode::Folder { children, .. } => {
                1 + children.iter().map(TreeNode::count).sum::<usize>()
            }
        }
    }
}

/// Names already used under one parent, per kind, and where the suffix search resumes, so a
/// thousand siblings with one name cost a thousand lookups, not a million.
#[derive(Default)]
pub(crate) struct Names {
    taken: HashSet<String>,
    next: HashMap<String, usize>,
}

impl Names {
    pub(crate) fn take(&mut self, name: &str) {
        self.taken.insert(name.to_lowercase());
    }

    /// `base`, then `base 2`, `base 3`...; the name stays within 100 chars.
    fn claim(&mut self, base: &str) -> String {
        self.claim_with(base, |n| format!(" {n}"))
    }

    /// `base`, then `base (2)`, `base (3)`...
    pub(crate) fn claim_numbered(&mut self, base: &str) -> String {
        self.claim_with(base, |n| format!(" ({n})"))
    }

    fn claim_with(&mut self, base: &str, suffix: impl Fn(usize) -> String) -> String {
        let key = base.to_lowercase();
        if self.taken.insert(key.clone()) {
            return base.to_owned();
        }
        let mut n = self.next.get(&key).copied().unwrap_or(2);
        loop {
            let suffix = suffix(n);
            let keep = 100usize.saturating_sub(suffix.chars().count());
            let candidate = format!("{}{suffix}", base.chars().take(keep).collect::<String>());
            n += 1;
            if self.taken.insert(candidate.to_lowercase()) {
                self.next.insert(key, n);
                return candidate;
            }
        }
    }
}

fn place_tree(
    cfg: &mut ConfigFile,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    nodes: &[TreeNode],
    out: &mut Vec<Node>,
) -> Result<(), ConfigError> {
    let mut collections = Names::default();
    let mut requests = Names::default();
    for n in &cfg.nodes {
        if n.project_id() == project_id && n.parent_id() == parent_id {
            match n {
                Node::Collection(c) => collections.taken.insert(c.name.to_lowercase()),
                Node::Request(r) => requests.taken.insert(r.name.to_lowercase()),
                Node::Host(_) | Node::Command(_) => false,
            };
        }
    }
    for node in nodes {
        let (raw, names) = match node {
            TreeNode::Folder { name, .. } => (name, &mut collections),
            TreeNode::Request { name, .. } => (name, &mut requests),
        };
        let free = names.claim(&validate::name(raw)?);
        match node {
            TreeNode::Folder { children, .. } => {
                let id = new_id();
                cfg.nodes.push(Node::Collection(Collection {
                    id: id.clone(),
                    name: free,
                    project_id: project_id.map(str::to_owned),
                    parent_id: parent_id.map(str::to_owned),
                }));
                out.push(cfg.nodes.last().cloned().expect("just pushed"));
                place_tree(cfg, project_id, Some(&id), children, out)?;
            }
            TreeNode::Request { definition, .. } => {
                cfg.nodes.push(Node::Request(Request {
                    id: new_id(),
                    name: free,
                    project_id: project_id.map(str::to_owned),
                    parent_id: parent_id.map(str::to_owned),
                    definition: definition.clone(),
                }));
                out.push(cfg.nodes.last().cloned().expect("just pushed"));
            }
        }
    }
    Ok(())
}

impl ConfigStore {
    /// Creates `nodes` under the location in one write, or nothing. A name already used by a
    /// sibling gets a ` 2`, ` 3`... suffix. Returns the created nodes, parents first.
    pub fn add_tree(
        &self,
        project_id: Option<&str>,
        parent_id: Option<&str>,
        nodes: &[TreeNode],
    ) -> Result<Vec<Node>, ConfigError> {
        for node in nodes {
            check_tree_definitions(node)?;
        }
        let height = nodes.iter().map(TreeNode::height).max().unwrap_or(0);
        let total: usize = nodes.iter().map(TreeNode::count).sum();
        self.mutate(|cfg| {
            let depth = location_depth(cfg, project_id, parent_id)?;
            if depth + height > MAX_DEPTH {
                return Err(too_deep());
            }
            if cfg.nodes.len() + total > MAX_NODES {
                return Err(too_many_nodes());
            }
            let mut out = Vec::with_capacity(total);
            place_tree(cfg, project_id, parent_id, nodes, &mut out)?;
            Ok(out)
        })
    }
}

fn check_tree_definitions(node: &TreeNode) -> Result<(), ConfigError> {
    match node {
        TreeNode::Request { definition, .. } => validate::request_definition(definition),
        TreeNode::Folder { children, .. } => children.iter().try_for_each(check_tree_definitions),
    }
}

#[cfg(test)]
mod tests;
