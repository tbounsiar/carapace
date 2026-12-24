use serde::Serialize;

use crate::config::{ConfigFile, ConfigStore, Environment, Host, HostInput, Project};
use crate::error::CommandError;
use crate::secrets::{KeyPassKey, SavedKey, SecretError, VarKey};
use crate::ssh::{RegisteredKey, Target, TargetAuth};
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

/// Where a target was resolved.
struct Scope<'a> {
    host_id: &'a str,
    project_id: Option<String>,
    environment_id: Option<&'a str>,
}

/// Resolves the host under `environment_id` into a connect target. Fails with
/// `missing_variables` or `invalid_input` before any network call.
pub fn target(store: &ConfigStore, host_id: &str, environment_id: Option<&str>) -> Res<Target> {
    let config = store.snapshot()?;
    let at = locate(&config, host_id, environment_id)?;
    let resolved = at.resolution().complete()?;
    let env = at.environment.map(|e| e.id.as_str());
    build(
        &config,
        resolved,
        Scope {
            host_id: &at.host.id,
            project_id: at.host.project_id.clone(),
            environment_id: env,
        },
        Some(SavedKey::of(&at.host.id, env)?),
    )
}

/// Resolves an unsaved host form in the scope `project_id` (None: Home) under `environment_id`
/// (an environment of that project), with the same rules as a saved host. Only with `host_id`
/// (a host of that same scope) is its saved connection secret for that environment a
/// candidate.
pub fn draft_target(
    store: &ConfigStore,
    draft: &HostInput,
    project_id: Option<&str>,
    host_id: Option<&str>,
    environment_id: Option<&str>,
) -> Res<Target> {
    let valid = crate::config::validate::host(draft)?;
    let config = store.snapshot()?;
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
                return Err(CommandError::new("invalid_input", message));
            }
            Some(SavedKey::of(id, env)?)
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
        jump_host_id: None,
        tunnels: Vec::new(),
    };
    let resolved = resolve_host(&host, Layers::of(&config, project, environment)).complete()?;
    build(
        &config,
        resolved,
        Scope {
            host_id: &host.id,
            project_id: host.project_id.clone(),
            environment_id: env,
        },
        saved,
    )
}

fn build(
    config: &ConfigFile,
    resolved: ResolvedHost,
    scope: Scope<'_>,
    saved: Option<SavedKey>,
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
        connection_id: crate::ssh::connection_id(scope.host_id, scope.environment_id),
        host_id: scope.host_id.to_owned(),
        project_id: scope.project_id,
        environment_id: scope.environment_id.map(str::to_owned),
        saved,
        hostname: resolved.hostname,
        port: resolved.port,
        username: resolved.username,
        auth,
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
