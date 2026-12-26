#![allow(dead_code)]

use rusqlite::Connection;
use serde_json::{Map, Value};

use super::{ProjectionRecordField, ProjectionRecordFilter, RecordsRead};
use crate::control_reads::{ControlReadError, in_read_transaction};

/// `getThreadRecords(threadId, ["runs", "attempts", "nodes", "runtimeRequests", "subagents",
/// "providerSessions"])`: what `planThreadDeletion` reads, keyed by those names, with `thread`.
pub fn get_deletion_records(
    connection: &Connection,
    thread_id: &str,
) -> Result<Value, ControlReadError> {
    const FIELDS: [ProjectionRecordField; 6] = [
        ProjectionRecordField::Runs,
        ProjectionRecordField::Attempts,
        ProjectionRecordField::Nodes,
        ProjectionRecordField::RuntimeRequests,
        ProjectionRecordField::Subagents,
        ProjectionRecordField::ProviderSessions,
    ];
    in_read_transaction(connection, thread_id, |connection| {
        let filter = ProjectionRecordFilter::default();
        let read = RecordsRead::open(connection, thread_id, &FIELDS, &filter)?;
        let run = read.run_records()?;
        let provider = read.provider_records()?;
        let records = [
            ("runs", run.runs),
            ("attempts", run.attempts),
            ("nodes", run.nodes),
            ("runtimeRequests", provider.runtime_requests),
            ("subagents", run.subagents),
            ("providerSessions", provider.provider_sessions),
        ];
        let thread = std::iter::once(("thread".to_owned(), read.thread));
        let records =
            (records.into_iter()).map(|(field, rows)| (field.to_owned(), Value::Array(rows)));
        Ok(Value::Object(thread.chain(records).collect::<Map<_, _>>()))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::thread_records::test_fixture::*;

    #[test]
    fn reads_every_record_a_deletion_plans_from() {
        let connection = database();
        let thread_id = settled_records(&connection);
        let requested = with(
            runtime_request("request:pending", "pending"),
            json!({ "nodeId": "node:settled-tool" }),
        );
        apply(
            &connection,
            "runtime-request.updated",
            &thread_id,
            requested,
        );
        let records = get_deletion_records(&connection, &thread_id).unwrap();
        let fields: Vec<_> = records.as_object().unwrap().keys().collect();
        let expected = [
            "thread",
            "runs",
            "attempts",
            "nodes",
            "runtimeRequests",
            "subagents",
            "providerSessions",
        ];
        assert_eq!(fields, expected);
        assert_eq!(records["thread"]["id"], thread_id.as_str());
        let count = |field: &str| records[field].as_array().unwrap().len();
        let stored = |table: &str| {
            let query = format!(
                "SELECT COUNT(*) FROM orchestration_v2_projection_{table} WHERE thread_id = ?1"
            );
            let count = connection.query_row(&query, [&thread_id], |row| row.get::<_, i64>(0));
            usize::try_from(count.unwrap()).unwrap()
        };
        // Nothing is left out as settled: a deletion ends whatever still runs.
        assert_eq!(count("runs"), stored("runs"));
        assert_eq!(count("nodes"), stored("nodes"));
        assert_eq!(count("subagents"), SETTLED_TASKS.len());
        assert_eq!(
            field(records["runtimeRequests"].as_array().unwrap(), "id"),
            ["request:pending"]
        );
    }

    #[test]
    fn names_a_thread_that_is_not_there() {
        let error = get_deletion_records(&database(), "thread:unknown").unwrap_err();
        assert!(matches!(error, ControlReadError::ThreadNotFound(_)));
    }
}
