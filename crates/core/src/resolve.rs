use serde::Serialize;

use crate::config::jump::{MAX_JUMPS, RouteError, Routes};
use crate::config::{ConfigFile, ConfigStore, Environment, Host, HostInput, Project};
use crate::error::CommandError;
use crate::secrets::{KeyPassKey, SavedKey, SecretError, VarKey};
use crate::ssh::{Hop, RegisteredKey, Target, TargetAuth};
use crate::text::Text;
use crate::vars::{Layers, Level, Resolution, ResolvedAuth, ResolvedHost, SecretRef, resolve_host};

type Res<T> = Result<T, CommandError>;

pub fn required(name: &str, value: &str) -> Res<()> {
    if value.trim().is_empty() {
        return Err(CommandError::new(
            "invalid_input",
            crate::text!("errors.config.required", "{name} is required", name = name),
        ));
    }
    Ok(())
}

/// `what` is a code: "host", "project" or "environment".
fn not_found(what: &'static str) -> CommandError {
    crate::config::ConfigError::NotFound(what).into()
}

pub struct Located<'a> {
    pub config: &'a ConfigFile,
    pub project: Option<&'a Project>,
    pub environment: Option<&'a Environment>,
    pub host: &'a Host,
}

impl Located<'_> {
    pub fn resolution(&self) -> Resolution {
        resolve_host(
            self.host,
            Layers::of(self.config, self.project, self.environment),
        )
    }
}

/// The environment `environment_id` of `project` only: an id of another project's environment
/// is `not_found`, never resolved there. Home (`project` None) has no environments.
pub fn environment_in<'a>(
    project: Option<&'a Project>,
    environment_id: Option<&str>,
) -> Res<Option<&'a Environment>> {
    let Some(id) = environment_id else {
        return Ok(None);
    };
    required("environmentId", id)?;
    let Some(project) = project else {
        return Err(CommandError::new(
            "invalid_input",
            crate::text!(
                "errors.config.environmentInHome",
                "hosts in Home have no environments"
            ),
        ));
    };
    project
        .environment(id)
        .map(Some)
        .ok_or_else(|| not_found("environment"))
}

/// Finds the host by id and derives its scope from the host itself; `environment_id` must be
/// an environment of that scope.
pub fn locate<'a>(
    config: &'a ConfigFile,
    host_id: &str,
    environment_id: Option<&str>,
) -> Res<Located<'a>> {
    required("hostId", host_id)?;
    let host = config.host(host_id).ok_or_else(|| not_found("host"))?;
    let project = match host.project_id.as_deref() {
        Some(id) => Some(config.project(id).ok_or_else(|| not_found("project"))?),
        None => None,
    };
    let environment = environment_in(project, environment_id)?;
    Ok(Located {
        config,
        project,
        environment,
        host,
    })
}

pub fn var_key(level: &Level, name: &str) -> Result<VarKey, SecretError> {
    match level {
        Level::Global => VarKey::global(name),
        Level::Project(id) => VarKey::project(id, name),
        Level::Environment(id) => VarKey::environment(id, name),
    }
}

fn secret_key(r: Option<SecretRef>) -> Result<Option<VarKey>, SecretError> {
    r.map(|r| var_key(&r.level, &r.name)).transpose()
}

/// Registered keys with a remembered passphrase are not known here (the keychain is read at
/// connect time); every encrypted registered key is a candidate, matched by fingerprint
/// against the key file the connect actually reads.
pub fn registered_keys(config: &ConfigFile) -> Vec<RegisteredKey> {
    config
        .keys
        .iter()
        .filter(|k| k.encrypted)
        .filter_map(|k| {
            Some(RegisteredKey {
                fingerprint: k.fingerprint.clone(),
                passphrase: KeyPassKey::new(&k.id).ok()?,
            })
        })
        .collect()
}

/// One connection of a route, resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leg {
    /// The host's name.
    pub name: String,
    pub target: Target,
}

/// Where a hop stands in its route; the last one is the host itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub name: String,
    pub n: usize,
    pub total: usize,
}

/// A route that cannot be used. `hop` is set when one hop of several is at fault and `error`
/// does not name it.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteFailure {
    pub hop: Option<Place>,
    pub error: CommandError,
}

impl From<CommandError> for RouteFailure {
    fn from(error: CommandError) -> Self {
        Self { hop: None, error }
    }
}

impl From<RouteFailure> for CommandError {
    fn from(e: RouteFailure) -> Self {
        e.error
    }
}

/// `host`: id and name of the host to reach, as edited.
fn route_error(config: &ConfigFile, host: (&str, &str), e: RouteError) -> CommandError {
    let (id, name) = host;
    let named = |other: &str| match config.host(other) {
        Some(h) if other != id => h.name.clone(),
        _ => name.to_owned(),
    };
    match e {
        RouteError::Missing { host_id } => CommandError::new(
            "jump_missing",
            crate::text!(
                "errors.ssh.jumpHostMissing",
                "Not connected: the jump host of {host} is missing. Edit {host} to choose another.",
                host = named(&host_id)
            ),
        ),
        RouteError::Loop { via } => CommandError::new(
            "jump_loop",
            crate::text!(
                "errors.ssh.jumpHostLoop",
                "Not connected: the route of {host} loops through {jump}.",
                host = name,
                jump = named(&via)
            ),
        ),
        RouteError::TooLong => CommandError::new(
            "jump_too_long",
            crate::text!(
                "errors.ssh.jumpHostTooLong",
                "Not connected: the route of {host} has more than {max} jump hosts.",
                host = name,
                max = MAX_JUMPS
            ),
        ),
    }
}

/// Resolves every hop of `host`'s route, then the host, all in the same scope and environment.
fn legs(
    config: &ConfigFile,
    project: Option<&Project>,
    environment: Option<&Environment>,
    host: &Host,
    saved: Option<SavedKey>,
) -> Result<Vec<Leg>, RouteFailure> {
    let jumps = Routes::of(config)
        .jumps(host)
        .map_err(|e| route_error(config, (&host.id, &host.name), e))?;
    let env = environment.map(|e| e.id.as_str());
    let total = jumps.len() + 1;
    let mut legs: Vec<Leg> = Vec::with_capacity(total);
    let mut route: Vec<Hop> = Vec::with_capacity(jumps.len());
    for (i, hop) in jumps.into_iter().chain([host]).enumerate() {
        let resolve = || {
            let saved = if i + 1 == total {
                saved.clone()
            } else {
                Some(SavedKey::of(&hop.id, env)?)
            };
            let resolved =
                resolve_host(hop, Layers::of(config, project, environment)).complete()?;
            build(config, resolved, hop, env, saved, route.clone())
        };
        let target = resolve().map_err(|error| RouteFailure {
            hop: (total > 1).then(|| Place {
                name: hop.name.clone(),
                n: i + 1,
                total,
            }),
            error,
        })?;
        route.push(Hop {
            host_id: target.host_id.clone(),
            connection_id: target.connection_id.clone(),
            name: hop.name.clone(),
            hostname: target.hostname.clone(),
            port: target.port,
            username: target.username.clone(),
        });
        legs.push(Leg {
            name: hop.name.clone(),
            target,
        });
    }
    Ok(legs)
}

/// The connections to open for the host under `environment_id`, in connect order: its jump
/// hosts, then the host. Fails with `missing_variables`, `invalid_input` or a `jump_*` code
/// before any network call; a broken route is never a direct connection.
pub fn route(
    store: &ConfigStore,
    host_id: &str,
    environment_id: Option<&str>,
) -> Result<Vec<Leg>, RouteFailure> {
    let config = store.snapshot().map_err(CommandError::from)?;
    let at = locate(&config, host_id, environment_id)?;
    let env = at.environment.map(|e| e.id.as_str());
    let saved = SavedKey::of(&at.host.id, env).map_err(CommandError::from)?;
    legs(&config, at.project, at.environment, at.host, Some(saved))
}

/// The connect target of the host under `environment_id`: the last leg of its [`route`].
pub fn target(store: &ConfigStore, host_id: &str, environment_id: Option<&str>) -> Res<Target> {
    last(route(store, host_id, environment_id)?)
}

fn last(mut legs: Vec<Leg>) -> Res<Target> {
    legs.pop()
        .map(|leg| leg.target)
        .ok_or_else(|| not_found("host"))
}

/// Resolves an unsaved host form in the scope `project_id` (None: Home) under `environment_id`
/// (an environment of that project), with the same rules as a saved host. Only with `host_id`
/// (a host of that same scope) is its saved connection secret for that environment a
/// candidate.
pub fn draft_route(
    store: &ConfigStore,
    draft: &HostInput,
    project_id: Option<&str>,
    host_id: Option<&str>,
    environment_id: Option<&str>,
) -> Result<Vec<Leg>, RouteFailure> {
    let valid = crate::config::validate::host(draft).map_err(CommandError::from)?;
    let config = store.snapshot().map_err(CommandError::from)?;
    let project = match project_id {
        Some(id) => Some(config.project(id).ok_or_else(|| not_found("project"))?),
        None => None,
    };
    let environment = environment_in(project, environment_id)?;
    let env = environment.map(|e| e.id.as_str());
    let saved = match host_id {
        Some(id) => {
            let host = config.host(id).ok_or_else(|| not_found("host"))?;
            if host.project_id.as_deref() != project_id {
                let message = if project_id.is_some() {
                    crate::text!(
                        "errors.config.hostNotInProject",
                        "the host does not belong to this project"
                    )
                } else {
                    crate::text!(
                        "errors.config.hostNotInHome",
                        "the host does not belong to Home"
                    )
                };
                return Err(CommandError::new("invalid_input", message).into());
            }
            Some(SavedKey::of(id, env).map_err(CommandError::from)?)
        }
        None => None,
    };
    let host = Host {
        id: host_id.unwrap_or_default().to_owned(),
        name: valid.name,
        project_id: project_id.map(str::to_owned),
        parent_id: None,
        hostname: valid.hostname,
        port: valid.port,
        username: valid.username,
        auth: valid.auth,
        jump_host_id: valid.jump_host_id,
        tunnels: Vec::new(),
    };
    legs(&config, project, environment, &host, saved)
}

fn build(
    config: &ConfigFile,
    resolved: ResolvedHost,
    host: &Host,
    environment_id: Option<&str>,
    saved: Option<SavedKey>,
    route: Vec<Hop>,
) -> Res<Target> {
    let auth = match resolved.auth {
        ResolvedAuth::Agent => TargetAuth::Agent,
        ResolvedAuth::Password { password } => TargetAuth::Password {
            variable: secret_key(password)?,
        },
        ResolvedAuth::Key {
            key_path,
            passphrase,
        } => TargetAuth::Key {
            registered: registered_keys(config),
            key_path,
            passphrase: secret_key(passphrase)?,
        },
    };
    Ok(Target {
        connection_id: crate::ssh::connection_id(&host.id, environment_id),
        host_id: host.id.clone(),
        project_id: host.project_id.clone(),
        environment_id: environment_id.map(str::to_owned),
        saved,
        hostname: resolved.hostname,
        port: resolved.port,
        username: resolved.username,
        auth,
        route,
    })
}

/// Plain fields only, for display; secret values are never resolved here.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedView {
    pub hostname: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub key_path: Option<String>,
    pub missing: Vec<String>,
    pub errors: Vec<Text>,
}

impl From<Resolution> for ResolvedView {
    fn from(r: Resolution) -> Self {
        Self {
            hostname: r.hostname,
            port: r.port,
            username: r.username,
            key_path: r.key_path,
            missing: r.missing,
            errors: r.errors,
        }
    }
}

pub fn view(store: &ConfigStore, host_id: &str, environment_id: Option<&str>) -> Res<ResolvedView> {
    let config = store.snapshot()?;
    Ok(locate(&config, host_id, environment_id)?
        .resolution()
        .into())
}

#[cfg(test)]
mod tests;
