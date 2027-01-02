#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/122_WorkflowOpenedRunReceipts.ts`.

use rusqlite::Connection;

/// Keeps the keys of runs that opened issues and pull requests started, so pruning a skipped run
/// does not let its item start another one.
pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
    CREATE TABLE IF NOT EXISTS workflow_opened_run_receipts (
      workflow TEXT NOT NULL,
      idempotency_key TEXT NOT NULL,
      PRIMARY KEY (workflow, idempotency_key)
    ) WITHOUT ROWID
  ",
    )
    .map_err(|error| error.to_string())
}
