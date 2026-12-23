#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/130_DeferredSlashCommandIndex.ts`.

use rusqlite::Connection;

use super::m122_turn_start_read_indexes::DEFERRED_COMMAND_MESSAGE_CONDITION;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // The turn-start read now matches every slash command; a partial index is only used when its
        // predicate spells the read's condition, so rebuild the one migration 100 made.
        "DROP INDEX IF EXISTS orchestration_v2_projection_messages_deferred_command_idx",
        format!(
            "
    CREATE INDEX orchestration_v2_projection_messages_deferred_command_idx
    ON orchestration_v2_projection_messages(thread_id, created_at, message_id)
    WHERE {DEFERRED_COMMAND_MESSAGE_CONDITION}
  "
        )
        .as_str(),
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
