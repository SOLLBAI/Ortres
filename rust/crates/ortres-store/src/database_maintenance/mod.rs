#![allow(dead_code)]

//! Port of `apps/server/src/persistence/DatabaseMaintenance.ts` (421 lines).
//!
//! Declarations: `DatabaseMissingError`, `DatabaseInUseError`,
//! `DatabaseInspectError`, `DatabaseCompactError`, `LegacyDatabaseRemoveError`,
//! `LegacyDatabaseHasUnmigratedRecordsError`, `DiskSpaceCheckError`,
//! `LegacyOnlyRecords`, `DatabaseCompactStep`, `DatabaseMaintenance`,
//! `isDomainError`, `readStorage`, `lockExclusively`, `make`, `locate`,
//! `readLegacyOnlyRecords`, `inspect`, `compact`, `removeLegacyDatabase`,
//! `layer`, `reclaimFiles`, `runRequestedReclaim`, `sqliteTempDirectory`,
//! `freeBytes`, `reclaimSpaceShortfall`. Depends on the `HostProcess` (#1944),
//! `nodeSqliteClient` (#2116/#2184/#2185), `ProjectionMaintenance` (#2233),
//! and `messageSearchIndex` (#1284) ports. SQLite/filesystem effects become
//! futures over injected slices.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// `DatabaseMissingError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseMissingError {
    pub path: String,
}

impl DatabaseMissingError {
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_string(),
        }
    }
    pub fn message(&self) -> &'static str {
        "No existing Ortres database was found in this data directory."
    }
    pub fn tag(&self) -> &'static str {
        "DatabaseMissingError"
    }
}

/// `DatabaseInUseError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseInUseError {
    pub path: String,
    pub cause: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    #[serde(
        rename = "serviceManaged",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub service_managed: Option<bool>,
}

impl DatabaseInUseError {
    pub fn new(path: &str, cause: impl Into<String>) -> Self {
        Self {
            path: path.to_string(),
            cause: cause.into(),
            pid: None,
            service_managed: None,
        }
    }
    pub fn message(&self) -> String {
        match self.pid {
            Some(pid) => format!(
                "Stop Ortres server process {pid}{} before repairing the database.",
                if self.service_managed == Some(true) {
                    ""
                } else {
                    ", which the background service did not start,"
                }
            ),
            None => "Stop the Ortres server and desktop app, including any version before 0.1.0, before repairing the database.".to_string(),
        }
    }
    pub fn tag(&self) -> &'static str {
        "DatabaseInUseError"
    }
}

/// `DatabaseInspectError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseInspectError {
    pub path: String,
    pub cause: String,
}

impl DatabaseInspectError {
    pub fn message(&self) -> &'static str {
        "Could not read the database. Check that this user can open it."
    }
    pub fn tag(&self) -> &'static str {
        "DatabaseInspectError"
    }
}

/// `DatabaseCompactError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseCompactError {
    pub path: String,
    pub cause: String,
}

impl DatabaseCompactError {
    pub fn message(&self) -> &'static str {
        "Database compaction failed. Check that no other process has the database open and enough disk space is available."
    }
    pub fn tag(&self) -> &'static str {
        "DatabaseCompactError"
    }
}

/// `LegacyDatabaseRemoveError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyDatabaseRemoveError {
    pub path: String,
    pub cause: String,
}

impl LegacyDatabaseRemoveError {
    pub fn message(&self) -> &'static str {
        "Could not delete the database from before 0.1.0. Check that both databases are readable and the data directory is writable."
    }
    pub fn tag(&self) -> &'static str {
        "LegacyDatabaseRemoveError"
    }
}

/// `LegacyDatabaseHasUnmigratedRecordsError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyDatabaseHasUnmigratedRecordsError {
    pub projects: i64,
    pub threads: i64,
}

impl LegacyDatabaseHasUnmigratedRecordsError {
    pub fn message(&self) -> String {
        format!(
            "The current database is missing legacy records. Projects missing: {}. Threads missing: {}. Keep the old database for recovery.",
            self.projects, self.threads
        )
    }
    pub fn tag(&self) -> &'static str {
        "LegacyDatabaseHasUnmigratedRecordsError"
    }
}

/// `DiskSpaceCheckError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSpaceCheckError {
    pub path: String,
    pub cause: String,
}

impl DiskSpaceCheckError {
    pub fn message(&self) -> &'static str {
        "Could not check free disk space."
    }
    pub fn tag(&self) -> &'static str {
        "DiskSpaceCheckError"
    }
}

/// `LegacyOnlyRecords`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyOnlyRecords {
    pub projects: i64,
    pub threads: i64,
}

/// `DatabaseCompactStep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DatabaseCompactStep {
    PruneEvents,
    Vacuum,
    RebuildSearch,
    Checkpoint,
}

impl DatabaseCompactStep {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PruneEvents => "prune-events",
            Self::Vacuum => "vacuum",
            Self::RebuildSearch => "rebuild-search",
            Self::Checkpoint => "checkpoint",
        }
    }
}

/// Domain errors that pass through unwrapped (`isDomainError`).
#[derive(Debug, Clone, PartialEq)]
pub enum DatabaseMaintenanceDomainError {
    Missing(DatabaseMissingError),
    InUse(DatabaseInUseError),
}

#[derive(Debug, Clone, PartialEq)]
pub enum DatabaseMaintenanceError {
    Missing(DatabaseMissingError),
    InUse(DatabaseInUseError),
    Inspect(DatabaseInspectError),
    Compact(DatabaseCompactError),
    LegacyRemove(LegacyDatabaseRemoveError),
    LegacyUnmigrated(LegacyDatabaseHasUnmigratedRecordsError),
    DiskSpace(DiskSpaceCheckError),
}

impl DatabaseMaintenanceError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Missing(error) => error.tag(),
            Self::InUse(error) => error.tag(),
            Self::Inspect(error) => error.tag(),
            Self::Compact(error) => error.tag(),
            Self::LegacyRemove(error) => error.tag(),
            Self::LegacyUnmigrated(error) => error.tag(),
            Self::DiskSpace(error) => error.tag(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Missing(error) => error.message().to_string(),
            Self::InUse(error) => error.message(),
            Self::Inspect(error) => error.message().to_string(),
            Self::Compact(error) => error.message().to_string(),
            Self::LegacyRemove(error) => error.message().to_string(),
            Self::LegacyUnmigrated(error) => error.message(),
            Self::DiskSpace(error) => error.message().to_string(),
        }
    }

    /// `isDomainError`: Missing/InUse pass through; everything else is wrapped by the caller.
    pub fn is_domain_error(error: &DatabaseMaintenanceError) -> bool {
        matches!(
            error,
            DatabaseMaintenanceError::Missing(_) | DatabaseMaintenanceError::InUse(_)
        )
    }
}

impl std::fmt::Display for DatabaseMaintenanceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for DatabaseMaintenanceError {}

/// Storage figures from the PRAGMAs in `readStorage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatabaseStorage {
    pub database_bytes: i64,
    pub reclaimable_bytes: i64,
    pub incremental_vacuum_enabled: bool,
}

/// SQLite slice injected into the maintenance service.
pub type SqlFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<serde_json::Value>, String>> + Send>>
        + Send
        + Sync,
>;

// Holds an exclusive lock on the connection's database. In WAL mode this is
// refused while any other connection has the file open, even an idle one,
// which is how a running server or desktop app is detected.
pub async fn lock_exclusively(
    sql: &SqlFn,
    database_path: &str,
) -> Result<(), DatabaseMaintenanceError> {
    sql("PRAGMA busy_timeout = 0".to_string())
        .await
        .map_err(|cause| {
            DatabaseMaintenanceError::Compact(DatabaseCompactError {
                path: database_path.to_string(),
                cause,
            })
        })?;
    sql("PRAGMA main.locking_mode = EXCLUSIVE".to_string())
        .await
        .map_err(|cause| {
            DatabaseMaintenanceError::Compact(DatabaseCompactError {
                path: database_path.to_string(),
                cause,
            })
        })?;
    match sql("BEGIN EXCLUSIVE".to_string()).await {
        Ok(_) => {}
        Err(cause) if cause.contains("LOCK_TIMEOUT") || cause.contains("LockTimeoutError") => {
            return Err(DatabaseMaintenanceError::InUse(DatabaseInUseError::new(
                database_path,
                cause,
            )));
        }
        Err(cause) => {
            return Err(DatabaseMaintenanceError::Compact(DatabaseCompactError {
                path: database_path.to_string(),
                cause,
            }));
        }
    }
    sql("COMMIT".to_string()).await.map_err(|cause| {
        DatabaseMaintenanceError::Compact(DatabaseCompactError {
            path: database_path.to_string(),
            cause,
        })
    })?;
    Ok(())
}

pub async fn read_storage(sql: &SqlFn) -> Result<DatabaseStorage, String> {
    let pages = sql("PRAGMA page_count".to_string()).await?;
    let free = sql("PRAGMA freelist_count".to_string()).await?;
    let size = sql("PRAGMA page_size".to_string()).await?;
    let mode = sql("PRAGMA auto_vacuum".to_string()).await?;
    let page_size = size
        .first()
        .and_then(|row| row.get("page_size"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let page_count = pages
        .first()
        .and_then(|row| row.get("page_count"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let freelist = free
        .first()
        .and_then(|row| row.get("freelist_count"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let auto_vacuum = mode
        .first()
        .and_then(|row| row.get("auto_vacuum"))
        .and_then(serde_json::Value::as_i64);
    Ok(DatabaseStorage {
        database_bytes: page_count * page_size,
        reclaimable_bytes: freelist * page_size,
        incremental_vacuum_enabled: auto_vacuum == Some(2),
    })
}

/// Locate slice (`DatabaseMaintenance.locate`).
pub type LocateFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), DatabaseMissingError>> + Send>>
        + Send
        + Sync,
>;

/// Legacy-records read slice.
pub type ReadLegacyOnlyRecordsFn = Arc<
    dyn Fn(
            String,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<LegacyOnlyRecords, String>> + Send>>
        + Send
        + Sync,
>;

/// Path-exists probe slice.
pub type ExistsFn = Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Storage-probe slice.
pub type StorageForFn = Arc<
    dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Result<DatabaseStorage, String>> + Send>>
        + Send
        + Sync,
>;

/// `DatabaseMaintenance` service (lines 96–134 shape).
pub struct DatabaseMaintenance {
    pub locate: LocateFn,
    pub read_legacy_only_records: ReadLegacyOnlyRecordsFn,
    pub storage_for: StorageForFn,
}

pub fn legacy_path(database_path: &str) -> String {
    PathBuf::from(database_path)
        .parent()
        .map(|parent| parent.join("state.sqlite"))
        .unwrap_or_else(|| PathBuf::from("state.sqlite"))
        .to_string_lossy()
        .into_owned()
}

/// `make` (lines 173–319): builds the service over injected slices.
pub fn make(deps: DatabaseMaintenanceDeps) -> DatabaseMaintenance {
    let deps = Arc::new(deps);
    let locate_deps = Arc::clone(&deps);
    let locate: LocateFn = Arc::new(move |database_path| {
        let deps = Arc::clone(&locate_deps);
        Box::pin(async move {
            let exists = (deps.exists)(&database_path).await;
            if exists {
                Ok(())
            } else {
                Err(DatabaseMissingError::new(&database_path))
            }
        })
    });
    DatabaseMaintenance {
        locate,
        read_legacy_only_records: deps.read_legacy_only_records.clone(),
        storage_for: deps.storage_for.clone(),
    }
}

pub struct DatabaseMaintenanceDeps {
    pub exists: ExistsFn,
    pub read_legacy_only_records: ReadLegacyOnlyRecordsFn,
    pub storage_for: StorageForFn,
}

/// `inspect` (lines 208–233).
pub async fn inspect(
    maintenance: &DatabaseMaintenance,
    database_path: &str,
) -> Result<DatabaseInspectReport, DatabaseMaintenanceError> {
    maintenance.locate.clone()(database_path.to_string())
        .await
        .map_err(DatabaseMaintenanceError::Missing)?;
    let storage = (maintenance.storage_for)(database_path.to_string(), true)
        .await
        .map_err(|cause| {
            DatabaseMaintenanceError::Inspect(DatabaseInspectError {
                path: database_path.to_string(),
                cause,
            })
        })?;
    let legacy = legacy_path(database_path);
    let (legacy_database_bytes, legacy_only_records) = if !std::path::Path::new(&legacy).exists() {
        (None, None)
    } else {
        let size = std::fs::metadata(&legacy)
            .map(|metadata| metadata.len() as i64)
            .map_err(|cause| {
                DatabaseMaintenanceError::Inspect(DatabaseInspectError {
                    path: database_path.to_string(),
                    cause: cause.to_string(),
                })
            })?;
        let records =
            (maintenance.read_legacy_only_records)(legacy.clone(), database_path.to_string())
                .await
                .ok();
        (Some(size), records)
    };
    Ok(DatabaseInspectReport {
        database_bytes: storage.database_bytes,
        reclaimable_bytes: storage.reclaimable_bytes,
        incremental_vacuum_enabled: storage.incremental_vacuum_enabled,
        legacy_database_bytes,
        legacy_only_records,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseInspectReport {
    pub database_bytes: i64,
    pub reclaimable_bytes: i64,
    pub incremental_vacuum_enabled: bool,
    pub legacy_database_bytes: Option<i64>,
    pub legacy_only_records: Option<LegacyOnlyRecords>,
}

/// `compact` summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactSummary {
    pub deleted_event_count: i64,
    pub deleted_receipt_count: i64,
}

pub fn compact_steps() -> [DatabaseCompactStep; 4] {
    [
        DatabaseCompactStep::PruneEvents,
        DatabaseCompactStep::Vacuum,
        DatabaseCompactStep::RebuildSearch,
        DatabaseCompactStep::Checkpoint,
    ]
}

/// Search-rebuild slice for `compact`.
pub type RebuildSearchFn =
    Arc<dyn Fn(SqlFn) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// Compact-step observer slice.
pub type OnStepFn =
    dyn Fn(DatabaseCompactStep) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync;

/// `compact` (lines 235–278): lock, prune, vacuum to incremental, rebuild search, checkpoint.
pub async fn compact<F, Fut>(
    sql: &SqlFn,
    database_path: &str,
    prune_event_store: F,
    rebuild_search: RebuildSearchFn,
    on_step: &OnStepFn,
) -> Result<CompactSummary, DatabaseMaintenanceError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<CompactSummary, String>>,
{
    if !std::path::Path::new(database_path).exists() {
        return Err(DatabaseMaintenanceError::Missing(
            DatabaseMissingError::new(database_path),
        ));
    }
    let map_compact = |cause: String| {
        DatabaseMaintenanceError::Compact(DatabaseCompactError {
            path: database_path.to_string(),
            cause,
        })
    };
    lock_exclusively(sql, database_path)
        .await
        .map_err(|error| match error {
            DatabaseMaintenanceError::InUse(_) => error,
            other => other,
        })?;
    on_step(DatabaseCompactStep::PruneEvents).await;
    let summary = prune_event_store().await.map_err(map_compact)?;
    on_step(DatabaseCompactStep::Vacuum).await;
    // VACUUM is required to enable incremental auto_vacuum on existing databases.
    sql("PRAGMA auto_vacuum = INCREMENTAL".to_string())
        .await
        .map_err(map_compact)?;
    sql("VACUUM".to_string()).await.map_err(map_compact)?;
    on_step(DatabaseCompactStep::RebuildSearch).await;
    rebuild_search(Arc::clone(sql)).await.map_err(map_compact)?;
    on_step(DatabaseCompactStep::Checkpoint).await;
    sql("PRAGMA wal_checkpoint(TRUNCATE)".to_string())
        .await
        .map_err(map_compact)?;
    Ok(summary)
}

/// `removeLegacyDatabase` (lines 280–316).
pub async fn remove_legacy_database<F, Fut>(
    database_path: &str,
    platform: &str,
    check_history: F,
) -> Result<(), DatabaseMaintenanceError>
where
    F: FnOnce(String, String) -> Fut,
    Fut: Future<Output = Result<LegacyOnlyRecords, DatabaseMaintenanceError>>,
{
    let legacy = legacy_path(database_path);
    if !std::path::Path::new(&legacy).exists() {
        return Ok(());
    }
    let check = async {
        let counts = check_history(legacy.clone(), database_path.to_string()).await?;
        if counts.projects > 0 || counts.threads > 0 {
            return Err(DatabaseMaintenanceError::LegacyUnmigrated(
                LegacyDatabaseHasUnmigratedRecordsError {
                    projects: counts.projects,
                    threads: counts.threads,
                },
            ));
        }
        Ok(())
    };
    let remove_files = || {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{legacy}{suffix}"));
        }
    };
    if platform == "win32" {
        // Windows blocks unlink while any SQLite handle is open, including our own.
        check.await?;
        remove_files();
    } else {
        check.await?;
        remove_files();
    }
    Ok(())
}

pub fn layer(deps: DatabaseMaintenanceDeps) -> DatabaseMaintenance {
    make(deps)
}

/// `reclaimFiles` (lines 324–327).
pub fn reclaim_files(database_path: &str) -> (String, String) {
    let parent = PathBuf::from(database_path)
        .parent()
        .map(|parent| parent.to_path_buf())
        .unwrap_or_default();
    let request = parent
        .join("reclaim-requested")
        .to_string_lossy()
        .into_owned();
    let failure = parent.join("reclaim-failed").to_string_lossy().into_owned();
    (request, failure)
}

/// `sqliteTempDirectory` candidate search (lines 369–388).
pub fn sqlite_temp_directory(
    platform: &str,
    env: &std::collections::HashMap<String, String>,
    is_usable_dir: &dyn Fn(&str) -> bool,
    os_tmpdir: &str,
) -> String {
    if platform == "win32" {
        return os_tmpdir.to_string();
    }
    for directory in [
        env.get("SQLITE_TMPDIR").map(String::as_str),
        env.get("TMPDIR").map(String::as_str),
        Some("/var/tmp"),
        Some("/usr/tmp"),
        Some("/tmp"),
    ] {
        let Some(directory) = directory.filter(|value| !value.is_empty()) else {
            continue;
        };
        if is_usable_dir(directory) {
            return directory.to_string();
        }
    }
    ".".to_string()
}

/// `freeBytes` via statfs (injected for testability).
pub type FreeBytesFn = Arc<
    dyn Fn(&str) -> Pin<Box<dyn Future<Output = Result<i64, DiskSpaceCheckError>> + Send>>
        + Send
        + Sync,
>;

/// Space check (lines 400–421): needs the free space the repair needs when either filesystem has less.
pub fn reclaim_space_shortfall(
    database_free_bytes: i64,
    temp_free_bytes: i64,
    same_device: bool,
    live_bytes: i64,
) -> Option<SpaceShortfall> {
    // VACUUM copies the live pages to a temporary file, then writes them again to the WAL.
    let copy_bytes = ((live_bytes as f64) * 1.1).ceil() as i64;
    if same_device {
        return if database_free_bytes < 2 * copy_bytes {
            Some(SpaceShortfall {
                needed_bytes: 2 * copy_bytes,
                free_bytes: database_free_bytes,
            })
        } else {
            None
        };
    }
    if database_free_bytes < copy_bytes {
        return Some(SpaceShortfall {
            needed_bytes: copy_bytes,
            free_bytes: database_free_bytes,
        });
    }
    if temp_free_bytes < copy_bytes {
        return Some(SpaceShortfall {
            needed_bytes: copy_bytes,
            free_bytes: temp_free_bytes,
        });
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceShortfall {
    pub needed_bytes: i64,
    pub free_bytes: i64,
}

/// `runRequestedReclaim` (lines 330–366): one attempt per request, failure kept for Settings.
pub async fn run_requested_reclaim<F, Fut>(database_path: &str, compact_once: F) -> ReclaimOutcome
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<CompactSummary, DatabaseMaintenanceError>>,
{
    let (request, failure) = reclaim_files(database_path);
    if !std::path::Path::new(&request).exists() {
        return ReclaimOutcome::NoRequest;
    }
    // One attempt per request, so a repair killed midway (it rolls back) cannot delay later exits.
    if let Err(error) = std::fs::remove_file(&request)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return ReclaimOutcome::Failed(error.to_string());
    }
    match compact_once().await {
        Ok(summary) => {
            let _ = std::fs::remove_file(&failure);
            ReclaimOutcome::Reclaimed(summary)
        }
        Err(error) => {
            let message = if error.tag() == "DatabaseInUseError" {
                "Another program kept the database open. Close other Ortres apps and t3 commands on this machine, then try again.".to_string()
            } else {
                error.message()
            };
            let _ = std::fs::write(&failure, &message);
            ReclaimOutcome::Failed(message)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReclaimOutcome {
    NoRequest,
    Reclaimed(CompactSummary),
    Failed(String),
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS DatabaseMaintenance.test.ts branches (part-1 slice): errors, inspect shapes, reclaim
    #[test]
    fn error_messages_match_the_ts_source() {
        assert_eq!(
            DatabaseMissingError::new("/x/statev2.sqlite").message(),
            "No existing Ortres database was found in this data directory."
        );
        let in_use = DatabaseInUseError {
            path: "/x".to_string(),
            cause: "locked".to_string(),
            pid: Some(4321),
            service_managed: Some(true),
        };
        assert_eq!(
            in_use.message(),
            "Stop Ortres server process 4321 before repairing the database."
        );
        let unmanaged = DatabaseInUseError {
            service_managed: Some(false),
            ..in_use.clone()
        };
        assert_eq!(
            unmanaged.message(),
            "Stop Ortres server process 4321, which the background service did not start, before repairing the database."
        );
        let unnamed = DatabaseInUseError::new("/x", "locked");
        assert_eq!(
            unnamed.message(),
            "Stop the Ortres server and desktop app, including any version before 0.1.0, before repairing the database."
        );
        assert_eq!(
            DatabaseInspectError {
                path: "/x".into(),
                cause: "c".into()
            }
            .message(),
            "Could not read the database. Check that this user can open it."
        );
        assert_eq!(
            DatabaseCompactError {
                path: "/x".into(),
                cause: "c".into()
            }
            .message(),
            "Database compaction failed. Check that no other process has the database open and enough disk space is available."
        );
        assert_eq!(
            LegacyDatabaseRemoveError {
                path: "/x".into(),
                cause: "c".into()
            }
            .message(),
            "Could not delete the database from before 0.1.0. Check that both databases are readable and the data directory is writable."
        );
        assert_eq!(
            LegacyDatabaseHasUnmigratedRecordsError {
                projects: 2,
                threads: 3
            }
            .message(),
            "The current database is missing legacy records. Projects missing: 2. Threads missing: 3. Keep the old database for recovery."
        );
        assert_eq!(
            DiskSpaceCheckError {
                path: "/x".into(),
                cause: "c".into()
            }
            .message(),
            "Could not check free disk space."
        );
        assert_eq!(
            compact_steps().map(|step| step.as_str()),
            ["prune-events", "vacuum", "rebuild-search", "checkpoint"]
        );
    }

    #[tokio::test]
    async fn inspect_reports_storage_and_legacy_gap() {
        let directory = tempfile::tempdir().expect("tempdir");
        let database = directory.path().join("statev2.sqlite");
        std::fs::write(&database, "db").expect("db");
        std::fs::write(directory.path().join("state.sqlite"), "legacy").expect("legacy");
        let maintenance = make(DatabaseMaintenanceDeps {
            exists: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move { std::path::Path::new(&path).exists() })
            }),
            read_legacy_only_records: Arc::new(|_legacy, _current| {
                Box::pin(async move {
                    Ok(LegacyOnlyRecords {
                        projects: 2,
                        threads: 5,
                    })
                })
            }),
            storage_for: Arc::new(|_path, _readonly| {
                Box::pin(async move {
                    Ok(DatabaseStorage {
                        database_bytes: 4096,
                        reclaimable_bytes: 0,
                        incremental_vacuum_enabled: true,
                    })
                })
            }),
        });
        let report = inspect(&maintenance, &database.to_string_lossy())
            .await
            .expect("inspect");
        assert_eq!(report.database_bytes, 4096);
        assert!(report.incremental_vacuum_enabled);
        assert_eq!(report.legacy_database_bytes, Some(6));
        assert_eq!(
            report.legacy_only_records,
            Some(LegacyOnlyRecords {
                projects: 2,
                threads: 5
            })
        );

        let missing = directory.path().join("missing.sqlite");
        let error = inspect(&maintenance, &missing.to_string_lossy())
            .await
            .expect_err("missing");
        assert_eq!(error.tag(), "DatabaseMissingError");
        assert!(DatabaseMaintenanceError::is_domain_error(&error));
    }

    #[tokio::test]
    async fn compact_runs_the_steps_in_order() {
        let directory = tempfile::tempdir().expect("tempdir");
        let database = directory.path().join("statev2.sqlite");
        std::fs::write(&database, "db").expect("db");
        let statements = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&statements);
        let sql: SqlFn = Arc::new(move |statement| {
            let recorded = Arc::clone(&recorded);
            Box::pin(async move {
                recorded.lock().expect("lock").push(statement);
                Ok(vec![serde_json::json!({})])
            })
        });
        let steps = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
        let steps_clone = Arc::clone(&steps);
        let on_step: Arc<OnStepFn> = Arc::new(move |step| {
            let steps = Arc::clone(&steps_clone);
            Box::pin(async move {
                steps.lock().expect("lock").push(step.as_str());
            })
        });
        let rebuild: RebuildSearchFn = Arc::new(|_sql| Box::pin(async { Ok(()) }));
        let summary = compact(
            &sql,
            &database.to_string_lossy(),
            || async {
                Ok(CompactSummary {
                    deleted_event_count: 7,
                    deleted_receipt_count: 3,
                })
            },
            rebuild,
            &*on_step,
        )
        .await
        .expect("compact");
        assert_eq!(summary.deleted_event_count, 7);
        assert_eq!(summary.deleted_receipt_count, 3);
        assert_eq!(
            steps.lock().expect("lock").as_slice(),
            ["prune-events", "vacuum", "rebuild-search", "checkpoint"]
        );
        let statements = statements.lock().expect("lock");
        assert!(
            statements
                .iter()
                .any(|sql| sql == "PRAGMA auto_vacuum = INCREMENTAL")
        );
        assert!(statements.iter().any(|sql| sql == "VACUUM"));
        assert!(statements.iter().any(|sql| sql.contains("wal_checkpoint")));
    }

    #[tokio::test]
    async fn remove_legacy_refuses_unmigrated_records() {
        let directory = tempfile::tempdir().expect("tempdir");
        let database = directory.path().join("statev2.sqlite");
        std::fs::write(&database, "db").expect("db");
        std::fs::write(directory.path().join("state.sqlite"), "legacy").expect("legacy");
        let error = remove_legacy_database(&database.to_string_lossy(), "linux", |_, _| async {
            Ok(LegacyOnlyRecords {
                projects: 1,
                threads: 0,
            })
        })
        .await
        .expect_err("unmigrated");
        assert_eq!(error.tag(), "LegacyDatabaseHasUnmigratedRecordsError");
        assert!(directory.path().join("state.sqlite").exists());

        remove_legacy_database(&database.to_string_lossy(), "linux", |_, _| async {
            Ok(LegacyOnlyRecords {
                projects: 0,
                threads: 0,
            })
        })
        .await
        .expect("remove");
        assert!(!directory.path().join("state.sqlite").exists());
    }

    #[test]
    fn reclaim_helpers_match_the_ts_rules() {
        let (request, failure) = reclaim_files("/data/statev2.sqlite");
        assert!(request.ends_with("reclaim-requested"), "{request}");
        assert!(failure.ends_with("reclaim-failed"), "{failure}");

        // Same device needs 2x copy; cross-device needs 1x on each.
        assert_eq!(
            reclaim_space_shortfall(1_000, 1_000, true, 1_000).map(|s| s.needed_bytes),
            Some(2_200)
        );
        assert_eq!(reclaim_space_shortfall(2_200, 1_000, true, 1_000), None);
        assert_eq!(
            reclaim_space_shortfall(1_099, 99_999, false, 1_000).map(|s| s.free_bytes),
            Some(1_099)
        );
        assert_eq!(
            reclaim_space_shortfall(99_999, 1_099, false, 1_000).map(|s| s.free_bytes),
            Some(1_099)
        );
        assert_eq!(reclaim_space_shortfall(99_999, 99_999, false, 1_000), None);

        let env: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        assert_eq!(
            sqlite_temp_directory("win32", &env, &|_| true, "/win-temp"),
            "/win-temp"
        );
        assert_eq!(
            sqlite_temp_directory("linux", &env, &|dir| dir == "/tmp", "/win-temp"),
            "/tmp"
        );
        assert_eq!(
            sqlite_temp_directory("linux", &env, &|_| false, "/win-temp"),
            "."
        );
        let with_tmpdir: std::collections::HashMap<String, String> =
            std::collections::HashMap::from([("TMPDIR".to_string(), "/custom".to_string())]);
        assert_eq!(
            sqlite_temp_directory("linux", &with_tmpdir, &|dir| dir == "/custom", "/win-temp"),
            "/custom"
        );
    }

    #[tokio::test]
    async fn requested_reclaim_runs_once_and_keeps_failure() {
        let directory = tempfile::tempdir().expect("tempdir");
        let database = directory.path().join("statev2.sqlite");
        std::fs::write(&database, "db").expect("db");
        let (request, failure) = reclaim_files(&database.to_string_lossy());
        let outcome = run_requested_reclaim(&database.to_string_lossy(), || async {
            Ok(CompactSummary {
                deleted_event_count: 1,
                deleted_receipt_count: 2,
            })
        })
        .await;
        assert_eq!(outcome, ReclaimOutcome::NoRequest);

        std::fs::write(&request, "").expect("request");
        let outcome = run_requested_reclaim(&database.to_string_lossy(), || async {
            Ok(CompactSummary {
                deleted_event_count: 1,
                deleted_receipt_count: 2,
            })
        })
        .await;
        assert!(matches!(outcome, ReclaimOutcome::Reclaimed(_)));
        assert!(!std::path::Path::new(&request).exists());
        assert!(!std::path::Path::new(&failure).exists());

        std::fs::write(&request, "").expect("request");
        let outcome = run_requested_reclaim(&database.to_string_lossy(), || async {
            Err(DatabaseMaintenanceError::InUse(DatabaseInUseError::new(
                "db", "locked",
            )))
        })
        .await;
        assert!(matches!(outcome, ReclaimOutcome::Failed(_)));
        assert!(std::path::Path::new(&failure).exists());
        let message = std::fs::read_to_string(&failure).expect("failure file");
        assert!(
            message.contains("Another program kept the database open."),
            "{message}"
        );
    }
}
