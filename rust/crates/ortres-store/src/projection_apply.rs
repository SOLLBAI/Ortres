#![allow(dead_code)]

//! `ProjectionStoreV2.apply` (`apps/server/src/orchestration-v2/ProjectionStore.ts`): the rows
//! every `orchestration_v2_projection_*` table gets from one stored event.
//!
//! Nothing in ortresd calls this yet. The orchestration tables change owner together
//! (SOLLBAI/Ortres#1021), so until then only tests may write them from Rust.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use ortres_shared::js_json::{self, Hidden};
use rusqlite::types::Value as Column;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Value, json};

use crate::domain_event::THREAD_PAYLOAD_EVENT_TYPES;
use crate::message_search_index::readable_search_text;
use crate::projection_provider_payloads::{provider_thread, provider_turn};
use crate::projection_run_payloads::subagent;
use crate::thread_payload::app_thread;
use crate::thread_projection_window::is_inline_work_output;
use crate::thread_pull_requests::{ChangeRequestHosts, updated_thread_pull_requests};
use crate::turn_item_payload::{D, turn_item};

pub const ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION: i64 = 2;

/// The part of `ProviderBatchProjection` that decides what is written. `nodeReads` only saves
/// reads, so it has no counterpart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderBatchProjection {
    /// Thread `updated_at` bumps, written once by [`write_thread_touches`] before the batch
    /// commits.
    pub thread_touches: BTreeMap<String, String>,
}

#[derive(Debug)]
pub enum ApplyCause {
    Sql(rusqlite::Error),
    Json(serde_json::Error),
    /// `ProjectionStoreThreadNotFoundError`.
    ThreadNotFound(String),
    /// A stored payload its schema refuses, by the row's id.
    StoredPayload(String),
}

impl From<rusqlite::Error> for ApplyCause {
    fn from(cause: rusqlite::Error) -> Self {
        Self::Sql(cause)
    }
}

impl From<serde_json::Error> for ApplyCause {
    fn from(cause: serde_json::Error) -> Self {
        Self::Json(cause)
    }
}

impl fmt::Display for ApplyCause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sql(cause) => cause.fmt(formatter),
            Self::Json(cause) => cause.fmt(formatter),
            Self::ThreadNotFound(id) => write!(
                formatter,
                "No orchestration projection exists for thread {id}."
            ),
            Self::StoredPayload(id) => write!(formatter, "The stored payload of {id} is invalid."),
        }
    }
}

/// `ProjectionStoreApplyEventError`.
#[derive(Debug)]
pub struct ProjectionStoreApplyEventError {
    pub event_type: String,
    pub cause: ApplyCause,
}

impl fmt::Display for ProjectionStoreApplyEventError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Failed to apply orchestration projection event {}.",
            self.event_type
        )
    }
}

impl std::error::Error for ProjectionStoreApplyEventError {}

fn encode_payload(payload: &Value, codec: fn(&Value) -> D) -> Option<String> {
    js_json::stringify(&codec(payload).ok()?).ok()
}

/// `encodeProviderThreadPayload`. `None` for a payload its schema refuses.
pub fn encode_provider_thread_payload(payload: &Value) -> Option<String> {
    encode_payload(payload, provider_thread)
}

/// `encodeTurnItemPayload`.
pub fn encode_turn_item_payload(payload: &Value) -> Option<String> {
    encode_payload(payload, turn_item)
}

/// `encodeSubagentPayload`.
pub fn encode_subagent_payload(payload: &Value) -> Option<String> {
    encode_payload(payload, subagent)
}

/// `recordProjectedSequence` (`EventSink.ts`).
pub fn record_projected_sequence(
    connection: &Connection,
    sequence: i64,
    now: &str,
) -> rusqlite::Result<()> {
    connection
        .prepare_cached(
            "INSERT INTO orchestration_v2_projection_metadata (
               projection_name,
               schema_version,
               last_sequence,
               updated_at
             )
             VALUES ('thread-projections', ?1, ?2, ?3)
             ON CONFLICT(projection_name)
             DO UPDATE SET
               schema_version = excluded.schema_version,
               last_sequence = excluded.last_sequence,
               updated_at = excluded.updated_at",
        )?
        .execute(params![
            ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION,
            sequence,
            now
        ])?;
    Ok(())
}

type Applied<T = ()> = Result<T, ApplyCause>;

/// Writes the deferred `updated_at` bumps.
pub fn write_thread_touches(
    connection: &Connection,
    touches: &BTreeMap<String, String>,
) -> rusqlite::Result<()> {
    for (thread_id, updated_at) in touches {
        touch_thread(connection, thread_id, updated_at)?;
    }
    Ok(())
}

fn touch_thread(
    connection: &Connection,
    thread_id: &str,
    updated_at: &str,
) -> rusqlite::Result<()> {
    connection
        .prepare_cached(
            "UPDATE orchestration_v2_projection_threads
             SET
               updated_at = ?1,
               payload_json = json_set(payload_json, '$.updatedAt', ?1)
             WHERE thread_id = ?2",
        )?
        .execute(params![updated_at, thread_id])?;
    Ok(())
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The payload's field as the column holds it; an absent field is NULL.
fn column(payload: &Value, key: &str) -> Column {
    match payload.get(key) {
        Some(Value::String(text)) => Column::Text(text.clone()),
        Some(Value::Bool(flag)) => Column::Integer(i64::from(*flag)),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(integer) => Column::Integer(integer),
            None => number.as_f64().map_or(Column::Null, Column::Real),
        },
        _ => Column::Null,
    }
}

/// Columns filled from the payload fields named beside them.
fn from_payload(payload: &Value, columns: &[(&'static str, &str)]) -> Vec<(&'static str, Column)> {
    columns
        .iter()
        .map(|(name, key)| (*name, column(payload, key)))
        .collect()
}

/// Inserts a row or replaces every column but its key, the first column. `replacing` gives the
/// columns whose new value also depends on the stored row.
fn upsert(
    connection: &Connection,
    table: &str,
    row: Vec<(&'static str, Column)>,
    replacing: &[(&str, &str)],
) -> rusqlite::Result<()> {
    let names: Vec<&str> = row.iter().map(|(name, _)| *name).collect();
    let marks = vec!["?"; names.len()].join(", ");
    let updates: Vec<String> = names
        .iter()
        .skip(1)
        .map(|name| {
            let value = replacing.iter().find(|(column, _)| column == name);
            match value {
                Some((_, value)) => format!("{name} = {value}"),
                None => format!("{name} = excluded.{name}"),
            }
        })
        .collect();
    let key = names.first().copied().unwrap_or_default();
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({marks}) ON CONFLICT({key}) DO UPDATE SET {}",
        names.join(", "),
        updates.join(", ")
    );
    connection
        .prepare_cached(&sql)?
        .execute(params_from_iter(row.into_iter().map(|(_, value)| value)))?;
    Ok(())
}

/// The row of most tables: the payload's fields, then the payload itself.
fn upsert_payload(
    connection: &Connection,
    table: &str,
    payload: &Value,
    columns: &[(&'static str, &str)],
    more: Vec<(&'static str, Column)>,
) -> Applied {
    let mut row = from_payload(payload, columns);
    row.extend(more);
    row.push(("payload_json", Column::Text(js_json::stringify(payload)?)));
    upsert(connection, table, row, &[])?;
    Ok(())
}

fn stored_payload(
    connection: &Connection,
    sql: &str,
    id: &str,
) -> rusqlite::Result<Option<String>> {
    connection
        .prepare_cached(sql)?
        .query_row([id], |row| row.get(0))
        .optional()
}

/// A thread read from its row, whose text can hold half an emoji.
struct StoredThread<'a> {
    hidden: Hidden<'a, 2>,
    thread: Value,
}

/// Reads a stored thread to combine with `incoming`.
fn read_thread<'a>(
    thread_id: &str,
    stored: &'a str,
    incoming: &'a str,
) -> Applied<StoredThread<'a>> {
    let invalid = || ApplyCause::StoredPayload(thread_id.to_owned());
    let hidden = js_json::hide([stored, incoming]).ok_or_else(invalid)?;
    let parsed = serde_json::from_str(&hidden.texts[0])?;
    let thread = app_thread(&parsed).ok_or_else(invalid)?;
    Ok(StoredThread { hidden, thread })
}

impl StoredThread<'_> {
    /// Sets thread fields and puts every key back in schema order.
    fn set(&mut self, fields: Value) -> Applied {
        let id = text(&self.thread, "id").to_owned();
        if let (Some(thread), Value::Object(fields)) = (self.thread.as_object_mut(), fields) {
            thread.extend(fields);
        }
        self.thread = app_thread(&self.thread).ok_or(ApplyCause::StoredPayload(id))?;
        Ok(())
    }

    fn payload_json(&self) -> Applied<String> {
        Ok(self.hidden.show(js_json::stringify(&self.thread)?))
    }
}

const THREAD_COLUMNS: &[(&str, &str)] = &[
    ("thread_id", "id"),
    ("project_id", "projectId"),
    ("title", "title"),
    ("default_provider", "providerInstanceId"),
    ("provider_instance_id", "providerInstanceId"),
    ("runtime_mode", "runtimeMode"),
    ("interaction_mode", "interactionMode"),
    ("active_provider_thread_id", "activeProviderThreadId"),
    ("created_at", "createdAt"),
    ("updated_at", "updatedAt"),
    ("archived_at", "archivedAt"),
    ("deleted_at", "deletedAt"),
];

fn upsert_stored_thread(connection: &Connection, stored: &StoredThread<'_>) -> Applied {
    let mut row = from_payload(&stored.thread, THREAD_COLUMNS);
    if stored.hidden.marked {
        for (_, value) in &mut row {
            if let Column::Text(text) = value
                && let Some(readable) = js_json::replace_marks(text)
            {
                *text = readable;
            }
        }
    }
    row.push(("payload_json", Column::Text(stored.payload_json()?)));
    upsert(connection, "orchestration_v2_projection_threads", row, &[])?;
    Ok(())
}

/// `isQueuedProviderThreadPlaceholder`.
pub fn is_queued_provider_thread_placeholder(provider_thread: &Value) -> bool {
    text(provider_thread, "status") == "not_loaded"
        && ["firstRunOrdinal", "nativeThreadRef", "providerSessionId"]
            .iter()
            .all(|key| provider_thread.get(*key).is_some_and(Value::is_null))
}

fn background_tasks(provider_thread: &Value) -> &[Value] {
    provider_thread
        .get("pendingBackgroundTasks")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// `attributePendingBackgroundTasks`: adapters resend whole rosters without runs, so a task
/// keeps the run it first appeared under.
pub fn attribute_pending_background_tasks(
    mut next: Value,
    previous: Option<&Value>,
    run_id: Option<&Value>,
) -> Value {
    let known: HashMap<&str, Option<&Value>> = previous
        .map_or(&[] as &[Value], background_tasks)
        .iter()
        .map(|task| (text(task, "taskId"), task.get("runId")))
        .collect();
    let tasks = next
        .get_mut("pendingBackgroundTasks")
        .and_then(Value::as_array_mut);
    for task in tasks.into_iter().flatten() {
        if task.get("runId").is_some() {
            continue;
        }
        let owner = match known.get(text(task, "taskId")) {
            Some(owner) => *owner,
            None => run_id,
        };
        if let (Some(owner), Some(task)) = (owner, task.as_object_mut()) {
            task.insert("runId".to_owned(), owner.clone());
        }
    }
    next
}

/// Applies events on one connection, inside the caller's transaction.
pub struct ProjectionWriter<'a> {
    pub connection: &'a Connection,
    pub hosts: &'a dyn ChangeRequestHosts,
}

impl ProjectionWriter<'_> {
    /// `apply`. `event` is a stored event, so
    /// [`normalize_domain_event`](crate::domain_event::normalize_domain_event) has shaped it.
    pub fn apply(
        &self,
        event: &Value,
        batch: Option<&mut ProviderBatchProjection>,
    ) -> Result<(), ProjectionStoreApplyEventError> {
        self.apply_event(event, batch)
            .map_err(|cause| ProjectionStoreApplyEventError {
                event_type: text(event, "type").to_owned(),
                cause,
            })
    }

    fn apply_event(
        &self,
        event: &Value,
        mut batch: Option<&mut ProviderBatchProjection>,
    ) -> Applied {
        let event_type = text(event, "type");
        let thread_id = text(event, "threadId");
        let payload = &event["payload"];
        let is_thread_event = event_type.starts_with("thread.");
        // These rewrite the thread row from what they read, so a deferred bump must land first.
        let rewritten_thread_id = match event_type {
            "provider-thread.updated" => payload.get("appThreadId").and_then(Value::as_str),
            _ => is_thread_event.then_some(thread_id),
        };
        if let Some(batch) = batch.as_deref_mut()
            && let Some(rewritten) = rewritten_thread_id
            && let Some(updated_at) = batch.thread_touches.remove(rewritten)
        {
            touch_thread(self.connection, rewritten, &updated_at)?;
        }
        self.apply_payload(event, event_type, thread_id, payload)?;
        if !is_thread_event {
            let updated_at = text(event, "occurredAt");
            match batch {
                Some(batch) => {
                    batch
                        .thread_touches
                        .insert(thread_id.to_owned(), updated_at.to_owned());
                }
                None => touch_thread(self.connection, thread_id, updated_at)?,
            }
        }
        Ok(())
    }

    fn apply_payload(
        &self,
        event: &Value,
        event_type: &str,
        thread_id: &str,
        payload: &Value,
    ) -> Applied {
        let connection = self.connection;
        let of_thread = || ("thread_id", Column::Text(thread_id.to_owned()));
        match event_type {
            "thread.pull-request-link-updated" => self.rewrite_thread(thread_id, payload, |thread| {
                json!({ "pullRequests": updated_thread_pull_requests(self.hosts, thread, payload) })
            }),
            "thread.visit-recorded" => {
                self.rewrite_thread(thread_id, payload, |_| payload.clone())
            }
            _ if THREAD_PAYLOAD_EVENT_TYPES.contains(&event_type) => upsert_payload(
                connection,
                "orchestration_v2_projection_threads",
                payload,
                THREAD_COLUMNS,
                Vec::new(),
            ),
            "run.created" | "run.updated" => upsert_run(connection, payload),
            "run.background-work-cancelled" => set_run_field(
                connection,
                thread_id,
                payload,
                "restartCancelledBackgroundWork",
            ),
            "run.output-submitted" => set_run_field(connection, thread_id, payload, "output"),
            "run-attempt.created" | "run-attempt.updated" => upsert_payload(
                connection,
                "orchestration_v2_projection_run_attempts",
                payload,
                &[
                    ("attempt_id", "id"),
                    ("run_id", "runId"),
                    ("attempt_ordinal", "attemptOrdinal"),
                    ("root_node_id", "rootNodeId"),
                    ("provider", "providerInstanceId"),
                    ("provider_instance_id", "providerInstanceId"),
                    ("provider_thread_id", "providerThreadId"),
                    ("provider_turn_id", "providerTurnId"),
                    ("status", "status"),
                ],
                vec![of_thread()],
            ),
            "node.updated" => upsert_payload(
                connection,
                "orchestration_v2_projection_nodes",
                payload,
                &[
                    ("node_id", "id"),
                    ("thread_id", "threadId"),
                    ("run_id", "runId"),
                    ("parent_node_id", "parentNodeId"),
                    ("root_node_id", "rootNodeId"),
                    ("kind", "kind"),
                    ("status", "status"),
                    ("provider_thread_id", "providerThreadId"),
                    ("provider_turn_id", "providerTurnId"),
                    ("started_at", "startedAt"),
                    ("completed_at", "completedAt"),
                ],
                Vec::new(),
            ),
            "subagent.updated" => upsert_subagent(connection, payload),
            "provider-session.attached" | "provider-session.updated" => {
                upsert_payload(
                    connection,
                    "orchestration_v2_projection_provider_sessions",
                    payload,
                    &[
                        ("provider_session_id", "id"),
                        ("provider", "providerInstanceId"),
                        ("driver", "driver"),
                        ("provider_instance_id", "providerInstanceId"),
                        ("status", "status"),
                        ("updated_at", "updatedAt"),
                    ],
                    vec![of_thread()],
                )?;
                if event_type == "provider-session.attached" {
                    connection
                        .prepare_cached(
                            "INSERT OR IGNORE INTO
                               orchestration_v2_projection_provider_session_bindings (
                                 provider_session_id,
                                 thread_id
                               )
                             VALUES (?1, ?2)",
                        )?
                        .execute([text(payload, "id"), thread_id])?;
                }
                Ok(())
            }
            "provider-session.detached" => {
                connection
                    .prepare_cached(
                        "DELETE FROM orchestration_v2_projection_provider_session_bindings
                         WHERE provider_session_id = ?1 AND thread_id = ?2",
                    )?
                    .execute([text(payload, "providerSessionId"), thread_id])?;
                Ok(())
            }
            "provider-thread.updated" => {
                upsert_provider_thread(connection, payload, event.get("runId"))
            }
            "provider-turn.updated" => upsert_provider_turn(connection, thread_id, payload),
            "runtime-request.updated" => upsert_payload(
                connection,
                "orchestration_v2_projection_runtime_requests",
                payload,
                &[
                    ("runtime_request_id", "id"),
                    ("node_id", "nodeId"),
                    ("provider_turn_id", "providerTurnId"),
                    ("kind", "kind"),
                    ("status", "status"),
                    ("created_at", "createdAt"),
                    ("resolved_at", "resolvedAt"),
                ],
                vec![of_thread()],
            ),
            "message.updated" => upsert_payload(
                connection,
                "orchestration_v2_projection_messages",
                payload,
                &[
                    ("message_id", "id"),
                    ("thread_id", "threadId"),
                    ("run_id", "runId"),
                    ("node_id", "nodeId"),
                    ("role", "role"),
                    ("streaming", "streaming"),
                    ("created_at", "createdAt"),
                    ("updated_at", "updatedAt"),
                ],
                vec![(
                    "search_text",
                    readable_search_text(text(payload, "text")).map_or(Column::Null, Column::Text),
                )],
            ),
            "plan.updated" => upsert_payload(
                connection,
                "orchestration_v2_projection_plans",
                payload,
                &[
                    ("plan_id", "id"),
                    ("thread_id", "threadId"),
                    ("run_id", "runId"),
                    ("node_id", "nodeId"),
                    ("kind", "kind"),
                    ("status", "status"),
                ],
                Vec::new(),
            ),
            "turn-item.updated" => {
                let inline = text(payload, "type") == "dynamic_tool"
                    && is_inline_work_output(&js_json::stringify(payload)?);
                upsert_payload(
                    connection,
                    "orchestration_v2_projection_turn_items",
                    payload,
                    &[
                        ("turn_item_id", "id"),
                        ("thread_id", "threadId"),
                        ("run_id", "runId"),
                        ("node_id", "nodeId"),
                        ("provider_thread_id", "providerThreadId"),
                        ("provider_turn_id", "providerTurnId"),
                        ("parent_item_id", "parentItemId"),
                        ("ordinal", "ordinal"),
                        ("type", "type"),
                        ("status", "status"),
                        ("updated_at", "updatedAt"),
                    ],
                    vec![("inline_work_output", Column::Integer(i64::from(inline)))],
                )
            }
            "checkpoint-scope.created" => upsert_payload(
                connection,
                "orchestration_v2_projection_checkpoint_scopes",
                payload,
                &[
                    ("scope_id", "id"),
                    ("thread_id", "threadId"),
                    ("run_id", "runId"),
                    ("node_id", "nodeId"),
                    ("provider_thread_id", "providerThreadId"),
                    ("kind", "kind"),
                    ("ordinal_within_parent", "ordinalWithinParent"),
                    ("advances_app_run_count", "advancesAppRunCount"),
                    ("created_at", "createdAt"),
                ],
                Vec::new(),
            ),
            "checkpoint.captured" => upsert_payload(
                connection,
                "orchestration_v2_projection_checkpoints",
                payload,
                &[
                    ("checkpoint_id", "id"),
                    ("thread_id", "threadId"),
                    ("scope_id", "scopeId"),
                    ("run_id", "runId"),
                    ("node_id", "nodeId"),
                    ("ordinal_within_scope", "ordinalWithinScope"),
                    ("app_run_ordinal", "appRunOrdinal"),
                    ("status", "status"),
                    ("captured_at", "capturedAt"),
                ],
                Vec::new(),
            ),
            "context-handoff.updated" => upsert_payload(
                connection,
                "orchestration_v2_projection_context_handoffs",
                payload,
                &[
                    ("context_handoff_id", "id"),
                    ("thread_id", "threadId"),
                    ("target_run_id", "targetRunId"),
                    ("to_provider_thread_id", "toProviderThreadId"),
                    ("strategy", "strategy"),
                    ("status", "status"),
                    ("updated_at", "updatedAt"),
                ],
                Vec::new(),
            ),
            "context-transfer.created" | "context-transfer.updated" => upsert_payload(
                connection,
                "orchestration_v2_projection_context_transfers",
                payload,
                &[
                    ("context_transfer_id", "id"),
                    ("source_thread_id", "sourceThreadId"),
                    ("target_thread_id", "targetThreadId"),
                    ("target_run_id", "targetRunId"),
                    ("type", "type"),
                    ("status", "status"),
                    ("updated_at", "updatedAt"),
                ],
                Vec::new(),
            ),
            // `checkpoint.rollback-requested` changes no row of its own.
            _ => Ok(()),
        }
    }

    /// Rewrites the stored thread with the fields `change` derives from it.
    fn rewrite_thread(
        &self,
        thread_id: &str,
        payload: &Value,
        change: impl FnOnce(&Value) -> Value,
    ) -> Applied {
        let stored = stored_payload(self.connection, STORED_THREAD, thread_id)?
            .ok_or_else(|| ApplyCause::ThreadNotFound(thread_id.to_owned()))?;
        let incoming = js_json::stringify(payload)?;
        let mut stored = read_thread(thread_id, &stored, &incoming)?;
        let fields = change(&stored.thread);
        stored.set(fields)?;
        upsert_stored_thread(self.connection, &stored)
    }
}

const STORED_THREAD: &str = "SELECT payload_json
     FROM orchestration_v2_projection_threads
     WHERE thread_id = ?1
     LIMIT 1";

/// `keepRecordedRunField`: `payload` with the stored value of a field the new payload leaves out.
fn keep_recorded_run_field(payload: &str, path: &str) -> String {
    format!(
        "CASE
           WHEN json_type(excluded.payload_json, '{path}') IS NULL
             AND json_type(orchestration_v2_projection_runs.payload_json, '{path}') IS NOT NULL
           THEN json_set(
             {payload},
             '{path}',
             json_extract(orchestration_v2_projection_runs.payload_json, '{path}')
           )
           ELSE {payload}
         END"
    )
}

/// `keepRecordedRunOutput`: only a submission sets the output; a lifecycle write carries it as
/// it was when read.
fn keep_recorded_run_output(payload: &str) -> String {
    format!(
        "CASE
           WHEN json_type(orchestration_v2_projection_runs.payload_json, '$.output') IS NOT NULL
           THEN json_set(
             {payload},
             '$.output',
             json_extract(orchestration_v2_projection_runs.payload_json, '$.output')
           )
           ELSE {payload}
         END"
    )
}

fn upsert_run(connection: &Connection, payload: &Value) -> Applied {
    let mut row = from_payload(
        payload,
        &[
            ("run_id", "id"),
            ("thread_id", "threadId"),
            ("ordinal", "ordinal"),
            ("provider", "providerInstanceId"),
            ("provider_instance_id", "providerInstanceId"),
            ("provider_thread_id", "providerThreadId"),
            ("status", "status"),
            ("requested_at", "requestedAt"),
            ("completed_at", "completedAt"),
        ],
    );
    row.push(("payload_json", Column::Text(js_json::stringify(payload)?)));
    let kept = keep_recorded_run_field("excluded.payload_json", "$.delegatedCompletion");
    let kept = keep_recorded_run_field(&kept, "$.restartCancelledBackgroundWork");
    let kept = keep_recorded_run_output(&kept);
    upsert(
        connection,
        "orchestration_v2_projection_runs",
        row,
        &[("payload_json", &kept)],
    )?;
    Ok(())
}

/// Only this field changes, so a concurrent lifecycle write is never regressed.
fn set_run_field(
    connection: &Connection,
    thread_id: &str,
    payload: &Value,
    field: &str,
) -> Applied {
    let value = js_json::stringify(&payload[field])?;
    connection
        .prepare_cached(&format!(
            "UPDATE orchestration_v2_projection_runs
             SET payload_json = json_set(payload_json, '$.{field}', json(?1))
             WHERE run_id = ?2 AND thread_id = ?3"
        ))?
        .execute(params![value, text(payload, "runId"), thread_id])?;
    Ok(())
}

fn upsert_subagent(connection: &Connection, payload: &Value) -> Applied {
    let mut row = from_payload(
        payload,
        &[
            ("subagent_id", "id"),
            ("thread_id", "threadId"),
            ("run_id", "runId"),
            ("parent_node_id", "parentNodeId"),
            ("provider", "providerInstanceId"),
            ("driver", "driver"),
            ("provider_instance_id", "providerInstanceId"),
            ("provider_thread_id", "providerThreadId"),
            ("child_thread_id", "childThreadId"),
            ("origin", "origin"),
            ("status", "status"),
            ("started_at", "startedAt"),
            ("completed_at", "completedAt"),
            ("updated_at", "updatedAt"),
        ],
    );
    row.push((
        "completion_delivery_state",
        payload
            .get("completionDelivery")
            .map_or(Column::Null, |delivery| column(delivery, "state")),
    ));
    row.push(("payload_json", Column::Text(js_json::stringify(payload)?)));
    upsert(
        connection,
        "orchestration_v2_projection_subagents",
        row,
        &[
            (
                "completion_delivery_state",
                "COALESCE(
                   excluded.completion_delivery_state,
                   orchestration_v2_projection_subagents.completion_delivery_state
                 )",
            ),
            (
                "payload_json",
                "CASE
                   WHEN json_type(excluded.payload_json, '$.completionDelivery') IS NULL
                     AND json_type(
                       orchestration_v2_projection_subagents.payload_json,
                       '$.completionDelivery'
                     ) IS NOT NULL
                   THEN json_set(
                     excluded.payload_json,
                     '$.completionDelivery',
                     json_extract(
                       orchestration_v2_projection_subagents.payload_json,
                       '$.completionDelivery'
                     )
                   )
                   ELSE excluded.payload_json
                 END",
            ),
        ],
    )?;
    Ok(())
}

/// Reads and shapes the row `next` replaces.
fn existing_payload(
    connection: &Connection,
    sql: &str,
    next: &Value,
    codec: fn(&Value) -> D,
) -> Applied<Option<Value>> {
    let id = text(next, "id");
    let Some(stored) = stored_payload(connection, sql, id)? else {
        return Ok(None);
    };
    let invalid = || ApplyCause::StoredPayload(id.to_owned());
    let parsed = js_json::parse(&stored).ok_or_else(invalid)?;
    codec(&parsed).map(Some).map_err(|_| invalid())
}

fn upsert_provider_thread(
    connection: &Connection,
    payload: &Value,
    run_id: Option<&Value>,
) -> Applied {
    let id = text(payload, "id");
    let unattributed = background_tasks(payload)
        .iter()
        .any(|task| task.get("runId").is_none());
    let stored = if unattributed {
        let existing = existing_payload(
            connection,
            "SELECT payload_json
             FROM orchestration_v2_projection_provider_threads
             WHERE provider_thread_id = ?1
             LIMIT 1",
            payload,
            provider_thread,
        )?;
        let next = attribute_pending_background_tasks(payload.clone(), existing.as_ref(), run_id);
        provider_thread(&next).map_err(|_| ApplyCause::StoredPayload(id.to_owned()))?
    } else {
        payload.clone()
    };
    upsert_payload(
        connection,
        "orchestration_v2_projection_provider_threads",
        &stored,
        &[
            ("provider_thread_id", "id"),
            ("thread_id", "appThreadId"),
            ("owner_node_id", "ownerNodeId"),
            ("provider", "providerInstanceId"),
            ("driver", "driver"),
            ("provider_instance_id", "providerInstanceId"),
            ("provider_session_id", "providerSessionId"),
            ("status", "status"),
            ("first_run_ordinal", "firstRunOrdinal"),
            ("last_run_ordinal", "lastRunOrdinal"),
            ("updated_at", "updatedAt"),
        ],
        Vec::new(),
    )?;
    let Some(app_thread_id) = payload.get("appThreadId").and_then(Value::as_str) else {
        return Ok(());
    };
    if is_queued_provider_thread_placeholder(payload) {
        return Ok(());
    }
    let Some(thread_json) = stored_payload(connection, STORED_THREAD, app_thread_id)? else {
        return Ok(());
    };
    let mut thread = read_thread(app_thread_id, &thread_json, id)?;
    thread.set(json!({
        "activeProviderThreadId": id,
        "updatedAt": payload["updatedAt"],
    }))?;
    connection
        .prepare_cached(
            "UPDATE orchestration_v2_projection_threads
             SET
               active_provider_thread_id = ?1,
               updated_at = ?2,
               payload_json = ?3
             WHERE thread_id = ?4",
        )?
        .execute(params![
            id,
            text(payload, "updatedAt"),
            thread.payload_json()?,
            app_thread_id
        ])?;
    Ok(())
}

/// `upsertProviderTurn`: a turn keeps the token usage recorded for it.
fn upsert_provider_turn(connection: &Connection, thread_id: &str, payload: &Value) -> Applied {
    let mut turn = payload.clone();
    if payload.get("tokenUsage").is_none()
        && let Some(existing) = existing_payload(
            connection,
            "SELECT payload_json
             FROM orchestration_v2_projection_provider_turns
             WHERE provider_turn_id = ?1
             LIMIT 1",
            payload,
            provider_turn,
        )?
        && let Some(token_usage) = existing.get("tokenUsage")
    {
        turn["tokenUsage"] = token_usage.clone();
        turn = provider_turn(&turn)
            .map_err(|_| ApplyCause::StoredPayload(text(payload, "id").to_owned()))?;
    }
    upsert_payload(
        connection,
        "orchestration_v2_projection_provider_turns",
        &turn,
        &[
            ("provider_turn_id", "id"),
            ("provider_thread_id", "providerThreadId"),
            ("node_id", "nodeId"),
            ("run_attempt_id", "runAttemptId"),
            ("ordinal", "ordinal"),
            ("status", "status"),
            ("started_at", "startedAt"),
            ("completed_at", "completedAt"),
        ],
        vec![("thread_id", Column::Text(thread_id.to_owned()))],
    )
}
