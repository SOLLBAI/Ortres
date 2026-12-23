#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/141_AgentTaskStatuses.ts`.

use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;

use crate::payload_scalars::format_iso_millis;

const SYSTEM_ACTOR: &str = r#"{"type":"system","label":"migration"}"#;

/// Removed statuses map to the closest remaining one (backlog to todo and completed to cancelled)
/// with a status update recorded for each.
pub(super) fn run(conn: &Connection) -> Result<(), String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    let now_iso =
        format_iso_millis(i64::try_from(now.as_millis()).map_err(|error| error.to_string())?);
    [
        // Recorded before the rows move, so the update can still see the old status.
        "
    INSERT INTO agent_task_updates (update_id, task_id, at, actor_json, kind, message, status, progress)
    SELECT 'task-update:141-backlog:' || task_id, task_id, ?1, ?2, 'status',
           'Moved to To do; the backlog status was removed.', 'todo', NULL
    FROM agent_tasks WHERE status = 'backlog'
  ",
        "
    INSERT INTO agent_task_updates (update_id, task_id, at, actor_json, kind, message, status, progress)
    SELECT 'task-update:141-completed:' || task_id, task_id, ?1, ?2, 'status',
           'Moved to Cancelled; the completed status was removed.', 'cancelled', NULL
    FROM agent_tasks WHERE status = 'completed'
  ",
        "
    UPDATE agent_tasks
    SET status = 'todo', updated_at = ?1, updated_by_json = ?2
    WHERE status = 'backlog'
  ",
        // A cancelled task is terminal, so it carries a date like every other close.
        "
    UPDATE agent_tasks
    SET status = 'cancelled',
        completed_at = COALESCE(completed_at, ?1),
        updated_at = ?1,
        updated_by_json = ?2
    WHERE status = 'completed'
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute(sql, (&now_iso, SYSTEM_ACTOR)).map(drop))
    .map_err(|error| error.to_string())
}
