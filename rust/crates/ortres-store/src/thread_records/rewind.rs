#![allow(dead_code)]

use rusqlite::Connection;
use serde_json::{Map, Value};

use super::{ProjectionRecordField, ProjectionRecordFilter, RecordsRead};
use crate::control_reads::{ControlReadError, in_read_transaction};

/// `getThreadRecords(threadId, ["runs", "attempts", "providerTurns", "nodes", "checkpoints"])`,
/// keyed by those names.
pub fn get_rewind_records(
    connection: &Connection,
    thread_id: &str,
) -> Result<Value, ControlReadError> {
    const FIELDS: [ProjectionRecordField; 5] = [
        ProjectionRecordField::Runs,
        ProjectionRecordField::Attempts,
        ProjectionRecordField::ProviderTurns,
        ProjectionRecordField::Nodes,
        ProjectionRecordField::Checkpoints,
    ];
    in_read_transaction(connection, thread_id, |connection| {
        let filter = ProjectionRecordFilter::default();
        let read = RecordsRead::open(connection, thread_id, &FIELDS, &filter)?;
        let run = read.run_records()?;
        let provider = read.provider_records()?;
        let records = [
            ("runs", run.runs),
            ("attempts", run.attempts),
            ("providerTurns", provider.provider_turns),
            ("nodes", run.nodes),
            ("checkpoints", provider.checkpoints),
        ];
        let records: Map<String, Value> = (records.into_iter())
            .map(|(field, rows)| (field.to_owned(), Value::Array(rows)))
            .collect();
        Ok(Value::Object(records))
    })
}
