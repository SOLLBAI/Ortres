#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/123_DelegatedTaskReadIndexes.ts`.

use rusqlite::Connection;

/// `DELEGATED_TASK_MESSAGE_CONDITION` in `orchestration-v2/delegatedTaskMessage.ts`. A copy of the one
/// in `ortres-orchestration`, which depends on this crate.
const DELEGATED_TASK_MESSAGE_CONDITION: &str = "role = 'user' AND json_valid(payload_json) AND (\n  json_extract(payload_json, '$.notification.source.kind') = 'monitor'\n  OR json_extract(payload_json, '$.delegatedCompletion') IS NOT NULL\n)";

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // Finalizing a delegated task finds its tasks' runs and the child's wakes without reading the
        // child's history. ProjectionStore.getDelegatedChildControls and the delegatedTaskMessagesOnly read
        // must spell the same expressions.
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_runs_delegated_task_idx
    ON orchestration_v2_projection_runs(thread_id, json_extract(payload_json, '$.delegatedTaskId'))
    WHERE json_valid(payload_json) AND json_extract(payload_json, '$.delegatedTaskId') IS NOT NULL
  ",
        format!(
            "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_messages_delegated_task_idx
    ON orchestration_v2_projection_messages(thread_id, created_at, message_id)
    WHERE {DELEGATED_TASK_MESSAGE_CONDITION}
  "
        )
        .as_str(),
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
