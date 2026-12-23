use rusqlite::Connection;

use super::sql_steps::execute;

/// Keyset pagination needs both requested_at and turn_id indexed to avoid sorting all turns before LIMIT.
pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE INDEX IF NOT EXISTS idx_projection_turns_thread_keyset
    ON projection_turns(thread_id, requested_at, turn_id)
  ",
    )?;
    Ok(())
}
