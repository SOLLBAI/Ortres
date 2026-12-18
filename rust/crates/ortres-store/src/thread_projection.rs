//! `ProjectionStoreV2.getThreadProjection(threadId)`, the unwindowed
//! `readProjection(threadId, new Set())`: the thread is read with `readCanonicalProjection` (no
//! window, fields or filter). When `inheritedRunFork(thread)` is `null`, or names a thread
//! already read on the way here, it comes back with `withLocalVisibleTurnItems`; otherwise the
//! source thread is read the same way and `buildVisibleTurnItems` (in `thread_projection_fork`)
//! prefixes the inherited rows. The result is the projection Node encodes with
//! `Schema.toCodecJson(OrchestrationV2ThreadProjection)`, before any wire projection.
//!
//! Every row goes through the O49a-c codecs. A row Node's decode rejects fails the read with
//! `ProjectionStoreReadError`, like Node; a row those codecs hand back hands the whole read back.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};
use serde_json::{Map, Value};

use crate::payload_scalars::iso_millis;
use crate::projection_provider_payloads::{
    decode_checkpoint_payload, decode_checkpoint_scope_payload, decode_context_handoff_payload,
    decode_context_transfer_payload, decode_provider_session_payload,
    decode_provider_thread_payload, decode_provider_turn_payload, decode_runtime_request_payload,
};
use crate::projection_run_payloads::{
    ProjectionPayload, decode_message_payload, decode_node_payload, decode_plan_payload,
    decode_run_attempt_payload, decode_run_payload, decode_subagent_payload,
};
use crate::shell_provider_fields::locale_compare;
use crate::thread_payload::decode_thread_payload;
use crate::thread_projection_fork::build_visible_turn_items;
use crate::turn_item_payload::{TurnItemPayload, decode_turn_item_payload};

/// What `getThreadProjection(threadId)` gives.
#[derive(Debug, Clone, PartialEq)]
pub enum ThreadProjectionRead {
    /// The encoded `OrchestrationV2ThreadProjection`.
    Projection(Value),
    /// `ProjectionStoreThreadNotFoundError` for this thread id.
    ThreadNotFound(String),
    /// `ProjectionStoreReadError` for this thread id: a stored row Node's decode rejects.
    ReadError(String),
    /// A row or a case this port does not cover; let Node read it.
    HandBack,
}

/// `getThreadProjection(threadId)`: `readProjection(threadId, new Set())`.
pub fn read_thread_projection(
    connection: &Connection,
    thread_id: &str,
) -> Result<ThreadProjectionRead, rusqlite::Error> {
    Ok(match read_projection(connection, thread_id, &[])? {
        Projected::Found(read) => {
            ThreadProjectionRead::Projection(read.projection.into_json(read.visible))
        }
        Projected::NotFound(thread_id) => ThreadProjectionRead::ThreadNotFound(thread_id),
        Projected::ReadError(thread_id) => ThreadProjectionRead::ReadError(thread_id),
        Projected::HandBack => ThreadProjectionRead::HandBack,
    })
}

/// A read projection and its `visibleTurnItems`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReadProjection {
    pub(crate) projection: CanonicalProjection,
    pub(crate) visible: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Projected {
    Found(Box<ReadProjection>),
    NotFound(String),
    ReadError(String),
    HandBack,
}

/// `readProjection(threadId, seenThreadIds)` without a window. Errors keep the id of the thread
/// whose read failed, like Node's `mapError`, which passes both error types through.
fn read_projection(
    connection: &Connection,
    thread_id: &str,
    seen_thread_ids: &[String],
) -> Result<Projected, rusqlite::Error> {
    let projection = match read_canonical_projection(connection, thread_id)? {
        Canonical::Found(projection) => *projection,
        Canonical::NotFound => return Ok(Projected::NotFound(thread_id.into())),
        Canonical::ReadError => return Ok(Projected::ReadError(thread_id.into())),
        Canonical::HandBack => return Ok(Projected::HandBack),
    };
    let fork = inherited_run_fork(&projection.thread).map(|forked_from| {
        (
            str_field(forked_from, "threadId").map(str::to_owned),
            str_field(forked_from, "runId").map(str::to_owned),
        )
    });
    let (source_thread_id, source_run_id) = match fork {
        None => {
            let visible = local_visible_turn_items(&projection);
            return Ok(Projected::Found(Box::new(ReadProjection {
                projection,
                visible,
            })));
        }
        Some((Some(source_thread_id), Some(source_run_id))) => (source_thread_id, source_run_id),
        // The thread codec only lets a run fork through with both ids.
        Some(_) => return Ok(Projected::HandBack),
    };
    if seen_thread_ids.contains(&source_thread_id) {
        let visible = local_visible_turn_items(&projection);
        return Ok(Projected::Found(Box::new(ReadProjection {
            projection,
            visible,
        })));
    }

    let mut seen = seen_thread_ids.to_vec();
    seen.push(thread_id.to_owned());
    let source = match read_projection(connection, &source_thread_id, &seen)? {
        Projected::Found(source) => source,
        other => return Ok(other),
    };
    let Some(visible) =
        build_visible_turn_items(&projection, &source, &source_thread_id, &source_run_id)
    else {
        return Ok(Projected::HandBack);
    };
    Ok(Projected::Found(Box::new(ReadProjection {
        projection,
        visible,
    })))
}

// ---------------------------------------------------------------------------------------------
// readCanonicalProjection

/// The in-memory `OrchestrationV2ThreadProjection`, each record already encoded.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CanonicalProjection {
    pub(crate) thread: Value,
    pub(crate) runs: Vec<Value>,
    pub(crate) attempts: Vec<Value>,
    pub(crate) nodes: Vec<Value>,
    pub(crate) subagents: Vec<Value>,
    pub(crate) provider_sessions: Vec<Value>,
    pub(crate) provider_threads: Vec<Value>,
    pub(crate) provider_turns: Vec<Value>,
    pub(crate) runtime_requests: Vec<Value>,
    pub(crate) messages: Vec<Value>,
    pub(crate) plans: Vec<Value>,
    pub(crate) turn_items: Vec<Value>,
    pub(crate) checkpoint_scopes: Vec<Value>,
    pub(crate) checkpoints: Vec<Value>,
    pub(crate) context_handoffs: Vec<Value>,
    pub(crate) context_transfers: Vec<Value>,
}

impl CanonicalProjection {
    /// The projection with these `visibleTurnItems`, in schema field order.
    pub(crate) fn into_json(self, visible_turn_items: Vec<Value>) -> Value {
        let updated_at = self.thread.get("updatedAt").cloned().unwrap_or(Value::Null);
        let mut out = Map::new();
        out.insert("thread".into(), self.thread);
        out.insert("runs".into(), Value::Array(self.runs));
        out.insert("attempts".into(), Value::Array(self.attempts));
        out.insert("nodes".into(), Value::Array(self.nodes));
        out.insert("subagents".into(), Value::Array(self.subagents));
        out.insert(
            "providerSessions".into(),
            Value::Array(self.provider_sessions),
        );
        out.insert(
            "providerThreads".into(),
            Value::Array(self.provider_threads),
        );
        out.insert("providerTurns".into(), Value::Array(self.provider_turns));
        out.insert(
            "runtimeRequests".into(),
            Value::Array(self.runtime_requests),
        );
        out.insert("messages".into(), Value::Array(self.messages));
        out.insert("plans".into(), Value::Array(self.plans));
        out.insert("turnItems".into(), Value::Array(self.turn_items));
        out.insert(
            "checkpointScopes".into(),
            Value::Array(self.checkpoint_scopes),
        );
        out.insert("checkpoints".into(), Value::Array(self.checkpoints));
        out.insert(
            "contextHandoffs".into(),
            Value::Array(self.context_handoffs),
        );
        out.insert(
            "contextTransfers".into(),
            Value::Array(self.context_transfers),
        );
        out.insert("visibleTurnItems".into(), Value::Array(visible_turn_items));
        out.insert("updatedAt".into(), updated_at);
        Value::Object(out)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Canonical {
    Found(Box<CanonicalProjection>),
    NotFound,
    ReadError,
    HandBack,
}

/// Whether any row so far was rejected (Node fails the read whatever the order) or handed back.
#[derive(Default)]
pub(crate) struct Outcome {
    pub(crate) rejected: bool,
    pub(crate) handed_back: bool,
}

impl Outcome {
    fn take(&mut self, payload: ProjectionPayload, into: &mut Vec<Value>) {
        match payload {
            ProjectionPayload::Row(row) => into.push(row),
            ProjectionPayload::Rejected => self.rejected = true,
            ProjectionPayload::HandBack => self.handed_back = true,
        }
    }
}

pub(crate) fn payloads(
    connection: &Connection,
    sql: &str,
    thread_id: &str,
) -> Result<Vec<String>, rusqlite::Error> {
    let mut stmt = connection.prepare(sql)?;
    let rows = stmt.query_map(params![thread_id], |row| row.get::<_, String>(0))?;
    rows.collect()
}

pub(crate) fn decode_all(
    outcome: &mut Outcome,
    rows: Vec<String>,
    decode: fn(&str) -> ProjectionPayload,
) -> Vec<Value> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        outcome.take(decode(&row), &mut out);
    }
    out
}

pub(crate) const THREAD_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_threads
WHERE thread_id = ?1
LIMIT 1";

const TURN_ITEMS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_turn_items
WHERE thread_id = ?1
ORDER BY ordinal ASC, turn_item_id ASC";

const RUNS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_runs
WHERE thread_id = ?1
ORDER BY ordinal ASC";

const ATTEMPTS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_run_attempts
WHERE thread_id = ?1
ORDER BY run_id ASC, attempt_ordinal ASC";

const NODES_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_nodes AS node
WHERE node.thread_id = ?1
ORDER BY COALESCE(node.started_at, ''), node.node_id ASC";

const SUBAGENTS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_subagents AS subagent
WHERE thread_id = ?1
ORDER BY COALESCE(started_at, ''), subagent_id ASC";

const PROVIDER_SESSIONS_SQL: &str = "SELECT sessions.payload_json
FROM orchestration_v2_projection_provider_sessions AS sessions
INNER JOIN orchestration_v2_projection_provider_session_bindings AS bindings
  ON bindings.provider_session_id = sessions.provider_session_id
WHERE bindings.thread_id = ?1
ORDER BY sessions.updated_at ASC, sessions.provider_session_id ASC";

const PROVIDER_THREADS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_provider_threads
WHERE (thread_id = ?1
   OR owner_node_id IN (
  SELECT owner.node_id
  FROM orchestration_v2_projection_provider_threads AS owned
    INDEXED BY orchestration_v2_projection_provider_threads_owner_idx
  CROSS JOIN orchestration_v2_projection_nodes AS owner
    ON owner.node_id = owned.owner_node_id
  WHERE owned.owner_node_id IS NOT NULL AND owner.thread_id = ?1
)
   OR provider_thread_id IN (
     SELECT provider_thread_id
     FROM orchestration_v2_projection_subagents
     WHERE thread_id = ?1
       AND provider_thread_id IS NOT NULL
   ))
ORDER BY COALESCE(first_run_ordinal, 0), provider_thread_id ASC";

const PROVIDER_TURNS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_provider_turns
WHERE thread_id = ?1
ORDER BY provider_thread_id ASC, ordinal ASC";

const RUNTIME_REQUESTS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_runtime_requests
WHERE thread_id = ?1
ORDER BY created_at ASC, runtime_request_id ASC";

const MESSAGES_SQL: &str = "SELECT payload_json FROM orchestration_v2_projection_messages
WHERE thread_id = ?1
ORDER BY created_at ASC, message_id ASC";

const PLANS_SQL: &str = "SELECT payload_json FROM orchestration_v2_projection_plans
WHERE thread_id = ?1 ORDER BY plan_id ASC";

const CHECKPOINT_SCOPES_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_checkpoint_scopes
WHERE thread_id = ?1
ORDER BY ordinal_within_parent ASC, scope_id ASC";

const CHECKPOINTS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_checkpoints
WHERE thread_id = ?1
ORDER BY scope_id ASC, ordinal_within_scope ASC";

const CONTEXT_HANDOFFS_SQL: &str =
    "SELECT payload_json FROM orchestration_v2_projection_context_handoffs
WHERE thread_id = ?1 ORDER BY rowid ASC";

const CONTEXT_TRANSFERS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_context_transfers
WHERE (source_thread_id = ?1 OR target_thread_id = ?1)
ORDER BY rowid ASC";

/// `readCanonicalProjection(threadId)` with no window, fields or filter.
pub(crate) fn read_canonical_projection(
    connection: &Connection,
    thread_id: &str,
) -> Result<Canonical, rusqlite::Error> {
    let thread_rows = payloads(connection, THREAD_SQL, thread_id)?;
    let Some(thread_row) = thread_rows.into_iter().next() else {
        return Ok(Canonical::NotFound);
    };
    let mut outcome = Outcome::default();

    let mut turn_items = Vec::new();
    for row in payloads(connection, TURN_ITEMS_SQL, thread_id)? {
        match decode_turn_item_payload(&row) {
            TurnItemPayload::Item(item) => turn_items.push(item),
            TurnItemPayload::Rejected => outcome.rejected = true,
            TurnItemPayload::HandBack => outcome.handed_back = true,
        }
    }

    // `decodeThreadPayload`; text serde_json can not parse may still be JSON to Node.
    let thread = if serde_json::from_str::<Value>(&thread_row).is_err() {
        outcome.handed_back = true;
        None
    } else {
        let decoded = decode_thread_payload(&thread_row);
        if decoded.is_none() {
            outcome.rejected = true;
        }
        decoded
    };

    let runs = decode_all(
        &mut outcome,
        payloads(connection, RUNS_SQL, thread_id)?,
        decode_run_payload,
    );
    let attempts = decode_all(
        &mut outcome,
        payloads(connection, ATTEMPTS_SQL, thread_id)?,
        decode_run_attempt_payload,
    );
    let nodes = decode_all(
        &mut outcome,
        payloads(connection, NODES_SQL, thread_id)?,
        decode_node_payload,
    );
    let subagents = decode_all(
        &mut outcome,
        payloads(connection, SUBAGENTS_SQL, thread_id)?,
        decode_subagent_payload,
    );
    let provider_sessions = decode_all(
        &mut outcome,
        payloads(connection, PROVIDER_SESSIONS_SQL, thread_id)?,
        decode_provider_session_payload,
    );
    let provider_threads = decode_all(
        &mut outcome,
        payloads(connection, PROVIDER_THREADS_SQL, thread_id)?,
        decode_provider_thread_payload,
    );
    let provider_turns = decode_all(
        &mut outcome,
        payloads(connection, PROVIDER_TURNS_SQL, thread_id)?,
        decode_provider_turn_payload,
    );
    let runtime_requests = decode_all(
        &mut outcome,
        payloads(connection, RUNTIME_REQUESTS_SQL, thread_id)?,
        decode_runtime_request_payload,
    );
    let messages = decode_all(
        &mut outcome,
        payloads(connection, MESSAGES_SQL, thread_id)?,
        decode_message_payload,
    );
    let plans = decode_all(
        &mut outcome,
        payloads(connection, PLANS_SQL, thread_id)?,
        decode_plan_payload,
    );
    let checkpoint_scopes = decode_all(
        &mut outcome,
        payloads(connection, CHECKPOINT_SCOPES_SQL, thread_id)?,
        decode_checkpoint_scope_payload,
    );
    let checkpoints = decode_all(
        &mut outcome,
        payloads(connection, CHECKPOINTS_SQL, thread_id)?,
        decode_checkpoint_payload,
    );
    let context_handoffs = decode_all(
        &mut outcome,
        payloads(connection, CONTEXT_HANDOFFS_SQL, thread_id)?,
        decode_context_handoff_payload,
    );
    let context_transfers = decode_all(
        &mut outcome,
        payloads(connection, CONTEXT_TRANSFERS_SQL, thread_id)?,
        decode_context_transfer_payload,
    );

    // Any rejection fails Node's read, whichever row it meets first.
    if outcome.rejected {
        return Ok(Canonical::ReadError);
    }
    let Some(thread) = thread else {
        return Ok(Canonical::HandBack);
    };
    if outcome.handed_back {
        return Ok(Canonical::HandBack);
    }
    let Some(messages) = sort_messages_by_turn_item_order(messages, &turn_items) else {
        return Ok(Canonical::HandBack);
    };

    Ok(Canonical::Found(Box::new(CanonicalProjection {
        thread,
        runs,
        attempts,
        nodes,
        subagents,
        provider_sessions,
        provider_threads,
        provider_turns,
        runtime_requests,
        messages,
        plans,
        turn_items,
        checkpoint_scopes,
        checkpoints,
        context_handoffs,
        context_transfers,
    })))
}

// ---------------------------------------------------------------------------------------------
// sortMessagesByTurnItemOrder

pub(crate) fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub(crate) fn number_field(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `sortMessagesByTurnItemOrder(messages, turnItems)`: by the smallest ordinal of a user or
/// assistant item naming the message, then `createdAt`, then `id.localeCompare`. `None` when two
/// messages reach the id comparison with ids outside ASCII, where the ICU order is not ported.
pub(crate) fn sort_messages_by_turn_item_order(
    messages: Vec<Value>,
    turn_items: &[Value],
) -> Option<Vec<Value>> {
    let mut ordinals: HashMap<&str, f64> = HashMap::new();
    for item in turn_items {
        let type_ = str_field(item, "type");
        if type_ != Some("user_message") && type_ != Some("assistant_message") {
            continue;
        }
        let (Some(message_id), Some(ordinal)) =
            (str_field(item, "messageId"), number_field(item, "ordinal"))
        else {
            continue;
        };
        let entry = ordinals.entry(message_id).or_insert(ordinal);
        if ordinal < *entry {
            *entry = ordinal;
        }
    }
    let mut keyed = Vec::with_capacity(messages.len());
    for message in messages {
        let id = str_field(&message, "id")?.to_owned();
        let ordinal = ordinals
            .get(id.as_str())
            .copied()
            .unwrap_or(MAX_SAFE_INTEGER);
        let created_at = iso_millis(str_field(&message, "createdAt")?)?;
        keyed.push((ordinal, created_at, id, message));
    }
    let mut unported = false;
    // `toSorted` is stable, like `sort_by`.
    keyed.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(Ordering::Equal)
            .then(left.1.cmp(&right.1))
            .then_with(|| {
                if !left.2.is_ascii() || !right.2.is_ascii() {
                    unported = true;
                }
                locale_compare(&left.2, &right.2)
            })
    });
    if unported {
        return None;
    }
    Some(
        keyed
            .into_iter()
            .map(|(_, _, _, message)| message)
            .collect(),
    )
}

// ---------------------------------------------------------------------------------------------
// Visibility (`packages/shared/src/orchestrationV2Timeline.ts`)

pub(crate) fn is_null_or_missing(value: &Value, key: &str) -> bool {
    value.get(key).is_none_or(Value::is_null)
}

/// `isHeldRun`: still queued, or cancelled before it started.
fn is_held_run(run: &Value) -> bool {
    match str_field(run, "status") {
        Some("queued") => true,
        Some("cancelled") => is_null_or_missing(run, "startedAt"),
        _ => false,
    }
}

/// `createOrchestrationV2TurnItemVisibility({ runs, attempts, items })`.
pub(crate) struct TurnItemVisibility {
    /// Rolled-back or held runs, by id, with their status.
    statuses: HashMap<String, String>,
    superseded_roots: HashMap<String, HashSet<Option<String>>>,
    interrupt_runs: HashSet<Option<String>>,
}

impl TurnItemVisibility {
    pub(crate) fn new<'a>(
        runs: impl IntoIterator<Item = &'a Value>,
        attempts: &[Value],
        items: &[Value],
    ) -> Self {
        let mut statuses = HashMap::new();
        for run in runs {
            let Some(id) = str_field(run, "id") else {
                continue;
            };
            if str_field(run, "status") == Some("rolled_back") || is_held_run(run) {
                statuses.insert(
                    id.to_owned(),
                    str_field(run, "status").unwrap_or_default().to_owned(),
                );
            } else {
                statuses.remove(id);
            }
        }
        let mut superseded_roots: HashMap<String, HashSet<Option<String>>> = HashMap::new();
        for attempt in attempts {
            if str_field(attempt, "status") != Some("superseded") {
                continue;
            }
            let Some(run_id) = str_field(attempt, "runId") else {
                continue;
            };
            superseded_roots
                .entry(run_id.to_owned())
                .or_default()
                .insert(str_field(attempt, "rootNodeId").map(str::to_owned));
        }
        let mut interrupt_runs = HashSet::new();
        if !superseded_roots.is_empty() {
            for item in items {
                if str_field(item, "type") == Some("run_interrupt_request") {
                    interrupt_runs.insert(str_field(item, "runId").map(str::to_owned));
                }
            }
        }
        Self {
            statuses,
            superseded_roots,
            interrupt_runs,
        }
    }

    pub(crate) fn is_visible(&self, item: &Value) -> bool {
        if self.statuses.is_empty() && self.superseded_roots.is_empty() {
            return true;
        }
        let run_id = str_field(item, "runId");
        let status = run_id
            .and_then(|id| self.statuses.get(id))
            .map(String::as_str);
        if status == Some("rolled_back") {
            return false;
        }
        let type_ = str_field(item, "type");
        if matches!(status, Some("queued" | "cancelled"))
            && type_ == Some("user_message")
            && str_field(item, "inputIntent") == Some("queued_turn")
        {
            return false;
        }
        let node_id = str_field(item, "nodeId");
        !(type_ == Some("run_interrupt_result")
            && run_id.is_some()
            && node_id.is_some()
            && run_id
                .and_then(|id| self.superseded_roots.get(id))
                .is_some_and(|roots| roots.contains(&node_id.map(str::to_owned)))
            && !self.interrupt_runs.contains(&run_id.map(str::to_owned)))
    }
}

/// One `OrchestrationV2ProjectedTurnItem`, encoded.
pub(crate) fn projected_turn_item(
    position: usize,
    visibility: &str,
    source_thread_id: Value,
    source_item_id: Value,
    item: Value,
) -> Value {
    let mut row = Map::new();
    row.insert("position".into(), Value::from(position));
    row.insert("visibility".into(), Value::String(visibility.into()));
    row.insert("sourceThreadId".into(), source_thread_id);
    row.insert("sourceItemId".into(), source_item_id);
    row.insert("item".into(), item);
    Value::Object(row)
}

/// `activeLocalTurnItems(projection)`: the visible items of the thread itself, numbered from 0.
pub(crate) fn active_local_turn_items(projection: &CanonicalProjection) -> Vec<Value> {
    let visibility = TurnItemVisibility::new(
        &projection.runs,
        &projection.attempts,
        &projection.turn_items,
    );
    projection
        .turn_items
        .iter()
        .filter(|item| visibility.is_visible(item))
        .enumerate()
        .map(|(position, item)| {
            projected_turn_item(
                position,
                "local",
                item.get("threadId").cloned().unwrap_or(Value::Null),
                item.get("id").cloned().unwrap_or(Value::Null),
                item.clone(),
            )
        })
        .collect()
}

/// `localVisibleTurnItems(projection)`.
pub(crate) fn local_visible_turn_items(projection: &CanonicalProjection) -> Vec<Value> {
    active_local_turn_items(projection)
}

/// `inheritedRunFork(thread)`: the run a thread was forked from, unless it is a side chat.
pub(crate) fn inherited_run_fork(thread: &Value) -> Option<&Value> {
    let forked_from = thread.get("forkedFrom")?;
    let side_chat = thread
        .get("lineage")
        .and_then(|lineage| lineage.get("sideChat"))
        .and_then(Value::as_bool)
        == Some(true);
    (str_field(forked_from, "type") == Some("run") && !side_chat).then_some(forked_from)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    // Recorded by `rust/fixtures/golden/thread_projection/generate.mts`: the DDL of a database
    // built by the real migrations, the world's rows, and Node's encoded `getThreadProjection`.
    const SCHEMA: &str = include_str!("../../../fixtures/golden/thread_projection/schema.sql");
    const WORLD: &str = include_str!("../../../fixtures/golden/thread_projection/world.sql");

    fn open() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(WORLD).unwrap();
        connection
    }

    fn golden(name: &str) -> String {
        let path = format!(
            "{}/../../fixtures/golden/thread_projection/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        // The files are formatted by `vp fmt`; parsing keeps their key order (`preserve_order`),
        // so the comparison is still exact JSON text.
        let text = std::fs::read_to_string(path).unwrap();
        render(&serde_json::from_str::<Value>(&text).unwrap())
    }

    fn render(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    fn node_output(read: ThreadProjectionRead) -> String {
        match read {
            ThreadProjectionRead::Projection(value) => render(&value),
            ThreadProjectionRead::ThreadNotFound(thread_id) => render(&serde_json::json!({
                "error": "ProjectionStoreThreadNotFoundError",
                "threadId": thread_id,
            })),
            ThreadProjectionRead::ReadError(thread_id) => render(&serde_json::json!({
                "error": "ProjectionStoreReadError",
                "threadId": thread_id,
            })),
            ThreadProjectionRead::HandBack => "hand back".to_owned(),
        }
    }

    fn check(case: &str, thread_id: &str) {
        let connection = open();
        let read = read_thread_projection(&connection, thread_id).unwrap();
        assert_eq!(node_output(read), golden(case), "{case}");
    }

    #[test]
    fn thread_projection_plain_thread_with_every_item_kind() {
        check("plain", "plain");
    }

    #[test]
    fn thread_projection_side_chat_shows_only_its_rows() {
        check("side_chat", "side");
    }

    #[test]
    fn thread_projection_rolled_back_and_held_runs_hide_their_items() {
        check("rolled_back", "rolled");
    }

    #[test]
    fn thread_projection_pending_approval_and_secret_request() {
        check("pending_requests", "pending");
    }

    #[test]
    fn thread_projection_forks_that_are_not_run_forks() {
        check("node_fork", "nodefork");
        check("provider_thread_fork", "ptfork");
    }

    #[test]
    fn thread_projection_rejected_row_fails_the_read() {
        check("rejected_item", "broken");
    }

    #[test]
    fn thread_projection_missing_thread() {
        check("missing_thread", "missing");
    }

    #[test]
    fn thread_projection_hands_back_rows_the_codecs_do_not_cover() {
        let connection = open();
        // Lone surrogates: JSON.parse takes them, serde_json does not.
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_turn_items
                 SET payload_json = replace(payload_json, '\"hello\"', '\"\\ud800\"')
                 WHERE turn_item_id = 'item-side-1'",
            )
            .unwrap();
        assert_eq!(
            read_thread_projection(&connection, "side").unwrap(),
            ThreadProjectionRead::HandBack
        );
    }

    #[test]
    fn thread_projection_rejection_wins_over_hand_back() {
        let connection = open();
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_turn_items
                 SET payload_json = replace(payload_json, '\"hello\"', '\"\\ud800\"')
                 WHERE turn_item_id = 'item-side-1';
                 UPDATE orchestration_v2_projection_runs
                 SET payload_json = json_set(payload_json, '$.status', 'nope')
                 WHERE run_id = 'run-s1'",
            )
            .unwrap();
        assert_eq!(
            read_thread_projection(&connection, "side").unwrap(),
            ThreadProjectionRead::ReadError("side".into())
        );
    }

    #[test]
    fn thread_projection_message_order() {
        let items = vec![
            serde_json::json!({"type": "assistant_message", "messageId": "b", "ordinal": 4}),
            serde_json::json!({"type": "user_message", "messageId": "b", "ordinal": 2}),
            serde_json::json!({"type": "reasoning", "messageId": "a", "ordinal": 0}),
            serde_json::json!({"type": "user_message", "messageId": "c", "ordinal": 2}),
        ];
        let message = |id: &str, at: &str| serde_json::json!({"id": id, "createdAt": at});
        let sorted = sort_messages_by_turn_item_order(
            vec![
                message("a", "2026-01-01T00:00:00.000Z"),
                message("c", "2026-01-01T00:00:01.000Z"),
                message("b", "2026-01-01T00:00:01.000Z"),
                message("d", "2026-01-01T00:00:00.000Z"),
            ],
            &items,
        )
        .unwrap();
        let ids: Vec<&str> = sorted.iter().filter_map(|m| str_field(m, "id")).collect();
        assert_eq!(ids, ["b", "c", "a", "d"]);
        assert_eq!(
            sort_messages_by_turn_item_order(
                vec![
                    message("é", "2026-01-01T00:00:00.000Z"),
                    message("e", "2026-01-01T00:00:00.000Z"),
                ],
                &[],
            ),
            None
        );
    }
}
