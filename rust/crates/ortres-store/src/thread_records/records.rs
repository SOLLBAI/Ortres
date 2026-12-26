#![allow(dead_code)]

//! `getThreadRecords` and `getProviderControlContext` of `ProjectionStore.ts`, for callers that need
//! turn items too.

use rusqlite::{Connection, ToSql};
use serde_json::Value;

use super::{
    ProjectionRecordField, ProjectionRecordFilter, RecordQuery, RecordsRead, matches_nothing,
    thread_column,
};
use crate::control_reads::{
    ControlReadError, ReadCause, control_read_error, decode_rows, in_read_transaction,
    require_thread,
};
use crate::projection_provider_payloads::{
    decode_provider_thread_payload, decode_provider_turn_payload,
};
use crate::projection_run_payloads::{
    ProjectionPayload, decode_message_payload, decode_run_attempt_payload, decode_run_payload,
};
use crate::turn_item_payload::decode_turn_item_payload;

/// `ProjectionRecords`. A collection that was not asked for is empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadRecords {
    pub thread: Value,
    pub runs: Vec<Value>,
    pub attempts: Vec<Value>,
    pub nodes: Vec<Value>,
    pub subagents: Vec<Value>,
    pub plans: Vec<Value>,
    pub turn_items: Vec<Value>,
    pub provider_sessions: Vec<Value>,
    pub provider_threads: Vec<Value>,
    pub provider_turns: Vec<Value>,
    pub runtime_requests: Vec<Value>,
    pub checkpoint_scopes: Vec<Value>,
    pub checkpoints: Vec<Value>,
    pub context_handoffs: Vec<Value>,
    pub context_transfers: Vec<Value>,
}

impl RecordsRead<'_> {
    /// `turnItemMatch`.
    fn turn_item_match(&self, query: &mut RecordQuery) -> String {
        let filter = self.filter;
        let column = thread_column(filter.turn_item_node_ids.is_some(), "thread_id");
        let requests = query.and_in(
            "json_extract(payload_json, '$.requestId')",
            &filter.turn_item_request_ids,
        );
        let types = query.and_in("type", &filter.turn_item_types);
        let statuses = query.and_in("status", &filter.turn_item_statuses);
        let run = filter
            .turn_item_run_id
            .as_ref()
            .map_or_else(String::new, |id| {
                format!("AND run_id = {}", query.bind(id.clone()))
            });
        let nodes = query.and_in("node_id", &filter.turn_item_node_ids);
        let runs = filter
            .turn_item_run_ids
            .as_ref()
            .map_or_else(String::new, |ids| {
                let named: Vec<String> = ids.iter().flatten().cloned().collect();
                let named = query.list(&named);
                let without_run = query.bind(i64::from(ids.contains(&None)));
                format!("AND (run_id IN {named} OR ({without_run} = 1 AND run_id IS NULL))")
            });
        format!(
            "{column} = ?1
        {requests}
        {types}
        {statuses}
        {run}
        {nodes}
        {runs}"
        )
    }

    fn turn_items_query(&self) -> Option<RecordQuery> {
        let filter = self.filter;
        if !self.reads(ProjectionRecordField::TurnItems)
            || matches_nothing(&[
                &filter.turn_item_request_ids,
                &filter.turn_item_types,
                &filter.turn_item_statuses,
                &filter.turn_item_node_ids,
            ])
            || filter.turn_item_run_ids.as_ref().is_some_and(Vec::is_empty)
        {
            return None;
        }
        let mut query = RecordQuery::new(self.thread_id);
        let matches = self.turn_item_match(&mut query);
        let matches = if filter.turn_item_types.is_none() {
            matches
        } else {
            // Seeks the type index. Sorted, SQLite would walk the thread by ordinal instead.
            format!(
                "rowid IN (
                    SELECT rowid FROM orchestration_v2_projection_turn_items
                    WHERE {matches}
                  )"
            )
        };
        Some(query.with_sql(format!(
            "SELECT payload_json
                FROM orchestration_v2_projection_turn_items
                WHERE {matches}
                ORDER BY ordinal ASC, turn_item_id ASC"
        )))
    }
}

/// `getThreadRecords`. Messages are ordered by their turn items and a compacted thread narrows its
/// prompts; neither is ported, so a read that asks for messages or `since_last_compaction` fails.
pub fn get_thread_records(
    connection: &Connection,
    thread_id: &str,
    fields: &[ProjectionRecordField],
    filter: &ProjectionRecordFilter,
) -> Result<ThreadRecords, ControlReadError> {
    if fields.contains(&ProjectionRecordField::Messages) || filter.since_last_compaction.is_some() {
        return Err(ControlReadError::read(thread_id, ReadCause::HandBack));
    }
    in_read_transaction(connection, thread_id, |connection| {
        let read = RecordsRead::open(connection, thread_id, fields, filter)?;
        let run = read.run_records()?;
        let provider = read.provider_records()?;
        let turn_items = read.rows(read.turn_items_query(), |row| {
            decode_turn_item_payload(row).into()
        })?;
        Ok(ThreadRecords {
            thread: read.thread,
            runs: run.runs,
            attempts: run.attempts,
            nodes: run.nodes,
            subagents: run.subagents,
            plans: run.plans,
            turn_items,
            provider_sessions: provider.provider_sessions,
            provider_threads: provider.provider_threads,
            provider_turns: provider.provider_turns,
            runtime_requests: provider.runtime_requests,
            checkpoint_scopes: provider.checkpoint_scopes,
            checkpoints: provider.checkpoints,
            context_handoffs: provider.context_handoffs,
            context_transfers: provider.context_transfers,
        })
    })
}

/// `ProjectionProviderControlTarget`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectionProviderControlTarget {
    pub provider_thread_id: String,
    pub provider_turn_id: String,
    pub attempt_id: Option<String>,
    pub message_id: Option<String>,
}

/// `ProjectionProviderControlContext`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectionProviderControlContext {
    pub provider_thread: Option<Value>,
    pub provider_turn: Option<Value>,
    pub attempt: Option<Value>,
    pub message: Option<Value>,
    pub run: Option<Value>,
}

fn first_row(
    connection: &Connection,
    thread_id: &str,
    sql: &str,
    params: &[&dyn ToSql],
    decode: fn(&str) -> ProjectionPayload,
) -> Result<Option<Value>, ControlReadError> {
    let rows = connection
        .prepare_cached(sql)
        .and_then(|mut statement| {
            let mut rows = statement.query_map(params, |row| row.get::<_, String>(0))?;
            rows.next().transpose()
        })
        .map_err(control_read_error(thread_id))?;
    Ok(decode_rows(thread_id, rows.as_slice(), decode)?.pop())
}

/// `getProviderControlContext`.
pub fn get_provider_control_context(
    connection: &Connection,
    thread_id: &str,
    target: &ProjectionProviderControlTarget,
) -> Result<ProjectionProviderControlContext, ControlReadError> {
    in_read_transaction(connection, thread_id, |connection| {
        require_thread(connection, thread_id)?;
        let first = |sql: &str, id: &dyn ToSql, decode: fn(&str) -> ProjectionPayload| {
            first_row(connection, thread_id, sql, &[&thread_id, id], decode)
        };
        let provider_thread = first(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads
            WHERE provider_thread_id = ?2 AND (
              thread_id = ?1
              OR owner_node_id IN (
                SELECT owner.node_id
                FROM orchestration_v2_projection_provider_threads AS owned
                  INDEXED BY orchestration_v2_projection_provider_threads_owner_idx
                CROSS JOIN orchestration_v2_projection_nodes AS owner
                  ON owner.node_id = owned.owner_node_id
                WHERE owned.owner_node_id IS NOT NULL AND owner.thread_id = ?1
              )
              OR provider_thread_id IN (SELECT provider_thread_id FROM orchestration_v2_projection_subagents WHERE thread_id = ?1)
            )",
            &target.provider_thread_id,
            decode_provider_thread_payload,
        )?;
        let provider_turn = first(
            "SELECT payload_json FROM orchestration_v2_projection_provider_turns
            WHERE thread_id = ?1 AND provider_turn_id = ?2",
            &target.provider_turn_id,
            decode_provider_turn_payload,
        )?;
        let attempt = match &target.attempt_id {
            None => None,
            Some(id) => first(
                "SELECT payload_json FROM orchestration_v2_projection_run_attempts
              WHERE thread_id = ?1 AND attempt_id = ?2",
                id,
                decode_run_attempt_payload,
            )?,
        };
        let message = match &target.message_id {
            None => None,
            Some(id) => first(
                "SELECT payload_json FROM orchestration_v2_projection_messages
              WHERE thread_id = ?1 AND message_id = ?2",
                id,
                decode_message_payload,
            )?,
        };
        let run = match &provider_turn {
            Some(provider_turn) if target.message_id.is_some() => first(
                "SELECT payload_json FROM orchestration_v2_projection_runs
            WHERE thread_id = ?1 AND json_extract(payload_json, '$.activeAttemptId') IS ?2
            ORDER BY ordinal ASC LIMIT 1",
                &provider_turn.get("runAttemptId").and_then(Value::as_str),
                decode_run_payload,
            )?,
            _ => None,
        };
        Ok(ProjectionProviderControlContext {
            provider_thread,
            provider_turn,
            attempt,
            message,
            run,
        })
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::thread_records::ProjectionRecordField::{Messages, Nodes, TurnItems};
    use crate::thread_records::SinceLastCompaction;
    use crate::thread_records::test_fixture::*;

    /// Five turn items of `thread:items`; `item:other` belongs to no run.
    fn items(connection: &Connection) -> String {
        let thread_id = "thread:items".to_owned();
        apply(connection, "thread.created", &thread_id, thread(&thread_id));
        for (ordinal, id, patch) in [
            (
                1,
                "item:command",
                json!({ "type": "command_execution", "status": "running", "runId": "run:1", "input": "ls" }),
            ),
            (
                2,
                "item:done",
                json!({ "type": "command_execution", "status": "completed", "runId": "run:1", "input": "ls" }),
            ),
            (
                4,
                "item:other",
                json!({ "type": "command_execution", "status": "running", "runId": null, "input": "ls" }),
            ),
            (
                3,
                "item:approval",
                json!({
                    "type": "approval_request", "status": "waiting", "runId": "run:2",
                    "nodeId": "node:approval", "requestId": "request:1",
                    "requestKind": "command", "prompt": "Run ls?",
                }),
            ),
        ] {
            let item = turn_item(&thread_id, id, ordinal, patch);
            apply(connection, "turn-item.updated", &thread_id, item);
        }
        thread_id
    }

    fn read_items(connection: &Connection, filter: ProjectionRecordFilter) -> Vec<String> {
        let read = get_thread_records(connection, "thread:items", &[TurnItems], &filter).unwrap();
        (ids(&read.turn_items).into_iter())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn reads_turn_items_in_order_and_through_every_filter() {
        let connection = database();
        items(&connection);
        let all = ["item:command", "item:done", "item:approval", "item:other"];
        assert_eq!(read_items(&connection, Default::default()), all);
        for (filter, expected) in [
            (
                ProjectionRecordFilter {
                    turn_item_types: some(&["command_execution", "dynamic_tool"]),
                    turn_item_statuses: some(&["pending", "running", "waiting"]),
                    ..Default::default()
                },
                vec!["item:command", "item:other"],
            ),
            (
                ProjectionRecordFilter {
                    turn_item_run_ids: Some(vec![Some("run:2".to_owned()), None]),
                    ..Default::default()
                },
                vec!["item:approval", "item:other"],
            ),
            (
                ProjectionRecordFilter {
                    turn_item_run_ids: Some(vec![Some("run:1".to_owned())]),
                    ..Default::default()
                },
                vec!["item:command", "item:done"],
            ),
            (
                ProjectionRecordFilter {
                    turn_item_run_id: Some("run:2".to_owned()),
                    ..Default::default()
                },
                vec!["item:approval"],
            ),
            (
                ProjectionRecordFilter {
                    turn_item_request_ids: some(&["request:1"]),
                    turn_item_types: some(&["approval_request", "user_input_request"]),
                    ..Default::default()
                },
                vec!["item:approval"],
            ),
            (
                ProjectionRecordFilter {
                    turn_item_node_ids: some(&["node:approval"]),
                    ..Default::default()
                },
                vec!["item:approval"],
            ),
            (
                ProjectionRecordFilter {
                    turn_item_request_ids: some(&[]),
                    ..Default::default()
                },
                vec![],
            ),
            (
                ProjectionRecordFilter {
                    turn_item_run_ids: Some(vec![]),
                    ..Default::default()
                },
                vec![],
            ),
        ] {
            assert_eq!(
                read_items(&connection, filter.clone()),
                expected,
                "{filter:?}"
            );
        }
    }

    #[test]
    fn reads_only_the_fields_that_were_asked_for() {
        let connection = database();
        let thread_id = settled_records(&connection);
        let filter = ProjectionRecordFilter::default();
        let read = get_thread_records(&connection, &thread_id, &[Nodes], &filter).unwrap();
        assert_eq!(read.thread["id"], json!(thread_id));
        assert!(!read.nodes.is_empty());
        let expected = ThreadRecords {
            thread: read.thread.clone(),
            nodes: read.nodes.clone(),
            ..Default::default()
        };
        assert_eq!(read, expected);
    }

    #[test]
    fn refuses_the_reads_it_would_answer_differently() {
        let connection = database();
        let thread_id = items(&connection);
        let compaction = ProjectionRecordFilter {
            since_last_compaction: Some(SinceLastCompaction::default()),
            ..Default::default()
        };
        for (fields, filter) in [
            ([Messages], ProjectionRecordFilter::default()),
            ([TurnItems], compaction),
        ] {
            let error = get_thread_records(&connection, &thread_id, &fields, &filter).unwrap_err();
            assert!(matches!(
                error,
                ControlReadError::Read(error) if matches!(error.cause, ReadCause::HandBack)
            ));
        }
        let missing = get_thread_records(&connection, "gone", &[TurnItems], &Default::default());
        assert!(matches!(missing, Err(ControlReadError::ThreadNotFound(_))));
    }

    #[test]
    fn reads_what_a_provider_control_targets() {
        let connection = database();
        let thread_id = "thread:control";
        apply(&connection, "thread.created", thread_id, thread(thread_id));
        let owned = provider_thread("provider-thread:control", thread_id);
        apply(&connection, "provider-thread.updated", thread_id, owned);
        let turn = provider_turn("provider-turn:control", "provider-thread:control", 1);
        apply(&connection, "provider-turn.updated", thread_id, turn);
        let target = ProjectionProviderControlTarget {
            provider_thread_id: "provider-thread:control".to_owned(),
            provider_turn_id: "provider-turn:control".to_owned(),
            ..Default::default()
        };
        let context = get_provider_control_context(&connection, thread_id, &target).unwrap();
        assert_eq!(
            ids(context.provider_thread.as_slice()),
            ["provider-thread:control"]
        );
        assert_eq!(
            ids(context.provider_turn.as_slice()),
            ["provider-turn:control"]
        );
        assert_eq!(
            (context.attempt, context.message, context.run),
            (None, None, None)
        );

        let other = "thread:other";
        apply(&connection, "thread.created", other, thread(other));
        let context = get_provider_control_context(&connection, other, &target).unwrap();
        assert_eq!(context, ProjectionProviderControlContext::default());
        let missing = get_provider_control_context(&connection, "gone", &target);
        assert!(matches!(missing, Err(ControlReadError::ThreadNotFound(_))));
    }
}
