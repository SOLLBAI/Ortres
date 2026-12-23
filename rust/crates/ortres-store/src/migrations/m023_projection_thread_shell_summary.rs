use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    let _ = execute(
        conn,
        r"
    ALTER TABLE projection_threads
    ADD COLUMN latest_user_message_at TEXT
  ",
    );

    let _ = execute(
        conn,
        r"
    ALTER TABLE projection_threads
    ADD COLUMN pending_approval_count INTEGER NOT NULL DEFAULT 0
  ",
    );

    let _ = execute(
        conn,
        r"
    ALTER TABLE projection_threads
    ADD COLUMN pending_user_input_count INTEGER NOT NULL DEFAULT 0
  ",
    );

    let _ = execute(
        conn,
        r"
    ALTER TABLE projection_threads
    ADD COLUMN has_actionable_proposed_plan INTEGER NOT NULL DEFAULT 0
  ",
    );
    Ok(())
}
