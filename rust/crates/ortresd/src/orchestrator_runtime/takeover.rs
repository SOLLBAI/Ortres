#![allow(dead_code)]

//! How ortresd becomes the one writer of the orchestration tables (`ORTRES_RUST_ORCHESTRATOR`).
//!
//! The Node server that ortresd started asks for it before it builds its own orchestrator, so its
//! writers and workers never ran. [`prepare`] takes the lock and makes the backup, and writes
//! nothing to the database. Only when Node confirms the answer does [`Prepared::begin`] give out
//! the connection that writes.
//!
//! The lock is held until this process ends, and the OS releases it even when the process is
//! killed. A Node server or command looks at it right after it took `server-owner.sqlite`
//! (serverOwnership.ts), so none can write while an ortresd whose Node is gone still does.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ortres_db::backup::{BackupError, back_up, remove_unfinished};
use ortres_db::{OpenError, WritableDatabase};
use rusqlite::{Connection, ErrorCode};
use serde::{Deserialize, Serialize};

/// `ORCHESTRATION_LOCK_FILE` in serviceProtocol.ts. Holds no data and is never deleted.
const LOCK_FILE: &str = "orchestration-owner.sqlite";
/// `ORCHESTRATION_BACKUP_FOLDER` in OrtresdOrchestration.ts.
const BACKUP_FOLDER: &str = "orchestration-backups";
/// Names the backup of the state Node left. Node deletes it when it owns the tables again
/// (OrtresdOrchestration.ts), so the next takeover makes a new backup.
const CURRENT_FILE: &str = "current.json";
/// A server that starts looks at the lock for a moment.
const LOCK_WAIT: Duration = Duration::from_millis(250);

/// Why Node keeps the tables.
#[derive(Debug)]
pub enum Refusal {
    Owned,
    Lock(rusqlite::Error),
    Backup(BackupError),
    Space(String),
    Record(std::io::Error),
    Open(OpenError),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owned => f.write_str("another ortresd still owns the orchestration tables"),
            Self::Lock(error) => write!(f, "could not take the orchestration lock: {error}"),
            Self::Backup(error) => write!(f, "could not back up the database: {error}"),
            Self::Space(error) => f.write_str(error),
            Self::Record(error) => write!(f, "could not record the backup: {error}"),
            Self::Open(error) => write!(f, "could not open the database: {error}"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Current {
    backup: String,
    migration_head: i64,
}

/// The exclusive transaction that is the lock; closing the connection releases it.
struct OrchestrationLock(Connection);

impl OrchestrationLock {
    fn take(state_dir: &Path) -> Result<Self, Refusal> {
        let take = || {
            let connection = Connection::open(state_dir.join(LOCK_FILE))?;
            connection.busy_timeout(LOCK_WAIT)?;
            connection.execute_batch("BEGIN EXCLUSIVE")?;
            Ok(connection)
        };
        take().map(Self).map_err(|error: rusqlite::Error| {
            if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) {
                Refusal::Owned
            } else {
                Refusal::Lock(error)
            }
        })
    }
}

/// ortresd may take over and has written nothing. Dropped, it leaves the tables to Node.
pub struct Prepared {
    database: WritableDatabase,
    lock: OrchestrationLock,
    backup: PathBuf,
}

impl fmt::Debug for Prepared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prepared")
            .field("backup", &self.backup)
            .finish_non_exhaustive()
    }
}

/// Owns the orchestration tables while it lives. It must outlive every use of the connection.
pub struct Ownership(OrchestrationLock);

impl Prepared {
    pub fn backup(&self) -> &Path {
        &self.backup
    }

    /// Node confirmed that it runs without an orchestrator of its own.
    pub fn begin(self) -> (Ownership, WritableDatabase) {
        (Ownership(self.lock), self.database)
    }
}

/// Blocks for as long as the copy takes. `taken_at` is in milliseconds since 1970.
pub fn prepare(
    database_path: &Path,
    migration_head: i64,
    taken_at: i64,
) -> Result<Prepared, Refusal> {
    let state_dir = database_path.parent().unwrap_or(Path::new("."));
    let lock = OrchestrationLock::take(state_dir)?;
    let backup = ensure_backup(database_path, migration_head, taken_at)?;
    let database = WritableDatabase::open(database_path, migration_head).map_err(Refusal::Open)?;
    Ok(Prepared {
        database,
        lock,
        backup,
    })
}

/// One backup lasts until Node owns the tables again: a later one would hold what ortresd wrote,
/// and a server that keeps restarting would fill the disk.
fn ensure_backup(
    database_path: &Path,
    migration_head: i64,
    taken_at: i64,
) -> Result<PathBuf, Refusal> {
    let folder = database_path.with_file_name(BACKUP_FOLDER);
    if let Some(backup) = current_backup(&folder, migration_head) {
        // A copy for another version can have been cut off since. It costs only disk space.
        if let Err(error) = remove_unfinished(&folder) {
            tracing::warn!(%error, "an unfinished backup of the database could not be removed");
        }
        return Ok(backup);
    }
    let needed = [database_path.to_path_buf(), sidecar(database_path, "-wal")]
        .into_iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .fold(4096_u64, |total, len| total.saturating_add(len));
    let state_dir = database_path.parent().unwrap_or(Path::new("."));
    crate::without_node::first_start::ensure_free_space(state_dir, needed)
        .map_err(|error| Refusal::Space(format!("{error:#}")))?;
    let stem = database_path.file_stem().unwrap_or_default();
    let name = format!("{}-{taken_at}.sqlite", stem.to_string_lossy());
    let backup = back_up(database_path, migration_head, &folder, &name).map_err(Refusal::Backup)?;
    record(
        &folder,
        &Current {
            backup: name,
            migration_head,
        },
    )
    .map_err(Refusal::Record)?;
    tracing::info!(
        backup = %backup.display(),
        "ortresd backed up the database before it takes over the threads. To go back, stop Ortres, \
         unset ORTRES_RUST_ORCHESTRATOR, move {} and its -wal and -shm files away, and copy the \
         backup to that path",
        database_path.display(),
    );
    Ok(backup)
}

/// Anything unreadable counts as no backup, which costs a second one.
fn current_backup(folder: &Path, migration_head: i64) -> Option<PathBuf> {
    let current: Current =
        serde_json::from_slice(&fs::read(folder.join(CURRENT_FILE)).ok()?).ok()?;
    let name = Path::new(&current.backup);
    let backup = folder.join(name.file_name().filter(|file| *file == name.as_os_str())?);
    (current.migration_head == migration_head && backup.is_file()).then_some(backup)
}

fn record(folder: &Path, current: &Current) -> std::io::Result<()> {
    let written = folder.join(format!("{CURRENT_FILE}.new"));
    fs::write(&written, serde_json::to_vec(current)?)?;
    fs::rename(written, folder.join(CURRENT_FILE))
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
#[path = "takeover_tests.rs"]
mod tests;
