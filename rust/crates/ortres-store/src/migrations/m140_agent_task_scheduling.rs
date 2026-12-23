#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/140_AgentTaskScheduling.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // Scheduling metadata, kept separate from execution status. All four are
        // optional so an existing task decodes as unscheduled rather than failing.
        "
    ALTER TABLE agent_tasks ADD COLUMN scheduled_start TEXT
  ",
        "
    ALTER TABLE agent_tasks ADD COLUMN scheduled_end TEXT
  ",
        "
    ALTER TABLE agent_tasks ADD COLUMN timezone TEXT
  ",
        // `unscheduled` is the default: a task with no window belongs to the side
        // panel, never to the calendar grid.
        "
    ALTER TABLE agent_tasks ADD COLUMN scheduling_type TEXT NOT NULL DEFAULT 'unscheduled'
  ",
        // The calendar reads one date range at a time, so the window needs its own
        // index alongside the project index migration 139 already added.
        "
    CREATE INDEX IF NOT EXISTS idx_agent_tasks_window
    ON agent_tasks(project_id, scheduled_start, scheduled_end)
    WHERE scheduled_start IS NOT NULL
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
