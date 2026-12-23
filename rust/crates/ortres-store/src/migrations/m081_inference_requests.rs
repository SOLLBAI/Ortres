#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/081_InferenceRequests.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        "CREATE TABLE inference_requests (
    request_id TEXT PRIMARY KEY,
    server_id TEXT NOT NULL,
    model TEXT NOT NULL,
    thread_id TEXT,
    run_id TEXT,
    purpose TEXT NOT NULL,
    status TEXT NOT NULL,
    received_at INTEGER NOT NULL,
    queue_wait_ms INTEGER,
    ttft_ms INTEGER,
    decode_ms INTEGER,
    duration_ms INTEGER,
    prompt_tokens INTEGER,
    cached_prompt_tokens INTEGER,
    completion_tokens INTEGER
  )",
        "CREATE INDEX idx_inference_requests_received ON inference_requests(received_at)",
        "CREATE INDEX idx_inference_requests_thread
    ON inference_requests(thread_id, received_at) WHERE thread_id IS NOT NULL",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
