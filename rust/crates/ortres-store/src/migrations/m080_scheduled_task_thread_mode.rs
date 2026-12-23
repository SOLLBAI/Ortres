#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/080_ScheduledTaskThreadMode.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        "ALTER TABLE scheduled_tasks ADD COLUMN thread_mode TEXT NOT NULL DEFAULT 'new_thread'",
        "UPDATE scheduled_tasks SET thread_mode = 'continue' WHERE thread_id IS NOT NULL",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
