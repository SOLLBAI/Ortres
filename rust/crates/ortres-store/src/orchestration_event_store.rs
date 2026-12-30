#![allow(dead_code)]

//! The SQL of `apps/server/src/persistence/OrchestrationEventStore.ts`: appending to
//! `orchestration_events` and reading it back.
//!
//! Nothing in ortresd appends through this yet; see [`projection_apply`](crate::projection_apply).

use std::collections::{HashMap, VecDeque};
use std::fmt;

use ortres_shared::js_json;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde_json::{Map, Value, json};

use crate::domain_event::{is_known_event_type, normalize_domain_event};
use crate::errors::{PersistenceDecodeError, PersistenceSqlError, sqlite_error_cause};
use crate::errors::{to_persistence_decode_error, to_persistence_sql_error};
use crate::payload_scalars::js_trim;
use crate::project_event::{
    application_event_metadata, application_project_event, stored_project_icon,
};
use crate::turn_item_payload::{trimmed, utf16_len};

/// `EVENT_LOG_PRUNED_THROUGH`: events at or below this metadata row's sequence may be gone.
pub const EVENT_LOG_PRUNED_THROUGH: &str = "event-log-pruned-through";

const READ_PAGE_SIZE: i64 = 500;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const MAX_PROMPT_HINTS: usize = 4096;
const PROJECT_EVENT_TYPES: [&str; 3] =
    ["project.created", "project.meta-updated", "project.deleted"];

/// A subagent event saved with a `promptSequence` gets the prompt of the event it points at.
const RESTORED_PAYLOAD_JSON: &str = "CASE
    WHEN orchestration_events.event_type IN ('subagent.updated', 'turn-item.updated')
      AND json_type(orchestration_events.payload_json, '$.promptSequence') = 'integer'
    THEN json_set(
      json_remove(orchestration_events.payload_json, '$.promptSequence'),
      '$.prompt',
      (SELECT json_extract(anchor.payload_json, '$.prompt')
       FROM orchestration_events AS anchor
       WHERE anchor.sequence = json_extract(orchestration_events.payload_json, '$.promptSequence'))
    )
    ELSE orchestration_events.payload_json
  END";

#[derive(Debug, Clone, PartialEq)]
pub enum OrchestrationEventStoreError {
    Sql(Box<PersistenceSqlError>),
    Decode(Box<PersistenceDecodeError>),
}

impl OrchestrationEventStoreError {
    /// The error as its schema encodes it.
    pub fn to_value(&self) -> Value {
        let (tag, operation, key, text, cause) = match self {
            Self::Sql(error) => (
                "PersistenceSqlError",
                &error.operation,
                "detail",
                error.detail.as_ref(),
                &error.cause,
            ),
            Self::Decode(error) => (
                "PersistenceDecodeError",
                &error.operation,
                "issue",
                Some(&error.issue),
                &error.cause,
            ),
        };
        let mut encoded = Map::new();
        encoded.insert("_tag".to_owned(), json!(tag));
        encoded.insert("operation".to_owned(), json!(operation));
        if let Some(text) = text {
            encoded.insert(key.to_owned(), json!(text));
        }
        if let Some(cause) = cause {
            encoded.insert("cause".to_owned(), cause.clone());
        }
        Value::Object(encoded)
    }
}

impl fmt::Display for OrchestrationEventStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sql(error) => error.fmt(formatter),
            Self::Decode(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for OrchestrationEventStoreError {}

type Stored<T> = Result<T, OrchestrationEventStoreError>;

fn sql_error(operation: &str) -> impl Fn(rusqlite::Error) -> OrchestrationEventStoreError {
    let wrap = to_persistence_sql_error(operation);
    move |error| OrchestrationEventStoreError::Sql(Box::new(wrap(sqlite_error_cause(&error))))
}

/// Rust's codecs only say that a value was refused, so the issue names no schema part.
fn decode_error(operation: &str, message: impl fmt::Display) -> OrchestrationEventStoreError {
    OrchestrationEventStoreError::Decode(Box::new(to_persistence_decode_error(operation)(
        json!({ "_tag": "SchemaError", "message": message.to_string() }),
    )))
}

/// Why `event` does not decode. A blank title is told as Node tells it, as a folder without a name
/// gives one; the rest names no schema part.
fn refused_project_event(operation: &str, event: &Value) -> OrchestrationEventStoreError {
    let title = event["payload"]["title"].as_str();
    if !title.is_some_and(|title| js_trim(title).is_empty()) {
        return decode_error(operation, "Invalid project event.");
    }
    let filter = "Composite(Filter(InvalidValue))";
    // The title of a change is optional, which is one more layer.
    let title = match event["type"].as_str() {
        Some("project.meta-updated") => format!("AnyOf({filter})"),
        _ => filter.to_owned(),
    };
    OrchestrationEventStoreError::Decode(Box::new(PersistenceDecodeError {
        operation: operation.to_owned(),
        issue: format!("AnyOf(Composite(Pointer(Composite(Pointer({title})))))"),
        correlation: None,
        cause: Some(json!({
            "_tag": "SchemaError",
            "message": "Expected a non-blank string\n  at [\"payload\"][\"title\"]",
        })),
    }))
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `metadataForV2Event`.
fn metadata_for_v2_event(event: &Value) -> Value {
    [
        "runId",
        "nodeId",
        "driver",
        "providerInstanceId",
        "rawEventId",
    ]
    .into_iter()
    .filter_map(|key| Some((key.to_owned(), event.get(key)?.clone())))
    .collect::<Map<_, _>>()
    .into()
}

/// The subagent whose prompt an event repeats on every progress write.
fn subagent_of(event: &Value) -> Option<&Value> {
    let payload = event.get("payload")?;
    match text(event, "type")? {
        "subagent.updated" => Some(payload),
        "turn-item.updated" if text(payload, "type") == Some("subagent") => Some(payload),
        _ => None,
    }
}

/// `promptHints`: which event last stored a subagent's whole prompt, oldest use first out.
#[derive(Debug, Default)]
struct PromptHints {
    sequences: HashMap<String, i64>,
    order: VecDeque<String>,
}

impl PromptHints {
    fn get(&self, key: &str) -> Option<i64> {
        self.sequences.get(key).copied()
    }

    fn set(&mut self, key: String, sequence: i64) {
        if self.sequences.insert(key.clone(), sequence).is_some() {
            self.order.retain(|known| *known != key);
        }
        self.order.push_back(key);
        if self.order.len() > MAX_PROMPT_HINTS
            && let Some(oldest) = self.order.pop_front()
        {
            self.sequences.remove(&oldest);
        }
    }
}

/// Which events [`read_agent_events_page`] returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentEventFilter {
    pub through_sequence: Option<i64>,
    pub thread_id: Option<String>,
    pub command_id: Option<String>,
    pub event_type: Option<String>,
}

/// One page of events, and where the next page starts.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentEventPage {
    pub events: Vec<Value>,
    pub next: Option<i64>,
}

/// A row left out of a replay because this version does not know its event type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedEvent {
    pub aggregate_kind: String,
    pub sequence: i64,
    /// UTF-16 units of the type, which may be too long or private to log.
    pub event_type_length: usize,
}

/// One page of a client replay. `next` and `skipped` come from the stored rows, so a page
/// without events can still have a next page.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayPage {
    pub events: Vec<Value>,
    pub skipped: Vec<SkippedEvent>,
    pub next: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentReplayStats {
    pub event_count: i64,
    pub raw_payload_bytes: i64,
    pub has_create_event: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayStats {
    pub event_count: i64,
    pub raw_payload_bytes: i64,
}

/// The appends of `OrchestrationEventStore`. One instance serves the whole database, since the
/// hints only name rows this store wrote.
#[derive(Debug, Default)]
pub struct OrchestrationEventLog {
    prompt_hints: PromptHints,
}

impl OrchestrationEventLog {
    /// `appendAgentEvents`: appends in order and returns `{ sequence, commandId, event }` for
    /// each. Call it inside the commit transaction.
    pub fn append_agent_events(
        &mut self,
        connection: &Connection,
        command_id: Option<&str>,
        events: &[Value],
    ) -> Stored<Vec<Value>> {
        const DECODE: &str = "OrchestrationEventStore.appendAgentEvents:decode";
        events
            .iter()
            .map(|event| {
                let event =
                    normalize_domain_event(event).map_err(|error| decode_error(DECODE, error))?;
                let command_id = command_id
                    .map(|id| trimmed(&json!(id)))
                    .transpose()
                    .map_err(|_| decode_error(DECODE, "Invalid command id."))?;
                let sequence = self.append_agent_event(connection, command_id.as_ref(), &event)?;
                Ok(json!({ "sequence": sequence, "commandId": command_id, "event": event }))
            })
            .collect()
    }

    fn append_agent_event(
        &mut self,
        connection: &Connection,
        command_id: Option<&Value>,
        event: &Value,
    ) -> Stored<i64> {
        const INSERT: &str = "OrchestrationEventStore.appendAgentEvents:insert";
        let unencodable = |error: serde_json::Error| {
            decode_error("OrchestrationEventStore.appendAgentEvents:decode", error)
        };
        let event_type = text(event, "type").unwrap_or_default();
        let subagent = subagent_of(event);
        let prompt_key = subagent
            .and_then(|subagent| text(subagent, "id"))
            .map(|id| format!("{event_type}:{id}"));
        let hint = prompt_key
            .as_deref()
            .and_then(|key| self.prompt_hints.get(key));
        let payload_json = js_json::stringify(&event["payload"]).map_err(unencodable)?;
        let metadata_json =
            js_json::stringify(&metadata_for_v2_event(event)).map_err(unencodable)?;
        let prompt = subagent.and_then(|subagent| text(subagent, "prompt"));
        // Pruning keeps the events that retained events point at.
        let (sequence, stores_full_prompt) = connection
            .prepare_cached(
                "INSERT INTO orchestration_events (
                   event_id,
                   aggregate_kind,
                   stream_id,
                   stream_version,
                   event_type,
                   occurred_at,
                   command_id,
                   causation_event_id,
                   correlation_id,
                   actor_kind,
                   payload_json,
                   metadata_json,
                   application_event_version
                 )
                 VALUES (
                   ?1,
                   'thread',
                   ?2,
                   COALESCE(
                     (
                       SELECT MAX(stream_version) + 1
                       FROM orchestration_events
                       WHERE aggregate_kind = 'thread' AND stream_id = ?2
                     ),
                     0
                   ),
                   ?3,
                   ?4,
                   ?5,
                   NULL,
                   ?5,
                   ?6,
                   CASE WHEN ?9 IS NOT NULL AND EXISTS (
                     SELECT 1 FROM orchestration_events
                     WHERE sequence = ?9
                       AND json_type(payload_json, '$.promptSequence') IS NULL
                       AND json_extract(payload_json, '$.prompt') = ?10
                   ) THEN json_set(?7, '$.prompt', '', '$.promptSequence', ?9)
                   ELSE ?7 END,
                   ?8,
                   2
                 )
                 RETURNING
                   sequence,
                   json_type(payload_json, '$.promptSequence') IS NULL AS stores_full_prompt",
            )
            .and_then(|mut statement| {
                statement.query_row(
                    params![
                        text(event, "id"),
                        text(event, "threadId"),
                        event_type,
                        text(event, "occurredAt"),
                        command_id.and_then(Value::as_str),
                        if event.get("rawEventId").is_none() {
                            "server"
                        } else {
                            "provider"
                        },
                        payload_json,
                        metadata_json,
                        hint,
                        prompt,
                    ],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
                )
            })
            .map_err(sql_error(INSERT))?;
        if let Some(key) = prompt_key {
            let anchor = hint.filter(|_| !stores_full_prompt).unwrap_or(sequence);
            self.prompt_hints.set(key, anchor);
        }
        Ok(sequence)
    }
}

/// `inferActorKind`.
fn infer_actor_kind(event: &Value) -> &'static str {
    let command_id = text(event, "commandId");
    if command_id.is_some_and(|id| id.starts_with("provider:")) {
        return "provider";
    }
    if command_id.is_some_and(|id| id.starts_with("server:")) {
        return "server";
    }
    if ["providerTurnId", "providerItemId", "adapterKey"]
        .iter()
        .any(|key| event["metadata"].get(key).is_some())
    {
        return "provider";
    }
    if command_id.is_none() {
        return "server";
    }
    "client"
}

/// The payload as `appendProjectEvent` stores it: the caller's own keys and order, with only the
/// icon encoded.
fn project_payload_json(event: &Value) -> Result<String, String> {
    let mut payload = event["payload"].clone();
    if text(event, "type") != Some("project.deleted")
        && let Some(icon) = payload
            .get_mut("projectIcon")
            .filter(|icon| !icon.is_null())
    {
        *icon = stored_project_icon(icon).map_err(|_| "Invalid project icon.".to_owned())?;
    }
    js_json::stringify(&payload).map_err(|error| error.to_string())
}

/// `appendProjectEvent`: returns the event as the stored row reads. Call it inside the commit
/// transaction.
pub fn append_project_event(connection: &Connection, event: &Value) -> Stored<Value> {
    const DECODE: &str = "OrchestrationEventStore.appendProjectEvent:decode";
    let payload_json =
        project_payload_json(event).map_err(|message| decode_error(DECODE, message))?;
    let metadata = application_event_metadata(&event["metadata"])
        .map_err(|_| decode_error(DECODE, "Invalid project event metadata."))?;
    let metadata_json =
        js_json::stringify(&metadata).map_err(|error| decode_error(DECODE, error))?;
    // The ids the insert binds are the encoded ones.
    let mut request = event.clone();
    request["sequence"] = json!(0);
    request["metadata"] = metadata;
    let request =
        application_project_event(&request).map_err(|_| refused_project_event(DECODE, event))?;
    let row = connection
        .prepare_cached(
            "INSERT INTO orchestration_events (
               event_id,
               aggregate_kind,
               stream_id,
               stream_version,
               event_type,
               occurred_at,
               command_id,
               causation_event_id,
               correlation_id,
               actor_kind,
               payload_json,
               metadata_json,
               application_event_version
             )
             VALUES (
               ?1,
               'project',
               ?2,
               COALESCE(
                 (
                   SELECT stream_version + 1
                   FROM orchestration_events
                   WHERE aggregate_kind = 'project'
                     AND stream_id = ?2
                   ORDER BY stream_version DESC
                   LIMIT 1
                 ),
                 0
               ),
               ?3,
               ?4,
               ?5,
               ?6,
               ?7,
               ?8,
               ?9,
               ?10,
               2
             )
             RETURNING
               sequence,
               event_id,
               command_id,
               aggregate_kind,
               stream_id,
               event_type,
               occurred_at,
               payload_json,
               metadata_json,
               causation_event_id,
               correlation_id",
        )
        .and_then(|mut statement| {
            statement.query_row(
                params![
                    text(&request, "eventId"),
                    text(&request, "aggregateId"),
                    text(&request, "type"),
                    text(&request, "occurredAt"),
                    text(&request, "commandId"),
                    text(&request, "causationEventId"),
                    text(&request, "correlationId"),
                    infer_actor_kind(event),
                    payload_json,
                    metadata_json,
                ],
                ApplicationEventRow::read,
            )
        })
        .map_err(sql_error(
            "OrchestrationEventStore.appendProjectEvent:insert",
        ))?;
    row.to_project_event()
        .ok_or_else(|| decode_error(DECODE, "Invalid project event."))
}

struct ApplicationEventRow {
    sequence: i64,
    event_id: String,
    command_id: Option<String>,
    aggregate_kind: String,
    stream_id: String,
    event_type: String,
    occurred_at: String,
    payload_json: String,
    metadata_json: String,
    causation_event_id: Option<String>,
    correlation_id: Option<String>,
}

impl ApplicationEventRow {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            sequence: row.get(0)?,
            event_id: row.get(1)?,
            command_id: row.get(2)?,
            aggregate_kind: row.get(3)?,
            stream_id: row.get(4)?,
            event_type: row.get(5)?,
            occurred_at: row.get(6)?,
            payload_json: row.get(7)?,
            metadata_json: row.get(8)?,
            causation_event_id: row.get(9)?,
            correlation_id: row.get(10)?,
        })
    }

    /// `rowToProjectEvent`.
    fn to_project_event(&self) -> Option<Value> {
        application_project_event(&json!({
            "sequence": self.sequence,
            "eventId": self.event_id,
            "type": self.event_type,
            "aggregateKind": self.aggregate_kind,
            "aggregateId": self.stream_id,
            "occurredAt": self.occurred_at,
            "commandId": self.command_id,
            "causationEventId": self.causation_event_id,
            "correlationId": self.correlation_id,
            "payload": js_json::parse(&self.payload_json)?,
            "metadata": js_json::parse(&self.metadata_json)?,
        }))
        .ok()
    }

    /// `rowToApplicationStoredEvent`.
    fn to_application_stored_event(&self) -> Option<Value> {
        if self.aggregate_kind == "project" {
            self.to_project_event()
        } else {
            self.to_v2_stored_event()
        }
    }

    /// `keepKnownEventTypeRow`.
    fn has_known_event_type(&self) -> bool {
        if self.aggregate_kind == "project" {
            PROJECT_EVENT_TYPES.contains(&self.event_type.as_str())
        } else {
            is_known_event_type(&self.event_type)
        }
    }

    /// `rowToV2StoredEvent`.
    fn to_v2_stored_event(&self) -> Option<Value> {
        let mut event = json!({
            "id": self.event_id,
            "threadId": self.stream_id,
            "type": self.event_type,
            "occurredAt": self.occurred_at,
            "payload": js_json::parse(&self.payload_json)?,
        });
        if let Value::Object(metadata) =
            metadata_for_v2_event(&js_json::parse(&self.metadata_json)?)
        {
            event.as_object_mut()?.extend(metadata);
        }
        let event = normalize_domain_event(&event).ok()?;
        let command_id = match &self.command_id {
            Some(id) => trimmed(&json!(id)).ok()?,
            None => Value::Null,
        };
        Some(json!({ "sequence": self.sequence, "commandId": command_id, "event": event }))
    }
}

/// `readApplicationRows`. ?1 is the cursor, ?2 the last sequence and ?3 the limit.
fn read_application_rows(
    connection: &Connection,
    index: &str,
    conditions: &str,
    bindings: Vec<rusqlite::types::Value>,
) -> rusqlite::Result<Vec<ApplicationEventRow>> {
    connection
        .prepare_cached(&format!(
            "SELECT
               sequence,
               event_id,
               command_id,
               aggregate_kind,
               stream_id,
               event_type,
               occurred_at,
               {RESTORED_PAYLOAD_JSON} AS payload_json,
               metadata_json,
               causation_event_id,
               correlation_id
             FROM orchestration_events {index}
             WHERE sequence > ?1
               AND sequence <= ?2
               AND ({conditions})
             ORDER BY sequence ASC
             LIMIT ?3"
        ))?
        .query_map(params_from_iter(bindings), ApplicationEventRow::read)?
        .collect()
}

/// The rows of one `readAgentEvents` page, and where the next page starts.
fn read_agent_rows(
    connection: &Connection,
    after_sequence: i64,
    limit: i64,
    filter: &AgentEventFilter,
) -> Stored<(Vec<ApplicationEventRow>, Option<i64>)> {
    let page_limit = limit.min(READ_PAGE_SIZE);
    if page_limit <= 0 {
        return Ok((Vec::new(), None));
    }
    let filters = [
        ("stream_id", &filter.thread_id),
        ("command_id", &filter.command_id),
        ("event_type", &filter.event_type),
    ];
    let mut conditions = "application_event_version = 2 AND aggregate_kind = 'thread'".to_owned();
    let mut bindings: Vec<rusqlite::types::Value> = vec![
        after_sequence.into(),
        filter.through_sequence.unwrap_or(MAX_SAFE_INTEGER).into(),
        page_limit.into(),
    ];
    for (column, value) in filters {
        if let Some(value) = value {
            bindings.push(value.clone().into());
            conditions.push_str(&format!(" AND {column} = ?{}", bindings.len()));
        }
    }
    // Otherwise the sequence index wins and command lookups scan every V2 event.
    let index = if filter.command_id.is_some() {
        "INDEXED BY idx_orch_events_command_id"
    } else {
        ""
    };
    let rows = read_application_rows(connection, index, &conditions, bindings)
        .map_err(sql_error("OrchestrationEventStore.readAgentEvents:query"))?;
    let next = rows.last().map(|row| row.sequence).filter(|last| {
        rows.len() as i64 == page_limit
            && limit > page_limit
            && filter
                .through_sequence
                .is_none_or(|through| *last < through)
    });
    Ok((rows, next))
}

fn decode_rows(
    rows: &[ApplicationEventRow],
    operation: &str,
    decode: fn(&ApplicationEventRow) -> Option<Value>,
) -> Stored<Vec<Value>> {
    rows.iter()
        .map(|row| {
            decode(row).ok_or_else(|| {
                decode_error(operation, format_args!("Invalid event {}.", row.sequence))
            })
        })
        .collect()
}

/// `keepKnownEventTypeRow` over a page. The caller logs what was skipped.
fn keep_known(rows: Vec<ApplicationEventRow>) -> (Vec<ApplicationEventRow>, Vec<SkippedEvent>) {
    let (known, unknown): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(ApplicationEventRow::has_known_event_type);
    let skipped = unknown
        .into_iter()
        .map(|row| SkippedEvent {
            sequence: row.sequence,
            event_type_length: utf16_len(&row.event_type),
            aggregate_kind: row.aggregate_kind,
        })
        .collect();
    (known, skipped)
}

const DECODE_AGENT_EVENTS: &str = "OrchestrationEventStore.readAgentEvents:decode";

/// One page of `readAgentEvents`: at most `limit` events after `after_sequence`.
pub fn read_agent_events_page(
    connection: &Connection,
    after_sequence: i64,
    limit: i64,
    filter: &AgentEventFilter,
) -> Stored<AgentEventPage> {
    let (rows, next) = read_agent_rows(connection, after_sequence, limit, filter)?;
    let events = decode_rows(
        &rows,
        DECODE_AGENT_EVENTS,
        ApplicationEventRow::to_v2_stored_event,
    )?;
    Ok(AgentEventPage { events, next })
}

/// [`read_agent_events_page`] with `skipUnknownEventTypes`, for client replay only. Skipped rows
/// count toward `limit`.
pub fn read_known_agent_events_page(
    connection: &Connection,
    after_sequence: i64,
    limit: i64,
    filter: &AgentEventFilter,
) -> Stored<ReplayPage> {
    let (rows, next) = read_agent_rows(connection, after_sequence, limit, filter)?;
    let (rows, skipped) = keep_known(rows);
    let events = decode_rows(
        &rows,
        DECODE_AGENT_EVENTS,
        ApplicationEventRow::to_v2_stored_event,
    )?;
    Ok(ReplayPage {
        events,
        skipped,
        next,
    })
}

/// One page of `readApplicationEvents`: project and agent events after `after_sequence`. An
/// unknown event type fails the page unless `skip_unknown_event_types`; only client replay may
/// set it.
pub fn read_application_events_page(
    connection: &Connection,
    after_sequence: i64,
    through_sequence: i64,
    skip_unknown_event_types: bool,
) -> Stored<ReplayPage> {
    let rows = read_application_rows(
        connection,
        "INDEXED BY idx_orchestration_events_application_high_water",
        "aggregate_kind = 'project'
         OR (application_event_version = 2 AND aggregate_kind = 'thread')",
        vec![
            after_sequence.into(),
            through_sequence.into(),
            READ_PAGE_SIZE.into(),
        ],
    )
    .map_err(sql_error(
        "OrchestrationEventStore.readApplicationEvents:query",
    ))?;
    let next = rows
        .last()
        .map(|row| row.sequence)
        .filter(|last| rows.len() as i64 == READ_PAGE_SIZE && *last < through_sequence);
    let (rows, skipped) = if skip_unknown_event_types {
        keep_known(rows)
    } else {
        (rows, Vec::new())
    };
    let events = decode_rows(
        &rows,
        "OrchestrationEventStore.readApplicationEvents:decode",
        ApplicationEventRow::to_application_stored_event,
    )?;
    Ok(ReplayPage {
        events,
        skipped,
        next,
    })
}

/// `getAgentReplayStats`. It counts at most one event past `max_events`.
pub fn agent_replay_stats(
    connection: &Connection,
    thread_id: &str,
    after_sequence: i64,
    through_sequence: i64,
    max_events: i64,
) -> Stored<AgentReplayStats> {
    connection
        .prepare_cached(&format!(
            "SELECT
               COUNT(*),
               COALESCE(SUM(octet_length(payload_json)), 0),
               COALESCE(MAX(event_type = 'thread.created'), 0)
             FROM (
               SELECT {RESTORED_PAYLOAD_JSON} AS payload_json, event_type
               FROM orchestration_events
               WHERE aggregate_kind = 'thread'
                 AND stream_id = ?1
                 AND application_event_version = 2
                 AND sequence > ?2
                 AND sequence <= ?3
               ORDER BY sequence ASC
               LIMIT ?4
             )"
        ))
        .and_then(|mut statement| {
            statement.query_row(
                params![
                    thread_id,
                    after_sequence,
                    through_sequence,
                    max_events.max(0).saturating_add(1),
                ],
                |row| {
                    Ok(AgentReplayStats {
                        event_count: row.get(0)?,
                        raw_payload_bytes: row.get(1)?,
                        has_create_event: row.get(2)?,
                    })
                },
            )
        })
        .map_err(sql_error(
            "OrchestrationEventStore.getAgentReplayStats:query",
        ))
}

/// `getReplayStats`.
pub fn replay_stats(
    connection: &Connection,
    after_sequence: i64,
    through_sequence: i64,
) -> Stored<ReplayStats> {
    connection
        .prepare_cached(&format!(
            "SELECT
               COUNT(*),
               COALESCE(SUM(octet_length({RESTORED_PAYLOAD_JSON})), 0)
             FROM orchestration_events
               INDEXED BY idx_orchestration_events_application_high_water
             WHERE sequence > ?1
               AND sequence <= ?2
               AND (
                 aggregate_kind = 'project'
                 OR (application_event_version = 2 AND aggregate_kind = 'thread')
               )"
        ))
        .and_then(|mut statement| {
            statement.query_row([after_sequence, through_sequence], |row| {
                Ok(ReplayStats {
                    event_count: row.get(0)?,
                    raw_payload_bytes: row.get(1)?,
                })
            })
        })
        .map_err(sql_error("OrchestrationEventStore.getReplayStats:query"))
}

/// `latestAgentSequence`.
pub fn latest_agent_sequence(connection: &Connection, thread_id: Option<&str>) -> Stored<i64> {
    // The planner can otherwise pick the covering stream index and scan every agent event.
    let (index, thread) = match thread_id {
        None => ("idx_orchestration_events_application_sequence", ""),
        Some(_) => (
            "idx_orchestration_events_agent_stream_sequence",
            "AND stream_id = ?1",
        ),
    };
    connection
        .prepare_cached(&format!(
            "SELECT MAX(sequence) AS sequence
             FROM orchestration_events INDEXED BY {index}
             WHERE application_event_version = 2
               AND aggregate_kind = 'thread'
               {thread}"
        ))
        .and_then(|mut statement| {
            statement.query_row(params_from_iter(thread_id), |row| {
                row.get::<_, Option<i64>>(0)
            })
        })
        .map(Option::unwrap_or_default)
        .map_err(sql_error(
            "OrchestrationEventStore.latestAgentSequence:query",
        ))
}

/// `latestApplicationSequence`.
pub fn latest_application_sequence(connection: &Connection) -> Stored<i64> {
    // The OR planner otherwise scans every V2 event instead of seeking the final sequence.
    connection
        .prepare_cached(
            "SELECT MAX(sequence) AS sequence
             FROM orchestration_events INDEXED BY idx_orchestration_events_application_high_water
             WHERE aggregate_kind = 'project'
               OR (application_event_version = 2 AND aggregate_kind = 'thread')",
        )
        .and_then(|mut statement| statement.query_row([], |row| row.get::<_, Option<i64>>(0)))
        .map(Option::unwrap_or_default)
        .map_err(sql_error(
            "OrchestrationEventStore.latestApplicationSequence:query",
        ))
}

/// `prunedThroughSequence`: replay from a cursor below this misses pruned events.
pub fn pruned_through_sequence(connection: &Connection) -> Stored<i64> {
    connection
        .query_row(
            "SELECT last_sequence FROM orchestration_v2_projection_metadata
             WHERE projection_name = ?1",
            [EVENT_LOG_PRUNED_THROUGH],
            |row| row.get(0),
        )
        .optional()
        .map(Option::unwrap_or_default)
        .map_err(sql_error(
            "OrchestrationEventStore.prunedThroughSequence:query",
        ))
}

#[cfg(test)]
#[path = "orchestration_event_store_tests.rs"]
mod tests;
