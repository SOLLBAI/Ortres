#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/105_CommandReadIndexes.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // Every command reads its thread's nodes without the settled leaves. This index lets that read
        // seek the nodes it keeps instead of fetching each finished tool call to drop it. The
        // omitSettledLeafNodes read in ProjectionStore must spell this expression the same way.
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_nodes_settled_leaf_idx
    ON orchestration_v2_projection_nodes(
      thread_id,
      (kind IN ('tool_call', 'assistant_message', 'reasoning')
        AND status IN ('completed', 'interrupted', 'failed', 'cancelled', 'rolled_back')
        AND run_id IS NOT NULL)
    )
  ",
        // A dispatcher thread is the source of thousands of consumed transfers. With status in the
        // index, a read of the pending ones no longer fetches each consumed row to check it.
        "DROP INDEX IF EXISTS orchestration_v2_projection_context_transfers_source_thread_idx",
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_context_transfers_source_thread_status_idx
    ON orchestration_v2_projection_context_transfers(source_thread_id, status)
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
