#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/142_AgentTaskOwnership.ts`.

use rusqlite::Connection;

/// A backlog item can be owned by one team, and confirmation marks it done even
/// though the flat status set has no dedicated "waiting" state. A part can ask
/// for a user decision, which rolls up to its parent's read model.
pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        "ALTER TABLE agent_tasks ADD COLUMN team_id TEXT",
        "ALTER TABLE agent_tasks ADD COLUMN requires_confirmation INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE agent_tasks ADD COLUMN confirmed_at TEXT",
        "ALTER TABLE agent_tasks ADD COLUMN needs_user INTEGER NOT NULL DEFAULT 0",
        // The team Tasks tab reads one team's work; unowned ad-hoc rows stay out.
        "
    CREATE INDEX IF NOT EXISTS idx_agent_tasks_team
    ON agent_tasks(project_id, team_id, updated_at DESC)
    WHERE team_id IS NOT NULL
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
