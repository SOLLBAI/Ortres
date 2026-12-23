#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/104_TurnItemConversationIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // The thread window finds its newest conversation rows here instead of walking the tool calls
    // between them. The read in ProjectionStore must spell this type list the same way.
    conn.execute_batch(
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_turn_items_conversation_idx
    ON orchestration_v2_projection_turn_items(thread_id, ordinal, type, run_id)
    WHERE type NOT IN (
      'command_execution', 'reasoning', 'file_change', 'file_search', 'web_search', 'dynamic_tool'
    )
  ",
    )
    .map_err(|error| error.to_string())
}
