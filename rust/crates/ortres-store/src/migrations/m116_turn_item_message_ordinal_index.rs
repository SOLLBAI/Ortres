#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/116_TurnItemMessageOrdinalIndex.ts`.

use rusqlite::Connection;

/// A projection read groups a thread's message items by `$.messageId` for each message's first
/// ordinal; without this index it parses every message item's payload. The expression and the
/// WHERE must stay identical to that query's, or SQLite will not use the index. `json_valid` keeps
/// a payload that is not JSON out of it: json_extract would fail its write.
pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_turn_items_message_ordinal_idx
    ON orchestration_v2_projection_turn_items(
      thread_id, json_extract(payload_json, '$.messageId'), ordinal
    )
    WHERE type IN ('user_message', 'assistant_message') AND json_valid(payload_json)
  ",
    )
    .map_err(|error| error.to_string())
}
