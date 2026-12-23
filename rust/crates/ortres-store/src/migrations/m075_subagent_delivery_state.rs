#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/075_SubagentDeliveryState.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // Command reads skip settled subagents by delivery state. Read from payload_json, that parsed
        // every stored prompt; an added column sits after the payload's overflow pages, so the index
        // must cover the whole filter.
        "ALTER TABLE orchestration_v2_projection_subagents ADD COLUMN completion_delivery_state TEXT",
        "
    UPDATE orchestration_v2_projection_subagents
    SET completion_delivery_state = json_extract(payload_json, '$.completionDelivery.state')
    WHERE CASE WHEN json_valid(payload_json)
      THEN json_type(payload_json, '$.completionDelivery') IS NOT NULL
      ELSE 0 END
  ",
        "
    CREATE INDEX orchestration_v2_projection_subagents_settled_idx
    ON orchestration_v2_projection_subagents(thread_id, status, completion_delivery_state, run_id)
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
