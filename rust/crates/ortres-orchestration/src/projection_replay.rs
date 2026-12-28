#![allow(clippy::unwrap_used)]

//! Port of `apps/server/src/orchestration-v2/testkit/ProjectionReplay.ts`: the projections must
//! equal a replay of an event log that nothing was pruned from.

use futures::stream::TryStreamExt as _;
use ortres_store::projection_apply::{ProjectionWriter, record_projected_sequence};
use ortres_store::shell_snapshot::ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION;
use ortres_store::thread_projection::{ThreadProjectionRead, read_thread_projection};
use ortres_store::thread_pull_requests::ChangeRequestHosts;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::event_sink::sql_context::SqlEventSink;
use crate::event_store::EventStoreV2Shape as _;
use crate::sql_client::SqlClient;

const TABLES: [&str; 18] = [
    "projection_context_transfers",
    "projection_context_handoffs",
    "projection_checkpoints",
    "projection_checkpoint_scopes",
    "projection_turn_items",
    "projection_plans",
    "projection_messages",
    "projection_runtime_requests",
    "projection_provider_turns",
    "projection_provider_threads",
    "projection_provider_session_bindings",
    "projection_provider_sessions",
    "projection_subagents",
    "projection_nodes",
    "projection_run_attempts",
    "projection_runs",
    "projection_threads",
    "turn_item_positions",
];

fn thread_ids(connection: &Connection, query: &str) -> Vec<String> {
    let mut statement = connection.prepare(query).unwrap();
    let ids = statement.query_map([], |row| row.get(0)).unwrap();
    ids.collect::<rusqlite::Result<_>>().unwrap()
}

/// `verify`: every created thread has a projection that can be read, up to the last event.
pub(crate) async fn verify(sql: &SqlClient, sink: &SqlEventSink) -> bool {
    let sequence = sink.writes.event_store.latest_sequence(None).await.unwrap();
    sql.run(|connection| {
        let expected = thread_ids(
            connection,
            "SELECT DISTINCT stream_id FROM orchestration_events
             WHERE application_event_version = 2
               AND aggregate_kind = 'thread'
               AND event_type = 'thread.created'
             ORDER BY stream_id ASC",
        );
        let actual = thread_ids(
            connection,
            "SELECT thread_id FROM orchestration_v2_projection_threads ORDER BY thread_id",
        );
        let readable = actual.iter().all(|thread_id| {
            let read = read_thread_projection(connection, thread_id).unwrap();
            matches!(read, ThreadProjectionRead::Projection(_))
        });
        let (schema_version, last_sequence): (i64, i64) = connection
            .query_row(
                "SELECT schema_version, last_sequence
                 FROM orchestration_v2_projection_metadata
                 WHERE projection_name = 'thread-projections'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        readable
            && expected == actual
            && schema_version == ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION
            && last_sequence as f64 == sequence
    })
    .await
}

/// `rebuild`: the projections, made again from the whole event log.
pub(crate) async fn rebuild(
    sql: &SqlClient,
    sink: &SqlEventSink,
    hosts: &dyn ChangeRequestHosts,
) -> bool {
    let events = sink.writes.event_store.read(None, None, None, None, None);
    let events: Vec<Value> = events.try_collect().await.unwrap();
    sql.run(|connection| {
        connection.execute_batch("BEGIN").unwrap();
        for table in TABLES {
            connection
                .execute(&format!("DELETE FROM orchestration_v2_{table}"), [])
                .unwrap();
        }
        let writer = ProjectionWriter { connection, hosts };
        for stored in &events {
            let event = &stored["event"];
            writer.apply(event, None).unwrap();
            if event["type"] == "turn-item.updated" {
                connection
                    .execute(
                        "INSERT INTO orchestration_v2_turn_item_positions
                           (thread_id, turn_item_id, ordinal)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(thread_id, turn_item_id)
                         DO UPDATE SET ordinal = excluded.ordinal",
                        params![
                            event["threadId"].as_str(),
                            event["payload"]["id"].as_str(),
                            event["payload"]["ordinal"].as_i64(),
                        ],
                    )
                    .unwrap();
            }
        }
        let last = events.last().unwrap()["sequence"].as_f64().unwrap();
        record_projected_sequence(connection, last as i64, "2026-10-06T14:00:00.000Z").unwrap();
        connection.execute_batch("COMMIT").unwrap();
    })
    .await;
    verify(sql, sink).await
}
