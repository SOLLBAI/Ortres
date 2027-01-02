#![allow(dead_code)]

//! Adds the covering index for native session ownership lookups.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE INDEX orchestration_v2_projection_provider_threads_native_id_idx
         ON orchestration_v2_projection_provider_threads (
           driver,
           provider_instance_id,
           CASE WHEN json_valid(payload_json)
             THEN json_extract(payload_json, '$.nativeThreadRef.nativeId') END,
           thread_id
         )
         WHERE (CASE WHEN json_valid(payload_json)
           THEN json_extract(payload_json, '$.nativeThreadRef.nativeId') END) IS NOT NULL",
    )
    .map_err(|error| error.to_string())
}
