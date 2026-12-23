#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/129_WorktreePathKeyIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // Keep this expression identical to ProjectionStore's loose worktree filter.
    conn.execute_batch(
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_threads_worktree_path_key_idx
    ON orchestration_v2_projection_threads(
      CASE WHEN json_valid(payload_json)
        THEN lower(rtrim(replace(trim(json_extract(payload_json, '$.worktreePath')), '\\', '/'), '/'))
      END
    )
  ",
    )
    .map_err(|error| error.to_string())
}
