#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/132_IssueTrackerAccounts.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // Accounts added beside a standalone tracker's first one. The first keeps no row and binds
        // with a null account_id, so bindings saved before this migration still read the same.
        "
    CREATE TABLE IF NOT EXISTS issue_tracker_accounts (
      tracker TEXT NOT NULL,
      account_id TEXT NOT NULL,
      created_at TEXT NOT NULL,
      PRIMARY KEY (tracker, account_id)
    ) WITHOUT ROWID
  ",
        "ALTER TABLE issue_tracker_bindings ADD COLUMN account_id TEXT",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
