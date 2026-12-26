//! `getPullRequestSnapshot` of `ProjectionStore.ts`.

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::shell_work_rows::select_shell_snapshot_sequence;
use crate::thread_payload::decode_pull_request_thread;
use crate::thread_pull_requests::{ChangeRequestHosts, thread_pull_requests_of};

const SAVEPOINT: &str = "ortres_pull_request_snapshot";

/// The stored threads and the sequence, as of one moment.
fn read_rows(
    connection: &Connection,
    thread_id: Option<&str>,
    unsettled_only: bool,
) -> Option<(Vec<String>, i64)> {
    let scope = match thread_id {
        None => " AND t.archived_at IS NULL",
        Some(_) => " AND t.thread_id = ?1",
    };
    let unsettled = if unsettled_only {
        " AND json_extract(t.payload_json, '$.settledAt') IS NULL
                AND json_extract(t.payload_json, '$.settledOverride') IS NOT 'settled'"
    } else {
        ""
    };
    let sql = format!(
        "SELECT t.payload_json FROM orchestration_v2_projection_threads t
          WHERE t.deleted_at IS NULL{scope}{unsettled}
          ORDER BY t.updated_at ASC, t.thread_id ASC"
    );
    connection
        .execute_batch(&format!("SAVEPOINT {SAVEPOINT}"))
        .ok()?;
    let read = || {
        let mut statement = connection.prepare_cached(&sql).ok()?;
        let payload = |row: &rusqlite::Row<'_>| row.get::<_, String>(0);
        let rows = match thread_id {
            None => statement.query_map(params![], payload),
            Some(thread_id) => statement.query_map(params![thread_id], payload),
        }
        .ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .ok()?;
        Some((rows, select_shell_snapshot_sequence(connection)?))
    };
    let read = read();
    let released = connection
        .execute_batch(&format!("RELEASE {SAVEPOINT}"))
        .is_ok();
    read.filter(|_| released)
}

/// `{ snapshotSequence, threads }`: every live thread that is not archived, or `thread_id` even
/// when archived. `None` when SQLite fails or a thread does not decode.
pub fn get_pull_request_snapshot(
    connection: &Connection,
    thread_id: Option<&str>,
    unsettled_only: bool,
    hosts: &dyn ChangeRequestHosts,
) -> Option<Value> {
    let (rows, snapshot_sequence) = read_rows(connection, thread_id, unsettled_only)?;
    let threads = rows
        .iter()
        .map(|payload| {
            let mut thread = decode_pull_request_thread(payload)?;
            thread["pullRequests"] = Value::Array(thread_pull_requests_of(hosts, &thread));
            Some(thread)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(json!({ "snapshotSequence": snapshot_sequence, "threads": threads }))
}

#[cfg(test)]
#[path = "pull_request_thread_snapshot_tests.rs"]
mod tests;
