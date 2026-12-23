use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    // Later indexes cover the same column prefixes; avoid maintaining duplicate B-trees.
    execute(
        conn,
        "DROP INDEX IF EXISTS idx_projection_threads_project_id",
    )?;
    execute(
        conn,
        "DROP INDEX IF EXISTS idx_projection_thread_messages_thread_created",
    )?;
    execute(
        conn,
        "DROP INDEX IF EXISTS idx_projection_thread_activities_thread_sequence",
    )?;
    execute(
        conn,
        "DROP INDEX IF EXISTS idx_projection_turns_thread_requested",
    )?;
    Ok(())
}
