use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    ALTER TABLE projection_thread_proposed_plans
    ADD COLUMN implemented_at TEXT
  ",
    )?;

    execute(
        conn,
        r"
    ALTER TABLE projection_thread_proposed_plans
    ADD COLUMN implementation_thread_id TEXT
  ",
    )?;
    Ok(())
}
