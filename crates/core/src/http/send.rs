//! Sending a request draft in the scope of its saved request: resolution, secrets read from the
//! keychain, the send itself and what the interface does with a kept response.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::history::{Attempt, History, HistoryError, NewEntry, Recording};
use super::{
    Busy, EnvironmentRef, HttpResult, HttpState, MAX_SENDS, SecretValues, SshChannel, Transport,
    ViaRef,
};
use crate::config::model::RequestDefinition;
use crate::config::{ConfigError, ConfigFile, ConfigStore, Environment, HistoryMode, Project};
use crate::error::CommandError;
use crate::fsutil;
use crate::resolve::{required, var_key};
use crate::secrets::SecretStore;
use crate::ssh::{SshManager, connection_id};
use crate::text::Localized;
use crate::vars::{
    Layers, Level, RequestResolveError, ResolvedRequest, SecretRef, resolve_request,
};

type Res<T> = Result<T, CommandError>;

fn invalid(t: crate::text::Text) -> CommandError {
    CommandError::new("invalid_input", t)
}

/// The environment of a send: one of the request's project, never another's; a Home request
/// has none.
fn environment_of<'a>(
    project: Option<&'a Project>,
    environment_id: Option<&str>,
) -> Res<Option<&'a Environment>> {
    let Some(id) = environment_id else {
        return Ok(None);
    };
    required("environmentId", id)?;
    let Some(project) = project else {
        return Err(invalid(crate::text!(
            "errors.http.environmentInHome",
            "requests in Home have no environments"
        )));
    };
    project
        .environment(id)
        .map(Some)
        .ok_or_else(|| ConfigError::NotFound("environment").into())
}

fn resolve_error(e: RequestResolveError, environment: Option<&Environment>) -> CommandError {
    match (&e, environment) {
        (RequestResolveError::Missing(names), Some(env)) => CommandError::new(
            "missing_variables",
            crate::text!(
                "errors.http.missingVariables",
                "missing variables in {env}: {names}",
                count = names.len(),
                names = names.join(", "),
                env = env.name.as_str()
            ),
        ),
        (RequestResolveError::Missing(_), None) => CommandError::new("missing_variables", e.text()),
        (RequestResolveError::SecretInUrl(_), _) => CommandError::new("secret_in_url", e.text()),
        (RequestResolveError::Invalid(_), _) => invalid(e.text()),
    }
}

/// `level` tells the interface which variables page defines the secret.
fn secret_not_set(secret: &SecretRef, environment: Option<&Environment>) -> CommandError {
    let name = secret.name.as_str();
    let level = match secret.level {
        Level::Global => "global",
        Level::Project(_) => "project",
        Level::Environment(_) => "environment",
    };
    let mut text = match environment {
        Some(env) => crate::text!(
            "errors.http.secretNotSet",
            "the secret variable {name} has no value in {env}",
            name = name,
            env = env.name.as_str()
        ),
        None => crate::text!(
            "errors.http.secretNotSetNone",
            "the secret variable {name} has no value",
            name = name
        ),
    };
    text.params.insert("level".to_owned(), level.into());
    CommandError::new("secret_not_set", text)
}

pub struct Ready {
    pub request: ResolvedRequest,
    pub secrets: SecretValues,
    pub environment: Option<EnvironmentRef>,
    pub via: Option<ViaRef>,
}

/// The host the draft is sent through: a host of the request's own scope, still there.
fn via_of(
    config: &ConfigFile,
    project_id: Option<&str>,
    draft: &RequestDefinition,
) -> Res<Option<ViaRef>> {
    let Some(id) = draft.via_host_id.as_deref() else {
        return Ok(None);
    };
    match config.host(id) {
        Some(h) if h.project_id.as_deref() == project_id => Ok(Some(ViaRef {
            id: h.id.clone(),
            name: h.name.clone(),
        })),
        _ => Err(CommandError::new(
            "not_found",
            crate::text!(
                "errors.http.viaHostGone",
                "the host this request is sent through is no longer in its project"
            ),
        )),
    }
}

/// Resolves the draft in the scope of the saved request `request_id`, with the secret values
/// it sends read from the keychain. Fails before any network call.
pub fn prepare(
    config: &ConfigFile,
    secrets: &SecretStore,
    request_id: &str,
    draft: &RequestDefinition,
    environment_id: Option<&str>,
) -> Res<Ready> {
    crate::config::validate::request_definition(draft)?;
    let saved = config
        .request(request_id)
        .ok_or(ConfigError::NotFound("request"))?;
    let project = match saved.project_id.as_deref() {
        Some(id) => Some(config.project(id).ok_or(ConfigError::NotFound("project"))?),
        None => None,
    };
    let environment = environment_of(project, environment_id)?;
    let via = via_of(config, saved.project_id.as_deref(), draft)?;
    let request = resolve_request(draft, Layers::of(config, project, environment))
        .map_err(|e| resolve_error(e, environment))?;
    let mut values = SecretValues::default();
    for r in request.secret_refs() {
        let key = var_key(&r.level, &r.name)?;
        let value = secrets
            .get_var(&key)?
            .ok_or_else(|| secret_not_set(r, environment))?;
        values.0.insert(r.clone(), value);
    }
    Ok(Ready {
        request,
        secrets: values,
        environment: environment.map(|e| EnvironmentRef {
            id: e.id.clone(),
            name: e.name.clone(),
            kind: e.kind,
        }),
        via,
    })
}

/// Sends the draft (saved or not) of `request_id`, resolved in its scope under
/// `environment_id`. `send_id` is chosen by the caller, for [`cancel`]. A draft with a host to
/// send through needs that host's connection under `environment_id` open already: connecting
/// may prompt the user, which is the interface's job.
///
/// The result never waits for the history: [`Sending::recording`] tells later how that went.
#[allow(clippy::too_many_arguments)]
pub async fn send(
    store: &Arc<ConfigStore>,
    secrets: &SecretStore,
    http: &HttpState,
    ssh: &SshManager,
    history: &Arc<History>,
    request_id: &str,
    draft: &RequestDefinition,
    environment_id: Option<&str>,
    send_id: &str,
) -> Sending {
    // Read when the send starts. Settings that cannot be read may say off.
    let mode = store
        .settings()
        .map_or(HistoryMode::Off, |s| s.request_history.unwrap_or_default());
    let sent = match attempt(
        store,
        secrets,
        http,
        ssh,
        request_id,
        draft,
        environment_id,
        send_id,
    )
    .await
    {
        Ok(sent) => sent,
        Err(e) => {
            return Sending {
                result: Err(e),
                recording: None,
            };
        }
    };
    let recording = (mode != HistoryMode::Off).then(|| {
        let entry = NewEntry::new(
            request_id,
            draft,
            &sent.attempt,
            sent.environment.as_ref(),
            sent.via.as_ref(),
            mode == HistoryMode::WithBodies,
        );
        let store = store.clone();
        history.submit(entry, move |id| {
            let config = store.snapshot().map_err(|_| HistoryError::Disk)?;
            Ok(config.request(id).is_some())
        })
    });
    Sending {
        result: sent.result(),
        recording,
    }
}

pub struct Sending {
    pub result: Res<HttpResult>,
    /// `None` when there is nothing to record.
    pub recording: Option<Recording>,
}

struct AttemptIn {
    attempt: Attempt,
    environment: Option<EnvironmentRef>,
    via: Option<ViaRef>,
}

impl AttemptIn {
    fn result(self) -> Res<HttpResult> {
        let mut result = self.attempt.result?;
        result.environment = self.environment;
        result.via = self.via;
        Ok(result)
    }
}

/// An error is a send refused before the network.
#[allow(clippy::too_many_arguments)]
async fn attempt(
    store: &ConfigStore,
    secrets: &SecretStore,
    http: &HttpState,
    ssh: &SshManager,
    request_id: &str,
    draft: &RequestDefinition,
    environment_id: Option<&str>,
    send_id: &str,
) -> Res<AttemptIn> {
    required("requestId", request_id)?;
    required("sendId", send_id)?;
    let mut guard = http.sends.begin(send_id).map_err(|busy| {
        CommandError::new(
            "conflict",
            match busy {
                Busy::Running => crate::text!(
                    "errors.http.sendRunning",
                    "this request is already being sent"
                ),
                Busy::TooMany => crate::text!(
                    "errors.http.tooManySends",
                    "{max} requests are already being sent; wait for one to finish",
                    max = MAX_SENDS
                ),
            },
        )
    })?;
    let config = store.snapshot()?;
    let ready = prepare(&config, secrets, request_id, draft, environment_id)?;
    let channel = match &ready.via {
        Some(via) => {
            let id = connection_id(&via.id, environment_id);
            let session = ssh.session(&id).await.ok_or_else(|| {
                CommandError::new(
                    "not_connected",
                    crate::text!(
                        "errors.http.viaNotConnected",
                        "{host} is not connected",
                        host = via.name.as_str()
                    ),
                )
            })?;
            Some(SshChannel::new(session, via.name.clone(), id))
        }
        None => None,
    };
    let attempt = super::run_over(
        &http.client,
        channel.as_ref().map(|c| c as &dyn Transport),
        &ready.request,
        &ready.secrets,
        &http.responses,
        &mut guard.cancelled,
    )
    .await?;
    Ok(AttemptIn {
        attempt,
        environment: ready.environment,
        via: ready.via,
    })
}

/// Unknown or finished ids are ignored.
pub fn cancel(http: &HttpState, send_id: &str) {
    http.sends.cancel(send_id);
}

pub fn drop_response(http: &HttpState, response_id: &str) {
    http.responses.drop_one(response_id);
}

/// The name a save dialog proposes for a kept body; `None` when it is gone.
pub fn body_file_name(http: &HttpState, response_id: &str) -> Option<String> {
    http.responses.get(response_id).map(|k| k.file_name.clone())
}

fn save_error(e: &std::io::Error) -> CommandError {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => CommandError::new(
            "permission_denied",
            crate::text!(
                "errors.dataTransfer.folderReadOnly",
                "Carapace cannot write to this folder. Choose another one."
            ),
        ),
        _ => CommandError::new(
            "io",
            crate::text!(
                "errors.dataTransfer.writeFailed",
                "The file could not be written."
            ),
        ),
    }
}

/// The folder and base name of a picked save path: on this computer, outside the app home,
/// not a folder.
fn save_target(path: PathBuf, home: &Path) -> Res<(PathBuf, String)> {
    let path = fsutil::strip_verbatim(path);
    if !fsutil::is_local_path(&path) || !fsutil::links_stay_local(&path) {
        return Err(invalid(crate::text!(
            "errors.dataTransfer.notLocal",
            "Choose a file on this computer."
        )));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            invalid(crate::text!(
                "errors.dataTransfer.nameNotUnicode",
                "The file name is not valid Unicode."
            ))
        })?;
    let dir = path
        .parent()
        .filter(|d| d.is_dir())
        .ok_or_else(|| {
            CommandError::new(
                "not_found",
                crate::text!(
                    "errors.dataTransfer.folderMissing",
                    "This folder does not exist."
                ),
            )
        })?
        .to_path_buf();
    if crate::data_transfer::inside_home(&dir, home) {
        return Err(invalid(crate::text!(
            "errors.dataTransfer.insideHome",
            "Choose a folder outside the Carapace data folder."
        )));
    }
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
        return Err(invalid(crate::text!(
            "errors.dataTransfer.folderNamed",
            "A folder has this name. Choose another file name."
        )));
    }
    Ok((dir, name))
}

/// Writes the kept body as received and decoded, not masked, owner-only, to `path` the user
/// picked. Returns the file's base name. Blocking.
pub fn save_body(http: &HttpState, home: &Path, response_id: &str, path: PathBuf) -> Res<String> {
    required("responseId", response_id)?;
    let kept = http.responses.get(response_id).ok_or_else(|| {
        CommandError::new(
            "not_found",
            crate::text!(
                "errors.http.responseGone",
                "the response is no longer available"
            ),
        )
    })?;
    let (dir, name) = save_target(path, home)?;
    fsutil::write_replace(&dir, &name, &kept.bytes).map_err(|e| save_error(&e))?;
    Ok(name)
}

#[cfg(test)]
#[path = "send_tests.rs"]
mod tests;
