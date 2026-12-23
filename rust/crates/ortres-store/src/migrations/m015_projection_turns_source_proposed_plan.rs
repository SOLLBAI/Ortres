use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    ALTER TABLE projection_turns
    ADD COLUMN source_proposed_plan_thread_id TEXT
  ",
    )?;

    execute(
        conn,
        r"
    ALTER TABLE projection_turns
    ADD COLUMN source_proposed_plan_id TEXT
  ",
    )?;
    Ok(())
}
