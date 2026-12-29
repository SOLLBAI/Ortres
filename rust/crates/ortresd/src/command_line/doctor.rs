//! Port of `apps/server/src/cli/doctor.ts`: it shows what a home could do without, and repairs that
//! while no server has it.

use std::io::ErrorKind;
use std::path::Path;
use std::time::Instant;

use futures::FutureExt as _;
use ortres_store::database_maintenance::{
    DatabaseCompactError, DatabaseCompactStep, DatabaseInUseError, DatabaseInspectError,
    DatabaseMaintenanceError, DatabaseMissingError, LegacyDatabaseHasUnmigratedRecordsError,
    LegacyDatabaseRemoveError, LegacyOnlyRecords,
};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use tokio::sync::{mpsc, oneshot};

use super::Failure;
use super::home::{Home, Host, refuse_managed_policy};
use super::parse::Invocation;
use super::service::Machine;
use super::spec::{self, Flag, Kind, command, flag};
use super::terminal::Terminal;
use crate::cloud::boot_service::boot_service_unit_path::{BootService, BootServiceError};
use crate::cloud::boot_service::takeover::told;
use crate::server_ownership::{
    AcquireServerOwnershipError, HeldOwnershipLock, hold_server_ownership_lock,
};
use crate::server_runtime_state::read_live_server_runtime_state;
use crate::shutdown::{STOPPED_CODE, StopRequests};
use crate::without_node::database_repair::{COMMAND as NAME, compact_once};

const FIX: Flag = flag(
    "fix",
    Kind::Boolean,
    "Apply the recommended repairs without prompting.",
);
const DRY_RUN: Flag = flag(
    "dry-run",
    Kind::Boolean,
    "Show the repairs without changing anything, even with --fix.",
);
pub const COMMAND: spec::Command = command(
    NAME,
    "Inspect this Ortres data directory and repair it. Pauses and restarts the background service as needed.",
    &[spec::BASE_DIR, FIX, DRY_RUN],
    &[],
);

/// `DATABASE_COMPACTION_RECOMMENDED_BYTES` (packages/contracts).
const RECOMMENDED_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug)]
enum Stop {
    /// By Ctrl-C, which needs no words.
    Asked,
    Failed(Failure),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

impl From<DatabaseMaintenanceError> for Stop {
    fn from(error: DatabaseMaintenanceError) -> Self {
        Self::Failed(Failure::from(error.message()))
    }
}

impl From<BootServiceError> for Stop {
    fn from(error: BootServiceError) -> Self {
        Self::Failed(Failure::from(told(error)))
    }
}

/// As `toFixed` rounds. The unit is chosen after that, so a size just under 1 GiB reads "1.00 GiB",
/// not "1024.0 MiB".
fn format_bytes(bytes: u64) -> String {
    let bytes = u128::from(bytes);
    let tenths = (bytes * 10 + (1 << 19)) >> 20;
    let kibibytes = bytes.div_ceil(1024);
    if tenths >= 10 * 1024 {
        let hundredths = (bytes * 100 + (1 << 29)) >> 30;
        format!("{}.{:02} GiB", hundredths / 100, hundredths % 100)
    } else if kibibytes >= 1024 {
        format!("{}.{} MiB", tenths / 10, tenths % 10)
    } else {
        format!("{kibibytes} KiB")
    }
}

fn elapsed(since: Instant) -> String {
    let seconds = since.elapsed().as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

struct Legacy {
    bytes: u64,
    /// What only it has. `None` if that is not known.
    missing: Option<LegacyOnlyRecords>,
}

struct Status {
    database_bytes: u64,
    reclaimable_bytes: u64,
    shrinks: bool,
    /// The database from before 0.1.0.
    legacy: Option<Legacy>,
}

/// Never made here. The other database of [`legacy_only_records`] is named by a URI.
fn open(path: &Path, access: OpenFlags) -> rusqlite::Result<Connection> {
    let flags = access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
    Connection::open_with_flags(path, flags)
}

/// `readLegacyOnlyRecords`, over a connection to the old database.
fn legacy_only_records(legacy: &Connection, database: &Path) -> Result<LegacyOnlyRecords, String> {
    let current = reqwest::Url::from_file_path(database)
        .map_err(|()| format!("{} is not absolute", database.display()))?;
    let counted = legacy
        .execute(
            "ATTACH DATABASE ?1 AS current_v2",
            [format!("{current}?mode=ro")],
        )
        .and_then(|_| {
            legacy.query_row(
                "SELECT
                  (SELECT COUNT(*) FROM main.projection_projects legacy
                    WHERE legacy.deleted_at IS NULL AND NOT EXISTS (
                      SELECT 1 FROM current_v2.projection_projects current
                      WHERE current.project_id = legacy.project_id
                    )),
                  (SELECT COUNT(*) FROM main.projection_threads legacy
                    WHERE legacy.deleted_at IS NULL AND NOT EXISTS (
                      SELECT 1 FROM current_v2.orchestration_v2_projection_threads current
                      WHERE current.thread_id = legacy.thread_id
                    ))",
                [],
                |row| {
                    Ok(LegacyOnlyRecords {
                        projects: row.get(0)?,
                        threads: row.get(1)?,
                    })
                },
            )
        });
    counted.map_err(|error| error.to_string())
}

fn pragma(connection: &Connection, name: &str) -> rusqlite::Result<u64> {
    let sql = format!("PRAGMA {name}");
    let number: i64 = connection.query_row(&sql, [], |row| row.get(0))?;
    Ok(number.unsigned_abs())
}

/// Without the old database.
fn read_status(database: &Path) -> rusqlite::Result<Status> {
    let connection = open(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let page_size = pragma(&connection, "page_size")?;
    Ok(Status {
        database_bytes: pragma(&connection, "page_count")? * page_size,
        reclaimable_bytes: pragma(&connection, "freelist_count")? * page_size,
        shrinks: pragma(&connection, "auto_vacuum")? == 2,
        legacy: None,
    })
}

fn inspect(database: &Path) -> Result<Status, DatabaseMaintenanceError> {
    let path = database.to_string_lossy();
    if !database.exists() {
        let missing = DatabaseMissingError::new(&path);
        return Err(DatabaseMaintenanceError::Missing(missing));
    }
    let failed = |cause: String| {
        DatabaseMaintenanceError::Inspect(DatabaseInspectError {
            path: path.to_string(),
            cause,
        })
    };
    let mut status = read_status(database).map_err(|error| failed(error.to_string()))?;
    let legacy = database.with_file_name("state.sqlite");
    if legacy.exists() {
        let kept = std::fs::metadata(&legacy).map_err(|error| failed(error.to_string()))?;
        let connection = open(&legacy, OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
        status.legacy = Some(Legacy {
            bytes: kept.len(),
            missing: connection
                .and_then(|connection| legacy_only_records(&connection, database).ok()),
        });
    }
    Ok(status)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepairId {
    Database,
    Legacy,
}

struct Repair {
    id: RepairId,
    title: String,
    description: String,
    is_recommended: bool,
}

fn repairs(status: &Status) -> Vec<Repair> {
    let titled = |title: &str, is_recommended| {
        let mark = if is_recommended { " (recommended)" } else { "" };
        format!("{title}{mark}")
    };
    let mut repairs = Vec::new();
    if !status.shrinks || status.reclaimable_bytes > 0 {
        let is_recommended = !status.shrinks || status.reclaimable_bytes >= RECOMMENDED_BYTES;
        let what = if status.shrinks {
            "Returns unused space to disk."
        } else {
            "Returns unused space to disk and turns on automatic shrinking."
        };
        let size = format_bytes(status.database_bytes);
        repairs.push(Repair {
            id: RepairId::Database,
            title: titled("Reclaim database space", is_recommended),
            description: format!(
                "{what}\n  Rewrites the whole {size} database, which can take more than an hour on a large database or slow disk.\n  Pauses the background service, if installed, while it runs and may need temporary disk space."
            ),
            is_recommended,
        });
    }
    if let Some(Legacy {
        bytes,
        missing:
            Some(LegacyOnlyRecords {
                projects: 0,
                threads: 0,
            }),
    }) = &status.legacy
    {
        let size = format_bytes(*bytes);
        repairs.push(Repair {
            id: RepairId::Legacy,
            title: titled("Delete the database from before 0.1.0", false),
            description: format!(
                "Frees {size}.\n  Warning: after this, an Ortres version before 0.1.0 starts with no threads or settings, so you can no longer roll back."
            ),
            is_recommended: false,
        });
    }
    repairs
}

/// Holding the lock of a server refuses one that starts meanwhile, such as over SSH. Only the lock:
/// owning the home would also refuse the older service that this just stopped.
fn lock_home(home: &Home) -> Result<HeldOwnershipLock, Failure> {
    let path = home.runtime_state();
    hold_server_ownership_lock(&path).map_err(|error| match error {
        AcquireServerOwnershipError::AlreadyRunning(cause) => {
            let owner = read_live_server_runtime_state(&path);
            let in_use = DatabaseInUseError {
                path: home.database().to_string_lossy().into_owned(),
                cause: cause.to_string(),
                pid: owner.as_ref().map(|owner| owner.pid),
                service_managed: owner.map(|owner| owner.service_managed == Some(true)),
            };
            Failure::from(in_use.message())
        }
        error => Failure::from(error),
    })
}

fn step_label(step: DatabaseCompactStep) -> &'static str {
    match step {
        DatabaseCompactStep::PruneEvents => "Removing superseded events",
        DatabaseCompactStep::Vacuum => "Rewriting the database file",
        DatabaseCompactStep::RebuildSearch => "Rebuilding the search index",
        DatabaseCompactStep::Checkpoint => "Flushing the write-ahead log",
    }
}

/// Ctrl-C ends it before the next step, as a step cannot be cut off and the service must not start
/// again beside one.
async fn compact(
    home: &Home,
    stops: &mut StopRequests,
    terminal: &mut Terminal,
) -> Result<(), Stop> {
    let started = Instant::now();
    let _held = lock_home(home)?;
    let database = home.database();
    let size = || {
        let found = std::fs::metadata(&database).map(|found| found.len());
        found.map_err(|error| {
            DatabaseMaintenanceError::Compact(DatabaseCompactError {
                path: database.to_string_lossy().into_owned(),
                cause: error.to_string(),
            })
        })
    };
    let before = size()?;
    let (send, mut steps) = mpsc::unbounded_channel();
    let on_step = move |step: DatabaseCompactStep| {
        let (go, told_to_go) = oneshot::channel::<()>();
        let _ = send.send((step, go));
        async move {
            let _ = told_to_go.await;
        }
        .boxed()
    };
    let mut is_stopping = false;
    let compacted = {
        let compacting = compact_once(&database, &on_step);
        tokio::pin!(compacting);
        loop {
            tokio::select! {
                biased;
                () = stops.next(), if !is_stopping => is_stopping = true,
                Some((step, go)) = steps.recv() => {
                    if is_stopping {
                        return Err(Stop::Asked);
                    }
                    terminal.say(&format!("  [{}] {}", elapsed(started), step_label(step)));
                    let _ = go.send(());
                }
                compacted = &mut compacting => break compacted?,
            }
        }
    };
    terminal.say(&format!(
        "Done in {}: {} -> {}, {} superseded events removed.",
        elapsed(started),
        format_bytes(before),
        format_bytes(size()?),
        compacted.deleted_event_count
    ));
    Ok(())
}

/// Refused while anything else has it open.
fn open_alone(path: &Path) -> rusqlite::Result<Connection> {
    let connection = open(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    connection.execute_batch(
        "PRAGMA busy_timeout = 0; PRAGMA main.locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;",
    )?;
    Ok(connection)
}

/// `removeLegacyDatabase`: refuses while anything has it open, or if it has what the current one
/// has not.
fn remove_legacy(database: &Path) -> Result<(), DatabaseMaintenanceError> {
    let legacy = database.with_file_name("state.sqlite");
    if !legacy.exists() {
        return Ok(());
    }
    let path = legacy.to_string_lossy().into_owned();
    let failed = |cause: String| {
        DatabaseMaintenanceError::LegacyRemove(LegacyDatabaseRemoveError {
            path: path.clone(),
            cause,
        })
    };
    let connection = open_alone(&legacy).map_err(|error| match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
            DatabaseMaintenanceError::InUse(DatabaseInUseError::new(&path, error.to_string()))
        }
        _ => failed(error.to_string()),
    })?;
    let LegacyOnlyRecords { projects, threads } =
        legacy_only_records(&connection, database).map_err(failed)?;
    if projects > 0 || threads > 0 {
        return Err(DatabaseMaintenanceError::LegacyUnmigrated(
            LegacyDatabaseHasUnmigratedRecordsError { projects, threads },
        ));
    }
    // Windows does not delete a file that is open, not even by us. Elsewhere the lock is kept.
    let _held = (!cfg!(windows)).then_some(connection);
    // The database before its log, so that nothing is lost if one cannot be deleted.
    for suffix in ["", "-wal", "-shm"] {
        match std::fs::remove_file(format!("{path}{suffix}")) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(failed(error.to_string()));
            }
            _ => {}
        }
    }
    Ok(())
}

async fn answer(
    invocation: &Invocation,
    home: &Home,
    service: &BootService,
    terminal: &mut Terminal,
) -> Result<(), Stop> {
    let database = home.database();
    let status = inspect(&database)?;
    terminal.say(&format!(
        "Database: {}, {} reclaimable.",
        format_bytes(status.database_bytes),
        format_bytes(status.reclaimable_bytes)
    ));
    if let Some(legacy) = &status.legacy {
        terminal.say(&format!(
            "Database from before 0.1.0: {}, kept for rolling back.",
            format_bytes(legacy.bytes)
        ));
        match legacy.missing {
            None => terminal
                .say("  Could not check for missing projects or threads. Keep the old database."),
            Some(LegacyOnlyRecords { projects, threads }) if projects > 0 || threads > 0 => {
                let missing = LegacyDatabaseHasUnmigratedRecordsError { projects, threads };
                terminal.say(&format!("  {}", missing.message()));
            }
            Some(_) => {}
        }
    }
    let repairs = repairs(&status);
    if repairs.is_empty() {
        terminal.say("Nothing to repair.");
        return Ok(());
    }
    for repair in &repairs {
        terminal.say(&format!("\n{}\n  {}", repair.title, repair.description));
    }
    if invocation.is_on("dry-run") {
        terminal.say("\nDry run: nothing changed.");
        return Ok(());
    }
    let is_fix = invocation.is_on("fix");
    if !is_fix && !terminal.is_interactive {
        terminal
            .say("\nRun in a terminal to choose repairs, or pass --fix for the recommended ones.");
        return Ok(());
    }
    let recommended = repairs.iter().map(|repair| repair.is_recommended).collect();
    let picked: Vec<bool> = if is_fix {
        recommended
    } else {
        let choices: Vec<_> = repairs
            .iter()
            .map(|repair| (repair.title.as_str(), ""))
            .collect();
        let choosing = terminal.choose("\nChoose repairs to run", &choices, recommended);
        choosing.await.unwrap_or_default()
    };
    let is_picked = |id| {
        let mut picked = repairs.iter().zip(&picked);
        picked.any(|(repair, is_picked)| *is_picked && repair.id == id)
    };
    if !picked.contains(&true) {
        terminal.say(if is_fix {
            "No recommended repairs; nothing changed."
        } else {
            "No repairs selected; nothing changed."
        });
        return Ok(());
    }
    if is_picked(RepairId::Database) {
        // Before the service is stopped, which must then start again.
        let stops = StopRequests::new();
        let mut stops = stops.map_err(|error| Failure::from(error.to_string()))?;
        terminal.say("\nReclaiming database space. Each step is shown as it starts.");
        let repairing = compact(home, &mut stops, terminal);
        service.with_stopped(repairing).await?;
    }
    if is_picked(RepairId::Legacy) {
        remove_legacy(&database)?;
        terminal.say("\nDeleted the database from before 0.1.0.");
    }
    Ok(())
}

/// Returns the exit code.
pub async fn run(invocation: &Invocation, host: &Host) -> Result<i32, Failure> {
    refuse_managed_policy().await?;
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let service = Machine::of_process(&home).await.service;
    let mut terminal = Terminal::of_process(host);
    match answer(invocation, &home, &service, &mut terminal).await {
        Ok(()) => Ok(0),
        Err(Stop::Asked) => Ok(STOPPED_CODE),
        Err(Stop::Failed(failure)) => Err(failure),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "doctor_tests.rs"]
mod tests;
