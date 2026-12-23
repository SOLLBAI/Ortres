use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_thread_sessions", "provider_instance_id")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_thread_sessions
      ADD COLUMN provider_instance_id TEXT
    ",
        )?;
    }

    execute(
        conn,
        r"
    CREATE INDEX IF NOT EXISTS idx_projection_thread_sessions_instance
    ON projection_thread_sessions(provider_instance_id)
  ",
    )?;
    Ok(())
}
