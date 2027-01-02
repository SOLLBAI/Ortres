//! Port of the prompt suggestions persistence migration: one suggestion per thread.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS prompt_suggestions (thread_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, text TEXT NOT NULL, updated_seq INTEGER NOT NULL); CREATE INDEX IF NOT EXISTS prompt_suggestions_updated_seq ON prompt_suggestions (updated_seq);",
    )
    .map_err(|error| error.to_string())
}
