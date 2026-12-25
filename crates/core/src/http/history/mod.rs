//! The history of requests: one entry per send that reached the network stage, in `history.db`.
//! Entry contents are sealed with a key kept in the OS keychain; only ids, times and sizes are
//! in clear, for sorting and limits. No key, no entry: nothing is ever written in clear.
//!
//! The file is opened for each operation, so two running apps share it and neither holds it.
//! Everything here blocks; [`History::submit`] runs a recording off the send.

mod crypt;
mod model;

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError};
use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension as _, Transaction, TransactionBehavior,
    params,
};
use thiserror::Error;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

pub use model::{
    Attempt, Detail, Failure, MAX_STORED_BODY, NewEntry, Outcome, StoredBody, StoredResponse,
    Summary,
};

use crate::fsutil;
use crate::secrets::{HistoryKey, SecretError, SecretStore};
use crypt::{Cipher, EntryRef, Place};

pub const FILE_NAME: &str = "history.db";
/// Next to the file: the rollback journal, and what other journal modes would leave.
const SIDE_FILES: [&str; 3] = ["history.db-journal", "history.db-wal", "history.db-shm"];
pub const MAX_PER_REQUEST: usize = 50;
const MAX_ENTRIES: usize = 2_000;
const MAX_BYTES: u64 = 100 * 1024 * 1024;
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
/// Recordings waiting at once; past it, the next ones are refused rather than kept in memory.
const MAX_PENDING: usize = 16;
const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE store (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    id TEXT NOT NULL,
    key_check BLOB NOT NULL
) STRICT;
CREATE TABLE entry (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    request_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    size INTEGER NOT NULL,
    summary BLOB NOT NULL,
    detail BLOB NOT NULL
) STRICT;
CREATE INDEX entry_request ON entry (request_id, seq);
PRAGMA user_version = 1;
";

/// Why the history cannot be read or written. Holds nothing of its contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum HistoryError {
    #[error("the history is used by another process")]
    Busy,
    #[error("the system keychain is not available")]
    Locked,
    /// Entries exist and the keychain does not hold the key that opens them.
    #[error("the key of the history is missing")]
    NoKey,
    #[error("the history file is damaged")]
    Damaged,
    #[error("the history was written by a newer version")]
    Newer,
    #[error("the history file could not be read or written")]
    Disk,
    /// The entry is gone: deleted, or past the limits.
    #[error("no such history entry")]
    NotFound,
    /// This entry alone does not open.
    #[error("the history entry is unreadable")]
    Unreadable,
    /// The app is quitting, or the request is gone: nothing to tell the user.
    #[error("not recorded")]
    Skipped,
}

type Res<T> = Result<T, HistoryError>;

impl From<rusqlite::Error> for HistoryError {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Busy,
            Some(
                ErrorCode::CannotOpen
                | ErrorCode::DiskFull
                | ErrorCode::OutOfMemory
                | ErrorCode::PermissionDenied
                | ErrorCode::ReadOnly
                | ErrorCode::SystemIoFailure
                | ErrorCode::TooBig,
            ) => Self::Disk,
            // Not a database, a corrupt page, or tables and values that are not ours.
            _ => Self::Damaged,
        }
    }
}

impl From<SecretError> for HistoryError {
    fn from(_: SecretError) -> Self {
        Self::Locked
    }
}

/// An entry in the list; `summary` is `None` when it alone does not open.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    pub at: i64,
    pub summary: Option<Summary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub entries: u64,
    pub bytes: u64,
}

#[derive(Clone, Copy)]
struct Limits {
    per_request: usize,
    entries: usize,
    bytes: u64,
}

struct OpenKey {
    store_id: String,
    cipher: Arc<Cipher>,
}

#[derive(Default)]
struct Pending {
    count: usize,
    stopped: bool,
}

pub struct History {
    home: PathBuf,
    secrets: SecretStore,
    /// The key read once per run, with the store it opens.
    key: Mutex<Option<OpenKey>>,
    /// One write at a time in this process: a wait on the keychain is not another process.
    writing: Mutex<()>,
    pending: Mutex<Pending>,
    idle: Condvar,
    limits: Limits,
    busy_timeout: Duration,
}

/// How a recording ended, once it has.
pub type Recording = oneshot::Receiver<Res<()>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Frees a place in the queue however the recording ends.
struct Slot(Arc<History>);

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.0.pending).count -= 1;
        self.0.idle.notify_all();
    }
}

impl History {
    pub fn new(home: &Path, secrets: SecretStore) -> Self {
        Self {
            home: home.to_path_buf(),
            secrets,
            key: Mutex::default(),
            writing: Mutex::default(),
            pending: Mutex::default(),
            idle: Condvar::new(),
            limits: Limits {
                per_request: MAX_PER_REQUEST,
                entries: MAX_ENTRIES,
                bytes: MAX_BYTES,
            },
            busy_timeout: BUSY_TIMEOUT,
        }
    }

    /// Records `entry` on a blocking thread of the current tokio runtime. `wanted` is asked
    /// right before writing: false once the request is deleted.
    pub fn submit(
        self: &Arc<Self>,
        entry: NewEntry,
        wanted: impl FnOnce(&str) -> Res<bool> + Send + 'static,
    ) -> Recording {
        let (tx, rx) = oneshot::channel();
        let slot = {
            let mut pending = lock(&self.pending);
            let refused = if pending.stopped {
                Some(HistoryError::Skipped)
            } else if pending.count >= MAX_PENDING {
                Some(HistoryError::Busy)
            } else {
                None
            };
            if let Some(e) = refused {
                let _ = tx.send(Err(e));
                return rx;
            }
            pending.count += 1;
            Slot(self.clone())
        };
        tokio::task::spawn_blocking(move || {
            let result = slot.0.record_if(&entry, wanted);
            if let Err(e) = result
                && e != HistoryError::Skipped
            {
                log::warn!("a request was not added to the history: {e}");
            }
            let _ = tx.send(result);
        });
        rx
    }

    /// The app quits: nothing more is recorded, and the recordings under way get up to
    /// `timeout` to end.
    pub fn stop(&self, timeout: Duration) {
        let mut pending = lock(&self.pending);
        pending.stopped = true;
        let _ = self
            .idle
            .wait_timeout_while(pending, timeout, |p| p.count > 0);
    }

    pub fn record(&self, entry: &NewEntry) -> Res<()> {
        self.record_if(entry, |_| Ok(true))
    }

    fn record_if(&self, entry: &NewEntry, wanted: impl FnOnce(&str) -> Res<bool>) -> Res<()> {
        let _writing = lock(&self.writing);
        if !wanted(&entry.request_id)? {
            return Err(HistoryError::Skipped);
        }
        let plain = |v: serde_json::Result<Vec<u8>>| {
            v.map(Zeroizing::new).map_err(|_| HistoryError::Unreadable)
        };
        let summary = plain(serde_json::to_vec(&entry.summary))?;
        let detail = plain(serde_json::to_vec(&entry.detail))?;

        let mut conn = self.open_or_create()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut new_key = None;
        let written = self
            .writing_key(&tx, &mut new_key)
            .and_then(|cipher| self.insert(&tx, &cipher, entry, &summary, &detail))
            .and_then(|()| tx.commit().map_err(HistoryError::from));
        if written.is_err()
            && let Some(key) = new_key
        {
            // The store that names this key was never written.
            *lock(&self.key) = None;
            let _ = self.secrets.delete_history_key(&key);
        }
        written
    }

    fn insert(
        &self,
        tx: &Transaction<'_>,
        cipher: &Cipher,
        entry: &NewEntry,
        summary: &[u8],
        detail: &[u8],
    ) -> Res<()> {
        let id = uuid::Uuid::new_v4().to_string();
        let of = EntryRef {
            id: &id,
            request_id: &entry.request_id,
            at: entry.at,
        };
        let seal = |place, plain| cipher.seal(place, plain).ok_or(HistoryError::Disk);
        let summary = seal(Place::Summary(&of), summary)?;
        let detail = seal(Place::Detail(&of), detail)?;
        tx.execute(
            "INSERT INTO entry (id, request_id, at, size, summary, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                entry.request_id,
                entry.at,
                int(summary.len() + detail.len()),
                summary,
                detail
            ],
        )?;
        self.prune(tx, &entry.request_id)
    }

    fn prune(&self, tx: &Transaction<'_>, request_id: &str) -> Res<()> {
        tx.execute(
            "DELETE FROM entry WHERE request_id = ?1 AND seq NOT IN
             (SELECT seq FROM entry WHERE request_id = ?1 ORDER BY seq DESC LIMIT ?2)",
            params![request_id, int(self.limits.per_request)],
        )?;
        tx.execute(
            "DELETE FROM entry WHERE seq NOT IN
             (SELECT seq FROM entry ORDER BY seq DESC LIMIT ?1)",
            params![int(self.limits.entries)],
        )?;
        tx.execute(
            "DELETE FROM entry WHERE seq <=
             (SELECT max(seq) FROM
                (SELECT seq, sum(size) OVER (ORDER BY seq DESC) AS newer FROM entry)
              WHERE newer > ?1)",
            params![i64::try_from(self.limits.bytes).unwrap_or(i64::MAX)],
        )?;
        Ok(())
    }

    /// The newest entries first. An empty history needs no key.
    pub fn list(&self, request_id: &str) -> Res<Vec<Row>> {
        let Some(mut conn) = self.open()? else {
            return Ok(Vec::new());
        };
        let tx = conn.transaction()?;
        let sealed = tx
            .prepare(
                "SELECT id, at, summary FROM entry WHERE request_id = ?1
                 ORDER BY seq DESC LIMIT ?2",
            )?
            .query_map(params![request_id, int(self.limits.per_request)], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if sealed.is_empty() {
            return Ok(Vec::new());
        }
        let cipher = self.key_after(tx)?;
        Ok(sealed
            .into_iter()
            .map(|(id, at, summary)| {
                let of = EntryRef {
                    id: &id,
                    request_id,
                    at,
                };
                let summary = cipher
                    .open(Place::Summary(&of), &summary)
                    .and_then(|plain| serde_json::from_slice(&plain).ok());
                Row { id, at, summary }
            })
            .collect())
    }

    pub fn detail(&self, id: &str) -> Res<Detail> {
        let mut conn = self.open()?.ok_or(HistoryError::NotFound)?;
        let tx = conn.transaction()?;
        let (request_id, at, sealed) = tx
            .query_row(
                "SELECT request_id, at, detail FROM entry WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()?
            .ok_or(HistoryError::NotFound)?;
        let cipher = self.key_after(tx)?;
        let of = EntryRef {
            id,
            request_id: &request_id,
            at,
        };
        cipher
            .open(Place::Detail(&of), &sealed)
            .and_then(|plain| serde_json::from_slice(&plain).ok())
            .ok_or(HistoryError::Unreadable)
    }

    pub fn usage(&self) -> Res<Usage> {
        let Some(conn) = self.open()? else {
            return Ok(Usage::default());
        };
        Ok(conn.query_row(
            "SELECT count(*), coalesce(sum(size), 0) FROM entry",
            [],
            |r| {
                Ok(Usage {
                    entries: unsigned(r.get(0)?),
                    bytes: unsigned(r.get(1)?),
                })
            },
        )?)
    }

    /// How many entries these requests have in all.
    pub fn count(&self, request_ids: &[String]) -> Res<u64> {
        let Some(conn) = self.open()? else {
            return Ok(0);
        };
        let mut of = conn.prepare("SELECT count(*) FROM entry WHERE request_id = ?1")?;
        let mut total = 0;
        for id in request_ids {
            total += unsigned(of.query_row([id], |r| r.get(0))?);
        }
        Ok(total)
    }

    pub fn delete(&self, id: &str) -> Res<()> {
        self.change(|tx| {
            tx.execute("DELETE FROM entry WHERE id = ?1", [id])?;
            Ok(())
        })
    }

    /// Deletes every entry of these requests.
    pub fn forget(&self, request_ids: &[String]) -> Res<()> {
        self.change(|tx| {
            let mut of = tx.prepare("DELETE FROM entry WHERE request_id = ?1")?;
            for id in request_ids {
                of.execute([id])?;
            }
            Ok(())
        })
    }

    pub fn clear_all(&self) -> Res<()> {
        self.change(|tx| {
            tx.execute("DELETE FROM entry", [])?;
            Ok(())
        })
    }

    /// Deletes the entries of requests that no longer exist. `known` is read after the ids the
    /// history holds, so a request another running app has just created is in it; `None` (a data
    /// file that is missing or unreadable) deletes nothing.
    pub fn forget_orphans(&self, known: impl FnOnce() -> Option<HashSet<String>>) -> Res<()> {
        let Some(conn) = self.open()? else {
            return Ok(());
        };
        let held = conn
            .prepare("SELECT DISTINCT request_id FROM entry")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(conn);
        if held.is_empty() {
            return Ok(());
        }
        let Some(known) = known() else {
            return Ok(());
        };
        let orphans: Vec<String> = held.into_iter().filter(|id| !known.contains(id)).collect();
        if orphans.is_empty() {
            return Ok(());
        }
        self.forget(&orphans)
    }

    /// Deletes a history that cannot be read, once the user agreed. One that can be read after
    /// all, or that may be readable later, is left alone.
    pub fn start_new(&self) -> Res<()> {
        let _writing = lock(&self.writing);
        match self.check() {
            Ok(()) => return Ok(()),
            Err(HistoryError::NoKey | HistoryError::Damaged) => {}
            Err(e) => return Err(e),
        }
        *lock(&self.key) = None;
        // The journal first: left behind, it would be replayed into the next file.
        for name in SIDE_FILES.into_iter().chain([FILE_NAME]) {
            match fs::remove_file(self.home.join(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                // On Windows a file another process has open cannot be deleted.
                Err(e) if e.kind() == ErrorKind::PermissionDenied && cfg!(windows) => {
                    return Err(HistoryError::Busy);
                }
                Err(_) => return Err(HistoryError::Disk),
            }
        }
        Ok(())
    }

    fn check(&self) -> Res<()> {
        let Some(mut conn) = self.open()? else {
            return Ok(());
        };
        let tx = conn.transaction()?;
        let state: String = tx.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if state != "ok" {
            return Err(HistoryError::Damaged);
        }
        if count_entries(&tx)? > 0 {
            self.key_after(tx)?;
        }
        Ok(())
    }

    fn change(&self, f: impl FnOnce(&Transaction<'_>) -> Res<()>) -> Res<()> {
        let _writing = lock(&self.writing);
        let Some(mut conn) = self.open()? else {
            return Ok(());
        };
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        f(&tx)?;
        Ok(tx.commit()?)
    }

    /// `None` when nothing was ever recorded.
    fn open(&self) -> Res<Option<Connection>> {
        let path = self.home.join(FILE_NAME);
        match fs::symlink_metadata(&path) {
            Ok(m) if !m.is_file() => return Err(HistoryError::Damaged),
            Ok(m) if m.len() == 0 => return Ok(None),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(HistoryError::Disk),
        }
        let conn = self.connect(&path)?;
        // Another process may be creating it: its first transaction is not committed yet.
        Ok(is_ours(&conn)?.then_some(conn))
    }

    fn open_or_create(&self) -> Res<Connection> {
        let path = self.home.join(FILE_NAME);
        create_if_missing(&path)?;
        let mut conn = self.connect(&path)?;
        if !is_ours(&conn)? {
            // Read by the first table created, ignored after.
            conn.pragma_update(None, "auto_vacuum", "FULL")?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !is_ours(&tx)? {
                tx.execute_batch(SCHEMA)?;
            }
            tx.commit()?;
        }
        Ok(conn)
    }

    fn connect(&self, path: &Path) -> Res<Connection> {
        // Made here and only ever emptied after, so it is owner-only from the start.
        create_if_missing(&self.home.join(SIDE_FILES[0]))?;
        create_if_missing(path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(self.busy_timeout)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        conn.pragma_update(None, "trusted_schema", false)?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "secure_delete", true)?;
        if version(&conn)? > SCHEMA_VERSION {
            return Err(HistoryError::Newer);
        }
        conn.pragma_update(None, "journal_mode", "TRUNCATE")?;
        // Reading the version may have replayed, then removed, the journal of a killed process.
        create_if_missing(&self.home.join(SIDE_FILES[0]))?;
        Ok(conn)
    }

    /// The key of the store, from memory or the keychain. Ends the transaction first: the
    /// keychain may ask the user something, and a read holds back every write until then.
    fn key_after(&self, tx: Transaction<'_>) -> Res<Arc<Cipher>> {
        let (store_id, check) = store_row(&tx)?.ok_or(HistoryError::Damaged)?;
        tx.finish()?;
        self.load_key(&store_id, &check)
    }

    fn load_key(&self, store_id: &str, check: &[u8]) -> Res<Arc<Cipher>> {
        if let Some(open) = lock(&self.key).as_ref()
            && open.store_id == store_id
        {
            return Ok(open.cipher.clone());
        }
        let account = HistoryKey::new(store_id).map_err(|_| HistoryError::Damaged)?;
        let cipher = self
            .secrets
            .get_history_key(&account)?
            .and_then(|text| Cipher::from_keychain(&text))
            .filter(|cipher| cipher.opens_check(store_id, check))
            .ok_or(HistoryError::NoKey)?;
        Ok(self.remember(store_id, cipher))
    }

    fn remember(&self, store_id: &str, cipher: Cipher) -> Arc<Cipher> {
        let cipher = Arc::new(cipher);
        *lock(&self.key) = Some(OpenKey {
            store_id: store_id.to_owned(),
            cipher: cipher.clone(),
        });
        cipher
    }

    /// The key of the store, made when there is none and no entry needs it.
    fn writing_key(&self, tx: &Transaction<'_>, made: &mut Option<HistoryKey>) -> Res<Arc<Cipher>> {
        let found = match store_row(tx)? {
            Some((store_id, check)) => self.load_key(&store_id, &check),
            None => Err(HistoryError::NoKey),
        };
        match found {
            Err(HistoryError::NoKey) if count_entries(tx)? == 0 => {}
            found => return found,
        }
        // A new store id with each key: another running app sees that its own is out of date.
        let store_id = uuid::Uuid::new_v4().to_string();
        let (cipher, text) = Cipher::generate().ok_or(HistoryError::Disk)?;
        let check = cipher.seal_check(&store_id).ok_or(HistoryError::Disk)?;
        let account = HistoryKey::new(&store_id).map_err(|_| HistoryError::Disk)?;
        self.secrets.set_history_key(&account, &text)?;
        *made = Some(account.clone());
        // A keychain that says yes and keeps nothing would make the entries unreadable.
        let kept = self
            .secrets
            .get_history_key(&account)?
            .and_then(|text| Cipher::from_keychain(&text))
            .is_some_and(|cipher| cipher.opens_check(&store_id, &check));
        if !kept {
            return Err(HistoryError::Locked);
        }
        tx.execute(
            "INSERT OR REPLACE INTO store (one, id, key_check) VALUES (1, ?1, ?2)",
            params![store_id, check],
        )?;
        Ok(self.remember(&store_id, cipher))
    }
}

fn version(conn: &Connection) -> Res<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

/// False for an empty database. One with tables of its own is not a history.
fn is_ours(conn: &Connection) -> Res<bool> {
    if version(conn)? != 0 {
        return Ok(true);
    }
    let tables: i64 = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
    // Both are written at once: tables after a zero version may be a history made in between.
    if tables == 0 {
        Ok(false)
    } else if version(conn)? != 0 {
        Ok(true)
    } else {
        Err(HistoryError::Damaged)
    }
}

fn count_entries(conn: &Connection) -> Res<i64> {
    Ok(conn.query_row("SELECT count(*) FROM entry", [], |r| r.get(0))?)
}

fn store_row(conn: &Connection) -> Res<Option<(String, Vec<u8>)>> {
    Ok(conn
        .query_row("SELECT id, key_check FROM store", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?)
}

static UNRESTRICTED: Once = Once::new();

fn create_if_missing(path: &Path) -> Res<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {
            if tighten(path, &m).is_err() {
                // The contents are sealed: keep working with a file this user cannot restrict.
                UNRESTRICTED
                    .call_once(|| log::warn!("a history file could not be made owner-only"));
            }
            return Ok(());
        }
        Ok(_) => return Err(HistoryError::Damaged),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(HistoryError::Disk),
    }
    match fsutil::create_owner_only(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(_) => Err(HistoryError::Disk),
    }
}

/// A file restored by another tool may have lost its mode.
#[cfg(unix)]
fn tighten(path: &Path, meta: &fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    if meta.permissions().mode() & 0o077 == 0 {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(windows)]
fn tighten(path: &Path, _: &fs::Metadata) -> std::io::Result<()> {
    let Ok(file) = fs::File::open(path) else {
        // Gone, or held by the instance that is creating it, owner-only: SQLite reports the rest.
        return Ok(());
    };
    if fsutil::readable_by_others(&file)? {
        fsutil::make_owner_only(path)?;
    }
    Ok(())
}

fn int(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn unsigned(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

#[cfg(test)]
mod tests;
