//! The repair of a database that does not shrink on its own, which needs the file for itself:
//! `compact` and `runRequestedReclaim` of DatabaseMaintenance.ts. It runs before this server opens
//! the database when Settings asked for it, and as `ortresd --without-node doctor` where nothing
//! starts the server again.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use futures::FutureExt as _;
use ortres_store::database_maintenance::{
    CompactSummary, DatabaseCompactError, DatabaseCompactStep, DatabaseMaintenanceError,
    DatabaseMissingError, OnStepFn, RebuildSearchFn, ReclaimOutcome, SqlFn, compact,
    run_requested_reclaim,
};
use ortres_store::migrations::rebuild_message_search;
use rusqlite::{Connection, ErrorCode, OpenFlags};

use super::{ARGUMENT, own_home};
use crate::cli::invocation::host_shell_word;
use crate::database_storage_host::{Shared, prune, rows_of, with_connection};

/// The first argument after [`ARGUMENT`].
pub const COMMAND: &str = "doctor";
/// Programs of a server that just stopped can hold the file for a moment.
const RETRIES: usize = 10;
const RETRY_DELAY: Duration = Duration::from_secs(1);

/// What Settings shows for a server that nothing starts again. Node names its own `t3 doctor`, which
/// need not be on a machine without Node.
pub fn command(platform: &str, program: &str, base_dir: &str) -> String {
    // PowerShell runs a quoted path only through the call operator.
    let call = if platform == "win32" { "& " } else { "" };
    let word = |text: &str| host_shell_word(platform, text);
    format!(
        "{call}{} {ARGUMENT} {COMMAND} --base-dir {}",
        word(program),
        word(base_dir)
    )
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    // Never made here.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(path, flags)?;
    ortres_db::prepare_writer(&connection)?;
    Ok(connection)
}

fn sql_over(connection: &Shared) -> SqlFn {
    let connection = Arc::clone(connection);
    Arc::new(move |sql| {
        let connection = Arc::clone(&connection);
        async move {
            let ran = with_connection(&connection, move |connection| {
                rows_of(connection, &sql).map_err(|error| match error.sqlite_error_code() {
                    // The name by which `lock_exclusively` knows it.
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
                        format!("LockTimeoutError: {error}")
                    }
                    _ => error.to_string(),
                })
            });
            ran.await
        }
        .boxed()
    })
}

async fn compact_once(
    database: &Path,
    on_step: &OnStepFn,
) -> Result<CompactSummary, DatabaseMaintenanceError> {
    let path = database.to_string_lossy().into_owned();
    if !database.exists() {
        let missing = DatabaseMissingError::new(&path);
        return Err(DatabaseMaintenanceError::Missing(missing));
    }
    let opened = open(database).map_err(|error| {
        DatabaseMaintenanceError::Compact(DatabaseCompactError {
            path: path.clone(),
            cause: error.to_string(),
        })
    })?;
    let connection: Shared = Arc::new(Mutex::new(opened));
    let (pruned, searched) = (Arc::clone(&connection), Arc::clone(&connection));
    let prune_event_store = || async move {
        let pruned = with_connection(&pruned, |connection| prune(connection, &mut || {})).await?;
        Ok(CompactSummary {
            deleted_event_count: pruned.deleted_event_count,
            deleted_receipt_count: pruned.deleted_receipt_count,
        })
    };
    let rebuild_search: RebuildSearchFn = Arc::new(move |_| {
        let connection = Arc::clone(&searched);
        async move {
            let rebuilt = with_connection(&connection, |connection| {
                rebuild_message_search(connection).map_err(|error| error.to_string())
            });
            rebuilt.await
        }
        .boxed()
    });
    let sql = sql_over(&connection);
    compact(&sql, &path, prune_event_store, rebuild_search, on_step).await
}

/// Refuses while anything else has the database open. Killed midway, it leaves the database as it
/// was or with whole pages of old events gone.
async fn compact_alone(
    database: &Path,
    on_step: &OnStepFn,
) -> Result<CompactSummary, DatabaseMaintenanceError> {
    for _ in 0..RETRIES {
        match compact_once(database, on_step).await {
            Err(DatabaseMaintenanceError::InUse(_)) => tokio::time::sleep(RETRY_DELAY).await,
            done => return done,
        }
    }
    compact_once(database, on_step).await
}

/// The repair that Settings asked for, if it did. A failure stays for Settings to show and does not
/// keep the server from starting.
pub async fn run_requested(database: &Path) {
    let path = database.to_string_lossy();
    let repair = || async {
        println!("Reclaiming database space. This can take minutes.");
        compact_alone(database, &|_| std::future::ready(()).boxed()).await
    };
    match run_requested_reclaim(&path, repair).await {
        ReclaimOutcome::NoRequest => {}
        ReclaimOutcome::Reclaimed(result) => {
            tracing::info!(?result, "Reclaimed database space");
        }
        ReclaimOutcome::Failed(message) => {
            tracing::warn!(message, "Database space reclamation failed");
        }
    }
}

fn step_label(step: DatabaseCompactStep) -> &'static str {
    match step {
        DatabaseCompactStep::PruneEvents => "Removing superseded events",
        DatabaseCompactStep::Vacuum => "Rewriting the database file",
        DatabaseCompactStep::RebuildSearch => "Rebuilding the search index",
        DatabaseCompactStep::Checkpoint => "Flushing the write-ahead log",
    }
}

/// `ortresd --without-node doctor --base-dir <folder>`. The usual home is never assumed.
pub async fn doctor(mut arguments: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let given = (arguments.next(), arguments.next(), arguments.next());
    let base_dir = match given {
        (Some(flag), Some(folder), None) if flag == "--base-dir" => PathBuf::from(folder),
        _ => bail!("usage: ortresd {ARGUMENT} {COMMAND} --base-dir <folder>"),
    };
    let state_dir = std::path::absolute(base_dir)?.join("userdata");
    let database = state_dir.join("statev2.sqlite");
    // Before the lock, which makes its file.
    let before = std::fs::metadata(&database)
        .with_context(|| format!("no database at {}", database.display()))?;
    let _held = own_home(&state_dir).await?;
    println!("Reclaiming database space. Each step is shown as it starts.");
    let repaired = compact_alone(&database, &|step| {
        println!("  {}", step_label(step));
        std::future::ready(()).boxed()
    });
    let repaired = repaired.await.map_err(|error| anyhow!(error.message()))?;
    println!(
        "Done: {} -> {} bytes, {} superseded events removed.",
        before.len(),
        std::fs::metadata(&database)?.len(),
        repaired.deleted_event_count
    );
    Ok(())
}

#[cfg(test)]
#[path = "database_repair_tests.rs"]
mod tests;
