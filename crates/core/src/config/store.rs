use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Deserializer};
use thiserror::Error;
use uuid::Uuid;

use super::migrate::{self, Dropped, LegacyProject, MigrationPlan};
use super::model::{
    ConfigFile, Host, KeyEntry, KeyOrigin, Node, Project, RequestAuth, Variable, VariableScope,
};
use super::validate::{self, same_name};
use crate::text::{Localized, Text};

mod environments;
mod hosts;
mod nodes;
mod replace;
mod settings;
pub(crate) use hosts::{AddedHosts, NewHost, NewHosts, NewJump};
pub(crate) use nodes::Names;
pub use nodes::{Moved, Removed, TreeNode};
pub use replace::Revision;
pub use settings::peek_settings;

const FILE_NAME: &str = "data.json";
const TMP_NAME: &str = "data.json.tmp";
/// The single file of earlier releases, split into `data.json` and `settings.toml` on load.
const LEGACY_NAME: &str = "config.json";
const SETTINGS_NAME: &str = "settings.toml";
const MAX_BACKUPS: usize = 1000;
/// Far above 5000 nodes and 200 variables per scope; a larger file is not ours.
pub(super) const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const VERSION: u32 = 5;
/// The same shape with at least one jump host. Written only then: a build that does not know
/// jump hosts would drop the field and connect directly, so it must refuse the file.
const WITH_JUMPS: u32 = 6;
/// The same shape with at least one request that authenticates with an API key (and maybe jump
/// hosts). Written only then, for the same reason.
const WITH_API_KEYS: u32 = 7;
/// The same shape with at least one saved command (and maybe the above). Written only then: a
/// build that does not know the node kind cannot read the file, and says so.
const WITH_COMMANDS: u32 = 8;
/// Read only: the same shape without request nodes, written back as `VERSION`.
const V4: u32 = 4;
/// Read only: loads as projects without environments and is written back as `VERSION`.
const V3: u32 = 3;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{0}")]
    InvalidInput(Text),
    #[error("{0} already exists")]
    Conflict(&'static str),
    /// A conflict whose message names the item and where it clashes.
    #[error("{0}")]
    NameTaken(Text),
    #[error("{0} already exists")]
    Exists(&'static str),
    #[error("could not read or write the configuration file")]
    Io,
    #[error("the configuration file is unreadable or has an unsupported format")]
    Corrupt,
    /// The keychain work a migration needs before writing the file failed; nothing was written.
    #[error("the system keychain is not available")]
    Keychain,
    /// `data.json` is no longer the file an earlier read saw.
    #[error("the data changed since it was read")]
    Changed,
}

/// Anything held while it lives.
pub trait Held {}
impl<T> Held for T {}

/// The keychain side of a migration, provided by the command layer (this module never touches
/// the keychain).
pub trait KeychainMigration: Send + Sync {
    /// Held around every store operation, taken before the store lock: the lock under which the
    /// command layer changes the keychain, so `before_save` keeps the usual lock order. Must be
    /// reentrant on one thread (operations run while the caller already holds it).
    fn enter(&self) -> Box<dyn Held + '_>;
    /// Runs once a migration is validated, before anything is written; an error aborts it.
    #[allow(
        clippy::result_unit_err,
        reason = "the store reports any failure as ConfigError::Keychain"
    )]
    fn before_save(&self, plan: &MigrationPlan) -> Result<(), ()>;
}

struct Migration(Arc<dyn KeychainMigration>);

/// The store lock, then the keychain lock: fields drop in this order.
type Guard<'a> = (MutexGuard<'a, ()>, Option<Box<dyn Held + 'a>>);

impl std::fmt::Debug for Migration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeychainMigration")
    }
}

/// Owns `data.json` and `settings.toml` under one lock. Each operation reloads its file, so a
/// corrupt file is reported on every call and is never overwritten. Reads take the lock too:
/// loading may split a `config.json` or move a version 1 file aside.
#[derive(Debug)]
pub struct ConfigStore {
    dir: PathBuf,
    lock: Mutex<()>,
    legacy: Mutex<Vec<LegacyHost>>,
    legacy_projects: Mutex<LegacyProjects>,
    migration: Option<Migration>,
}

/// `seen` holds the environment ids drained so far, so one environment is never cleaned up
/// twice in a run.
#[derive(Debug, Default)]
struct LegacyProjects {
    pending: Vec<LegacyProject>,
    seen: HashSet<String>,
}

/// A host of a version 1 file that was moved aside; its keychain entries are cleaned up by
/// the command layer (`take_legacy_hosts`), since this module never touches the keychain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyHost {
    pub project_id: String,
    pub environment_id: String,
    pub host_id: String,
}

/// Lenient: anything that does not look like an id is skipped.
fn legacy_hosts(raw: &[u8]) -> Vec<LegacyHost> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let list = |v: &serde_json::Value, key: &str| -> Vec<serde_json::Value> {
        v.get(key)
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let id = |v: &serde_json::Value| v.get("id").and_then(|x| x.as_str()).map(str::to_owned);
    let mut out = Vec::new();
    for p in list(&v, "projects") {
        let Some(pid) = id(&p) else { continue };
        for e in list(&p, "environments") {
            let Some(eid) = id(&e) else { continue };
            for h in list(&e, "hosts") {
                if let Some(hid) = id(&h) {
                    out.push(LegacyHost {
                        project_id: pid.clone(),
                        environment_id: eid.clone(),
                        host_id: hid,
                    });
                }
            }
        }
    }
    out
}

/// The backup of a version 3 `config.json` taken when it was split; a version 2 file keeps the
/// `config.json.v2` name it had when version 2 was migrated in place.
const SPLIT_BACKUP: &str = "config.json.v4";

/// `<stem>.bak`, else `<stem>.N.bak`.
fn backup_names(stem: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(format!("{stem}.bak"))
        .chain((2..=MAX_BACKUPS).map(move |n| format!("{stem}.{n}.bak")))
}

/// The bytes of `data.json`, refused past the size `load` reads: a larger file would lock the
/// user out of their data.
fn serialize(cfg: &ConfigFile) -> Result<Vec<u8>, ConfigError> {
    let mut hosts = cfg.nodes.iter().filter_map(Node::as_host);
    let mut requests = cfg.nodes.iter().filter_map(Node::as_request);
    let version = if cfg.nodes.iter().any(|n| n.as_command().is_some()) {
        WITH_COMMANDS
    } else if requests.any(|r| matches!(r.definition.auth, RequestAuth::ApiKey { .. })) {
        WITH_API_KEYS
    } else if hosts.any(|h| h.jump_host_id.is_some()) {
        WITH_JUMPS
    } else {
        VERSION
    };
    let cfg = ConfigFile {
        version,
        ..cfg.clone()
    };
    let json = serde_json::to_vec_pretty(&cfg).map_err(|_| ConfigError::Io)?;
    if json.len() as u64 > MAX_FILE_BYTES {
        return Err(ConfigError::InvalidInput(crate::text!(
            "errors.config.fileTooLarge",
            "Your data would be larger than {max}. Remove or shorten some requests or commands.",
            max = format!("{} MiB", MAX_FILE_BYTES / (1024 * 1024))
        )));
    }
    Ok(json)
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn project_mut<'a>(cfg: &'a mut ConfigFile, id: &str) -> Result<&'a mut Project, ConfigError> {
    cfg.projects
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or(ConfigError::NotFound("project"))
}

fn key_mut<'a>(cfg: &'a mut ConfigFile, id: &str) -> Result<&'a mut KeyEntry, ConfigError> {
    cfg.keys
        .iter_mut()
        .find(|k| k.id == id)
        .ok_or(ConfigError::NotFound("key"))
}

fn key_name_taken(cfg: &ConfigFile, name: &str, except: Option<&str>) -> bool {
    cfg.keys
        .iter()
        .any(|k| Some(k.id.as_str()) != except && same_name(&k.name, name))
}

/// Paths are stored canonical; Windows paths compare case-insensitively.
pub(crate) fn same_path(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        same_name(a, b)
    } else {
        a == b
    }
}

#[derive(Deserialize)]
struct Probe {
    version: u32,
    #[serde(default)]
    projects: Vec<ProjectProbe>,
    #[serde(default)]
    keys: Vec<KeyProbe>,
}

#[derive(Deserialize)]
struct KeyProbe {
    #[serde(default, deserialize_with = "present")]
    origin: bool,
}

/// Whether a project still carries the environment fields of a version 3 file written before
/// environments were removed. Only the presence of the keys matters.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectProbe {
    #[serde(default, deserialize_with = "present")]
    environments: bool,
    #[serde(default, deserialize_with = "present")]
    active_environment_id: bool,
}

/// A version 3 file. Environment fields left by builds before environments were removed have
/// another shape; they are read by `migrate::drop_environments`, never as environments.
fn parse_v3(raw: &[u8]) -> Result<ConfigFile, ConfigError> {
    let mut value: serde_json::Value =
        serde_json::from_slice(raw).map_err(|_| ConfigError::Corrupt)?;
    if let Some(projects) = value.get_mut("projects").and_then(|p| p.as_array_mut()) {
        for p in projects.iter_mut().filter_map(|p| p.as_object_mut()) {
            p.remove("environments");
            p.remove("activeEnvironmentId");
        }
    }
    let mut cfg: ConfigFile = serde_json::from_value(value).map_err(|_| ConfigError::Corrupt)?;
    cfg.version = VERSION;
    clean_commands(&mut cfg.nodes);
    Ok(cfg)
}

/// Commands read from a file are cleaned as typed ones are: what is shown must be what a
/// terminal gets, also after an edit by hand.
pub(crate) fn clean_commands(nodes: &mut [Node]) {
    use crate::commands::{clean, clean_line};
    for node in nodes {
        if let Node::Command(c) = node {
            c.name = clean_line(&c.name);
            c.text = clean(&c.text);
            c.description = c.description.as_deref().map(clean_line);
            c.description.take_if(|d| d.is_empty());
        }
    }
}

/// A data file of the current version, a version 4 one, or a version 3 one (see `parse_v3`).
fn parse_data(raw: &[u8], version: u32) -> Result<ConfigFile, ConfigError> {
    match version {
        WITH_COMMANDS | WITH_API_KEYS | WITH_JUMPS | VERSION | V4 => {
            let mut cfg: ConfigFile =
                serde_json::from_slice(raw).map_err(|_| ConfigError::Corrupt)?;
            cfg.version = VERSION;
            clean_commands(&mut cfg.nodes);
            Ok(cfg)
        }
        V3 => parse_v3(raw),
        _ => Err(ConfigError::Corrupt),
    }
}

fn present<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(d).map(|_| true)
}

impl Probe {
    /// Environment fields in a version 3 file: left by a build before environments were
    /// removed. In the current version they are the project's environments.
    fn has_legacy_environments(&self) -> bool {
        self.version == V3
            && self
                .projects
                .iter()
                .any(|p| p.environments || p.active_environment_id)
    }
}

impl ConfigStore {
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            lock: Mutex::new(()),
            legacy: Mutex::default(),
            legacy_projects: Mutex::default(),
            migration: None,
        }
    }

    /// A store that can migrate files whose environments carry secrets: without `migration`,
    /// such a file is refused with `Keychain` and left as it is.
    pub fn with_migration(dir: PathBuf, migration: Arc<dyn KeychainMigration>) -> Self {
        Self {
            migration: Some(Migration(migration)),
            ..Self::new(dir)
        }
    }

    /// Hosts of version 1 files moved aside since the last call.
    pub fn take_legacy_hosts(&self) -> Vec<LegacyHost> {
        self.legacy
            .lock()
            .map(|mut l| std::mem::take(&mut *l))
            .unwrap_or_default()
    }

    /// Keychain work left by environments dropped from the file since the last call.
    pub fn take_legacy_projects(&self) -> Vec<LegacyProject> {
        self.legacy_projects
            .lock()
            .map(|mut l| std::mem::take(&mut l.pending))
            .unwrap_or_default()
    }

    /// Called only once the file without environments is saved.
    fn drain_environments(&self, found: Vec<LegacyProject>) {
        let Ok(mut l) = self.legacy_projects.lock() else {
            return;
        };
        for mut p in found {
            p.environments
                .retain(|e| l.seen.insert(e.environment_id.clone()));
            if !p.environments.is_empty() {
                l.pending.push(p);
            }
        }
    }

    /// The keychain lock (if any), then the store lock; released in reverse order.
    fn guard(&self) -> Result<Guard<'_>, ConfigError> {
        let held = self.migration.as_ref().map(|m| m.0.enter());
        let lock = self.lock.lock().map_err(|_| ConfigError::Io)?;
        Ok((lock, held))
    }

    /// The keychain work of a migration, before anything is written. No call at all when the
    /// plan is empty, so an all-plain migration does not depend on the keychain.
    fn before_save(&self, plan: &MigrationPlan) -> Result<(), ConfigError> {
        if plan.is_empty() {
            return Ok(());
        }
        match &self.migration {
            Some(m) => m.0.before_save(plan).map_err(|()| ConfigError::Keychain),
            None => Err(ConfigError::Keychain),
        }
    }

    /// At most `MAX_FILE_BYTES`; `None` when the file does not exist.
    fn read_capped(&self, name: &str) -> Result<Option<Vec<u8>>, ConfigError> {
        let file = match fs::File::open(self.dir.join(name)) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(ConfigError::Io),
        };
        let mut raw = Vec::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut raw)
            .map_err(|_| ConfigError::Io)?;
        if raw.len() as u64 > MAX_FILE_BYTES {
            return Err(ConfigError::Corrupt);
        }
        Ok(Some(raw))
    }

    fn exists(&self, name: &str) -> Result<bool, ConfigError> {
        match fs::symlink_metadata(self.dir.join(name)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(_) => Err(ConfigError::Io),
        }
    }

    /// A `config.json` is split only while `data.json` does not exist; once it does, the old
    /// file is never read again.
    fn split_pending(&self) -> Result<bool, ConfigError> {
        Ok(!self.exists(FILE_NAME)? && self.exists(LEGACY_NAME)?)
    }

    /// Must be called with the lock held.
    fn load(&self) -> Result<ConfigFile, ConfigError> {
        if let Some(raw) = self.read_capped(FILE_NAME)? {
            return self.load_data(&raw);
        }
        match self.read_capped(LEGACY_NAME)? {
            Some(raw) => self.split_legacy(&raw),
            None => Ok(ConfigFile::default()),
        }
    }

    fn load_data(&self, raw: &[u8]) -> Result<ConfigFile, ConfigError> {
        let probe: Probe = serde_json::from_slice(raw).map_err(|_| ConfigError::Corrupt)?;
        let mut cfg = parse_data(raw, probe.version)?;
        validate::structure(&cfg).map_err(|_| ConfigError::Corrupt)?;
        self.fix_origins(&mut cfg, &probe);
        if probe.has_legacy_environments() {
            let Dropped { plan, legacy } = migrate::drop_environments(&mut cfg, raw, false)
                .map_err(|()| ConfigError::Corrupt)?;
            self.before_save(&plan)?;
            self.save(&cfg)?;
            self.drain_environments(legacy);
            log::info!("environments removed from the data file");
        }
        Ok(cfg)
    }

    /// Converts a `config.json` (version 2 or 3) in memory, then writes `settings.toml` (unless
    /// one exists: it came from this same file in an interrupted split, and may have been
    /// changed since), then `data.json`, and only then moves the old file aside. A crash at any
    /// point leaves either the old file to split again or both new files. Nothing is written
    /// when the conversion or the keychain work fails.
    fn split_legacy(&self, raw: &[u8]) -> Result<ConfigFile, ConfigError> {
        let probe: Probe = serde_json::from_slice(raw).map_err(|_| ConfigError::Corrupt)?;
        let mut cfg = match probe.version {
            V3 => parse_v3(raw)?,
            2 => migrate::from_v2(raw, VERSION).map_err(|_| ConfigError::Corrupt)?,
            1 => {
                let hosts = legacy_hosts(raw);
                self.back_up_v1()?;
                if let Ok(mut l) = self.legacy.lock() {
                    l.extend(hosts);
                }
                return Ok(ConfigFile::default());
            }
            _ => return Err(ConfigError::Corrupt),
        };
        validate::structure(&cfg).map_err(|_| ConfigError::Corrupt)?;
        self.fix_origins(&mut cfg, &probe);
        let Dropped { plan, legacy } = if probe.version == V3 && !probe.has_legacy_environments() {
            Dropped::default()
        } else {
            migrate::drop_environments(&mut cfg, raw, probe.version == 2)
                .map_err(|()| ConfigError::Corrupt)?
        };
        self.before_save(&plan)?;
        if !self.exists(SETTINGS_NAME)? {
            self.save_settings(&migrate::legacy_preferences(raw))?;
        }
        self.save(&cfg)?;
        let stem = if probe.version == 2 {
            "config.json.v2"
        } else {
            SPLIT_BACKUP
        };
        if self.move_aside(LEGACY_NAME, stem).is_err() {
            log::warn!(
                "config.json could not be moved aside after the split; it is not read again"
            );
        }
        self.drain_environments(legacy);
        log::info!(
            "configuration version {} split into data.json and settings.toml",
            probe.version
        );
        Ok(cfg)
    }

    /// Entries written before `origin` existed: files directly in the app's keys directory
    /// were generated there, anything else was imported. Kept in memory; saved with the next
    /// change.
    fn fix_origins(&self, cfg: &mut ConfigFile, probe: &Probe) {
        if probe.keys.len() != cfg.keys.len() || probe.keys.iter().all(|k| k.origin) {
            return;
        }
        let dir = crate::keys::keys_dir(&self.dir);
        let real = crate::fsutil::canonical(&dir).ok();
        for (key, seen) in cfg.keys.iter_mut().zip(&probe.keys) {
            if seen.origin {
                continue;
            }
            let inside = std::path::Path::new(&key.path)
                .parent()
                .and_then(|p| p.to_str())
                .is_some_and(|parent| {
                    [Some(dir.as_path()), real.as_deref()]
                        .into_iter()
                        .flatten()
                        .filter_map(|d| d.to_str())
                        .any(|d| same_path(parent, d))
                });
            key.origin = if inside {
                KeyOrigin::Generated
            } else {
                KeyOrigin::Imported
            };
        }
    }

    /// Version 1 is not migrated: the file is moved aside (never overwritten) and the app
    /// starts empty.
    fn back_up_v1(&self) -> Result<(), ConfigError> {
        self.move_aside(LEGACY_NAME, "config.json.v1")?;
        log::info!("configuration version 1 moved aside; starting with an empty configuration");
        Ok(())
    }

    /// Renames `name` to the first free backup name; an earlier backup is never replaced.
    fn move_aside(&self, name: &str, stem: &str) -> Result<(), ConfigError> {
        let target = backup_names(stem)
            .map(|n| self.dir.join(n))
            .find(|p| !p.exists())
            .ok_or(ConfigError::Io)?;
        fs::rename(self.dir.join(name), target).map_err(|_| ConfigError::Io)?;
        self.sync_dir()
    }

    /// Makes the renames in the directory durable. On Unix a rename lives in the directory
    /// entry, not the file: without this, power loss after the split could keep the move of
    /// `config.json` aside but lose `data.json`. Windows has no directory fsync (NTFS journals
    /// the metadata).
    fn sync_dir(&self) -> Result<(), ConfigError> {
        #[cfg(unix)]
        fs::File::open(&self.dir)
            .and_then(|d| d.sync_all())
            .map_err(|_| ConfigError::Io)?;
        Ok(())
    }

    /// Temp file (0600 on Unix), fsync, then rename over `name` in the same directory.
    fn write_atomic(&self, name: &str, tmp: &str, bytes: &[u8]) -> Result<(), ConfigError> {
        self.write_atomic_then(name, tmp, bytes, || Ok(()))
    }

    /// As `write_atomic`, running `before_rename` once the temp file is complete; its error
    /// leaves `name` as it was.
    fn write_atomic_then(
        &self,
        name: &str,
        tmp: &str,
        bytes: &[u8],
        before_rename: impl FnOnce() -> Result<(), ConfigError>,
    ) -> Result<(), ConfigError> {
        fs::create_dir_all(&self.dir).map_err(|_| ConfigError::Io)?;
        let tmp = self.dir.join(tmp);
        let write = || -> std::io::Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut f = options.open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()
        };
        let done = write()
            .map_err(|_| ConfigError::Io)
            .and_then(|()| before_rename())
            .and_then(|()| fs::rename(&tmp, self.dir.join(name)).map_err(|_| ConfigError::Io));
        if done.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        done?;
        self.sync_dir()
    }

    fn save(&self, cfg: &ConfigFile) -> Result<(), ConfigError> {
        let json = serialize(cfg)?;
        self.write_atomic(FILE_NAME, TMP_NAME, &json)
    }

    fn mutate<T>(
        &self,
        f: impl FnOnce(&mut ConfigFile) -> Result<T, ConfigError>,
    ) -> Result<T, ConfigError> {
        self.transact(|cfg| f(cfg).map(|out| (out, true)))
    }

    /// `f` returns whether it changed anything; the file is rewritten only then, after the
    /// structural invariants were checked again.
    fn transact<T>(
        &self,
        f: impl FnOnce(&mut ConfigFile) -> Result<(T, bool), ConfigError>,
    ) -> Result<T, ConfigError> {
        let _guard = self.guard()?;
        let mut cfg = self.load()?;
        let (out, changed) = f(&mut cfg)?;
        if changed {
            validate::structure(&cfg).map_err(ConfigError::InvalidInput)?;
            self.save(&cfg)?;
        }
        Ok(out)
    }

    pub fn snapshot(&self) -> Result<ConfigFile, ConfigError> {
        let _guard = self.guard()?;
        self.load()
    }

    /// The ids of the saved requests, `None` when there is no data file.
    pub fn request_ids(&self) -> Result<Option<HashSet<String>>, ConfigError> {
        let _guard = self.guard()?;
        // Never `load`: without a file it answers with an empty one, and history would go with it.
        let Some(raw) = self.read_capped(FILE_NAME)? else {
            return Ok(None);
        };
        let config = self.load_data(&raw)?;
        let requests = config.nodes.iter().filter_map(|n| n.as_request());
        Ok(Some(requests.map(|r| r.id.clone()).collect()))
    }

    pub fn create_project(&self, name: &str) -> Result<Project, ConfigError> {
        let name = validate::name(name)?;
        self.mutate(|cfg| {
            if cfg.projects.iter().any(|p| same_name(&p.name, &name)) {
                return Err(ConfigError::Conflict("project"));
            }
            let project = Project::new(new_id(), name, Vec::new());
            cfg.projects.push(project.clone());
            Ok(project)
        })
    }

    pub fn rename_project(&self, project_id: &str, name: &str) -> Result<Project, ConfigError> {
        let name = validate::name(name)?;
        self.mutate(|cfg| {
            project_mut(cfg, project_id)?;
            if cfg
                .projects
                .iter()
                .any(|p| p.id != project_id && same_name(&p.name, &name))
            {
                return Err(ConfigError::Conflict("project"));
            }
            let project = project_mut(cfg, project_id)?;
            project.name = name;
            Ok(project.clone())
        })
    }

    /// Removes the project and every node of it, requests and commands included. Returns the project (with
    /// its environments) and its hosts, so their keychain entries can be cleaned up.
    pub fn delete_project(&self, project_id: &str) -> Result<(Project, Vec<Host>), ConfigError> {
        self.mutate(|cfg| {
            let i = cfg
                .projects
                .iter()
                .position(|p| p.id == project_id)
                .ok_or(ConfigError::NotFound("project"))?;
            let (gone, kept): (Vec<Node>, Vec<Node>) = std::mem::take(&mut cfg.nodes)
                .into_iter()
                .partition(|n| n.project_id() == Some(project_id));
            cfg.nodes = kept;
            let hosts = gone
                .into_iter()
                .filter_map(|n| match n {
                    Node::Host(h) => Some(h),
                    _ => None,
                })
                .collect();
            Ok((cfg.projects.remove(i), hosts))
        })
    }

    /// Replaces the whole list of a scope. Returns the previous list and the saved one.
    pub fn set_variables(
        &self,
        scope: &VariableScope,
        variables: &[Variable],
    ) -> Result<(Vec<Variable>, Vec<Variable>), ConfigError> {
        self.replace_variables(scope, None, variables)
    }

    /// Like [`Self::set_variables`], refused with [`ConfigError::Changed`] when the saved list is
    /// no longer `expected`, the one the caller edited.
    pub fn replace_variables(
        &self,
        scope: &VariableScope,
        expected: Option<&[Variable]>,
        variables: &[Variable],
    ) -> Result<(Vec<Variable>, Vec<Variable>), ConfigError> {
        let new = validate::variables(variables)?;
        self.mutate(|cfg| {
            let slot = match scope {
                VariableScope::Global => &mut cfg.variables,
                VariableScope::Project { project_id } => {
                    &mut project_mut(cfg, project_id)?.variables
                }
                VariableScope::Environment {
                    project_id,
                    environment_id,
                } => {
                    &mut environments::env_mut(project_mut(cfg, project_id)?, environment_id)?
                        .variables
                }
            };
            if expected.is_some_and(|e| e != slot.as_slice()) {
                return Err(ConfigError::Changed);
            }
            let old = std::mem::replace(slot, new.clone());
            Ok((old, new))
        })
    }

    pub fn add_key(&self, mut entry: KeyEntry) -> Result<KeyEntry, ConfigError> {
        entry.name = validate::key_name(&entry.name)?;
        self.mutate(|cfg| {
            if key_name_taken(cfg, &entry.name, None) {
                return Err(ConfigError::Exists("a key with this name"));
            }
            if cfg.keys.iter().any(|k| same_path(&k.path, &entry.path)) {
                return Err(ConfigError::Exists("a key with this file"));
            }
            cfg.keys.push(entry.clone());
            Ok(entry)
        })
    }

    pub fn rename_key(&self, key_id: &str, name: &str) -> Result<KeyEntry, ConfigError> {
        let name = validate::key_name(name)?;
        self.mutate(|cfg| {
            key_mut(cfg, key_id)?;
            if key_name_taken(cfg, &name, Some(key_id)) {
                return Err(ConfigError::Exists("a key with this name"));
            }
            let key = key_mut(cfg, key_id)?;
            key.name = name;
            Ok(key.clone())
        })
    }

    pub fn delete_key(&self, key_id: &str) -> Result<KeyEntry, ConfigError> {
        self.mutate(|cfg| {
            let i = cfg
                .keys
                .iter()
                .position(|k| k.id == key_id)
                .ok_or(ConfigError::NotFound("key"))?;
            Ok(cfg.keys.remove(i))
        })
    }
}

/// `NotFound` and `Conflict` send `what` (project, collection, host, key, node) as a code.
impl Localized for ConfigError {
    fn text(&self) -> Text {
        match self {
            Self::NotFound(what) => {
                crate::text!("errors.config.notFound", "{what} not found", what = *what)
            }
            Self::InvalidInput(t) | Self::NameTaken(t) => t.clone(),
            Self::Exists("a key with this name") => crate::text!(
                "errors.config.keyNameTaken",
                "a key with this name already exists"
            ),
            Self::Exists("a key with this file") => crate::text!(
                "errors.config.keyFileTaken",
                "a key with this file already exists"
            ),
            Self::Conflict(what) | Self::Exists(what) => crate::text!(
                "errors.config.alreadyExists",
                "{what} already exists",
                what = *what
            ),
            Self::Io => crate::text!(
                "errors.config.io",
                "could not read or write the configuration file"
            ),
            Self::Corrupt => crate::text!(
                "errors.config.corrupt",
                "the configuration file is unreadable or has an unsupported format"
            ),
            Self::Keychain => crate::text!(
                "errors.config.keychain",
                "the system keychain is not available"
            ),
            Self::Changed => crate::text!(
                "errors.config.changed",
                "the data changed since it was read"
            ),
        }
    }
}

#[cfg(test)]
mod tests;
