//! Windowed projection reads: `readProjection(threadId, seenThreadIds, window)` with a
//! `ProjectionWindow`, the window branches of `readCanonicalProjection`, `retainedWindowRows`, and
//! `ProjectionStoreV2.getThreadSnapshotWindow(threadId, options)` on top of them
//! (`apps/server/src/orchestration-v2/ProjectionStore.ts`).
//!
//! The SQL is Node's, with each interpolated value bound by name. A window keeps the newest rows
//! (whole user turns when it has a `userTurnLimit`), folds large groups of finished work into
//! their first row with `deferredWork` when asked to, and reads only the records those rows and
//! the live work name. A run fork's source is read with a window that stops at the fork run;
//! once the fork's own rows fill a page of user turns, the source's rows are only counted.
//!
//! Like the unwindowed read, a stored row Node's decode rejects fails the read with
//! `ProjectionStoreReadError`, and a row the O49a-c codecs hand back hands the read back. So does
//! a row they hold only by value, unless the options take those.

use std::cmp::Ordering;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value};

use crate::control_reads::decode_thread_row;
use crate::projection_provider_payloads::{
    decode_checkpoint_payload, decode_checkpoint_scope_payload, decode_context_handoff_payload,
    decode_context_transfer_payload, decode_provider_session_payload,
    decode_provider_thread_payload, decode_provider_turn_payload, decode_runtime_request_payload,
};
use crate::projection_run_payloads::{
    decode_message_payload, decode_node_payload, decode_plan_payload, decode_run_attempt_payload,
    decode_run_payload, decode_subagent_payload,
};
use crate::shell_provider_fields::locale_compare;
use crate::thread_projection::{
    Canonical, CanonicalProjection, Outcome, Projected, ReadProjection, THREAD_SQL,
    active_local_turn_items, decode_all, inherited_run_fork, is_null_or_missing,
    local_visible_turn_items, number_field, payloads, sort_messages_by_turn_item_order, str_field,
};
use crate::thread_projection_fork::{
    build_visible_turn_items, build_visible_turn_items_after_inherited,
};
use crate::turn_item_payload::{TurnItemPayload, decode_turn_item_payload};

// ---------------------------------------------------------------------------------------------
// `threadHistoryPaging.ts`

/// `THREAD_HISTORY_PAGE_POLICY.maxUserTurns`.
pub const THREAD_HISTORY_MAX_USER_TURNS: u32 = 10;
/// `THREAD_HISTORY_PAGE_POLICY.maxItems`.
pub const THREAD_HISTORY_MAX_ITEMS: u32 = 75;
/// `THREAD_HISTORY_PAGE_POLICY.maxTurnItems`.
pub const THREAD_HISTORY_MAX_TURN_ITEMS: u32 = 500;
/// `THREAD_HISTORY_SNAPSHOT_ROW_LIMIT`: `maxItems + 2`.
pub const THREAD_HISTORY_SNAPSHOT_ROW_LIMIT: u32 = THREAD_HISTORY_MAX_ITEMS + 2;
/// `THREAD_HISTORY_TURN_SNAPSHOT_ROW_LIMIT`: `maxTurnItems + 2`.
pub const THREAD_HISTORY_TURN_SNAPSHOT_ROW_LIMIT: u32 = THREAD_HISTORY_MAX_TURN_ITEMS + 2;
/// `ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION`.
pub const ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION: i64 = 2;

/// `isThreadHistoryUserTurn(item)`: a turn-starting user message the user wrote.
pub fn is_thread_history_user_turn(item: &Value) -> bool {
    str_field(item, "type") == Some("user_message")
        && matches!(
            str_field(item, "inputIntent"),
            Some("turn_start" | "queued_turn")
        )
        && str_field(item, "createdBy") == Some("user")
}

/// `encodeThreadHistoryCursor({ snapshotSequence, sourceThreadId, sourceItemId, position,
/// inclusive })`: base64url of the JSON Node writes.
pub fn encode_thread_history_cursor(
    snapshot_sequence: i64,
    source_thread_id: &str,
    source_item_id: &str,
    position: i64,
    inclusive: bool,
) -> String {
    let mut payload = Map::new();
    payload.insert("v".into(), Value::from(1));
    payload.insert("seq".into(), Value::from(snapshot_sequence));
    payload.insert("st".into(), Value::String(source_thread_id.to_owned()));
    payload.insert("si".into(), Value::String(source_item_id.to_owned()));
    payload.insert("p".into(), Value::from(position));
    if inclusive {
        payload.insert("inclusive".into(), Value::Bool(true));
    }
    base64url(Value::Object(payload).to_string().as_bytes())
}

/// `Buffer.from(bytes).toString("base64url")`: no padding.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        let take = chunk.len() + 1;
        for index in 0..take {
            let sextet = (triple >> (18 - 6 * index)) & 0x3f;
            out.push(char::from(ALPHABET[sextet as usize]));
        }
    }
    out
}

/// `isInlineWorkOutput(payloadJson)`: whether a work row's output stays inline in history
/// (HTML renders, MCP app output, viewed images, messages sent to the user, and the tools named
/// after the first `"toolName":"`), as the projection writes `inline_work_output`. Matches the
/// case-insensitive, non-Unicode JavaScript regexes over UTF-16 code units.
pub fn is_inline_work_output(payload_json: &str) -> bool {
    let units: Vec<u16> = payload_json.encode_utf16().collect();
    const INLINE_WORK_OUTPUT: [&str; 4] = [
        "htmlRender",
        "t3McpApp",
        "\"viewedImagePath\"",
        "sentMessage",
    ];
    if INLINE_WORK_OUTPUT
        .iter()
        .any(|needle| find_units(&units, needle, 0).is_some())
    {
        return true;
    }
    let prefix = "\"toolName\":\"";
    let Some(start) = find_units(&units, prefix, 0) else {
        return false;
    };
    let rest = start + prefix.len();
    // `.` matches any one code unit under the `s` flag.
    const INLINE_TOOL_NAME: [&str; 5] = [
        "delegate.task\"",
        "send.to.user\"",
        "team.handoff\"",
        "team.silent\"",
        "team.queue\"",
    ];
    INLINE_TOOL_NAME
        .iter()
        .any(|pattern| find_units(&units, pattern, rest).is_some())
}

/// The first index at or after `from` where `pattern` (ASCII, `.` for any code unit) matches,
/// ignoring ASCII case.
fn find_units(units: &[u16], pattern: &str, from: usize) -> Option<usize> {
    let pattern = pattern.as_bytes();
    if units.len() < pattern.len() {
        return None;
    }
    (from..=units.len() - pattern.len()).find(|start| {
        pattern.iter().enumerate().all(|(offset, expected)| {
            let unit = units[start + offset];
            *expected == b'.'
                || u8::try_from(unit)
                    .is_ok_and(|byte| byte.is_ascii() && byte.eq_ignore_ascii_case(expected))
        })
    })
}

// ---------------------------------------------------------------------------------------------
// Windows

/// The `options` of `getThreadSnapshotWindow(threadId, options)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotWindowOptions {
    pub row_limit: u32,
    pub user_turn_limit: Option<u32>,
    pub defer_work: bool,
    pub anchor_item_id: Option<String>,
    pub anchor_thread_id: Option<String>,
    pub required_run_id: Option<String>,
    /// Takes [`ProjectionPayload::ByValue`](crate::projection_run_payloads::ProjectionPayload)
    /// rows. Not for an answer that must have Node's bytes.
    pub by_value: bool,
}

/// What `getThreadSnapshotWindow` gives.
#[derive(Debug, Clone, PartialEq)]
pub enum ThreadSnapshotWindowRead {
    Snapshot(ThreadSnapshotWindow),
    /// `ProjectionStoreThreadNotFoundError` for this thread id (missing or deleted).
    ThreadNotFound(String),
    /// `ProjectionStoreReadError` for this thread id.
    ReadError(String),
    /// A row or a case this port does not cover; let Node read it.
    HandBack,
}

/// `{ schemaVersion, snapshotSequence, projection }`, the projection encoded.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadSnapshotWindow {
    pub schema_version: i64,
    pub snapshot_sequence: i64,
    pub projection: Value,
}

impl ThreadSnapshotWindow {
    pub fn into_json(self) -> Value {
        let mut out = Map::new();
        out.insert("schemaVersion".into(), Value::from(self.schema_version));
        out.insert(
            "snapshotSequence".into(),
            Value::from(self.snapshot_sequence),
        );
        out.insert("projection".into(), self.projection);
        Value::Object(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HistoryAnchor {
    thread_id: String,
    item_id: String,
}

/// `ProjectionWindow`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ProjectionWindow {
    row_limit: i64,
    user_turn_limit: Option<i64>,
    defer_work: bool,
    anchor_item_id: Option<String>,
    required_run_id: Option<String>,
    suppress_local: bool,
    fork_created_at: Option<String>,
    history_anchor: Option<HistoryAnchor>,
    by_value: bool,
}

// ---------------------------------------------------------------------------------------------
// Named parameters

type Params = Vec<(&'static str, SqlValue)>;

fn text(value: Option<&str>) -> SqlValue {
    value.map_or(SqlValue::Null, |value| SqlValue::Text(value.to_owned()))
}

fn int(value: i64) -> SqlValue {
    SqlValue::Integer(value)
}

fn opt_int(value: Option<i64>) -> SqlValue {
    value.map_or(SqlValue::Null, SqlValue::Integer)
}

fn flag(value: bool) -> SqlValue {
    SqlValue::Integer(i64::from(value))
}

/// Runs `sql`, binding each `:name` it holds from `params`.
fn query<T>(
    connection: &Connection,
    sql: &str,
    params: &[(&str, SqlValue)],
    mut map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut stmt = connection.prepare(sql)?;
    for index in 1..=stmt.parameter_count() {
        let Some(name) = stmt.parameter_name(index).map(str::to_owned) else {
            return Err(rusqlite::Error::InvalidParameterCount(index, 0));
        };
        let key = name.trim_start_matches(':');
        let Some((_, value)) = params.iter().find(|(param, _)| *param == key) else {
            return Err(rusqlite::Error::InvalidParameterName(name));
        };
        stmt.raw_bind_parameter(index, value)?;
    }
    let mut rows = stmt.raw_query();
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(map(row)?);
    }
    Ok(out)
}

fn ids_json(ids: &[String]) -> SqlValue {
    SqlValue::Text(Value::from(ids.to_vec()).to_string())
}

// ---------------------------------------------------------------------------------------------
// retainedWindowRows

/// `retainedWindowRows(threadId, window)`: runs the anchor and tail queries, then gives the
/// `WITH ... retained` prefix (with `deferred_work`) and its parameters.
fn retained_window_rows(
    connection: &Connection,
    thread_id: &str,
    window: &ProjectionWindow,
) -> rusqlite::Result<(String, Params)> {
    let mut params: Params = vec![
        ("thread_id", text(Some(thread_id))),
        ("defer", flag(window.defer_work)),
        ("anchor", text(window.anchor_item_id.as_deref())),
        ("required_run", text(window.required_run_id.as_deref())),
        ("fork_created_at", text(window.fork_created_at.as_deref())),
        ("user_turn_limit", opt_int(window.user_turn_limit)),
        (
            "user_anchor_limit",
            int(window.user_turn_limit.unwrap_or(0) + 2),
        ),
        ("row_limit", int(window.row_limit)),
    ];
    let anchors = query(
        connection,
        &format!("{ELIGIBLE}{ANCHORS}"),
        &params,
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
    )?;
    let (boundary, latest) = anchors.first().copied().unwrap_or((0, None));
    let tail_rows = window
        .row_limit
        .max(i64::from(THREAD_HISTORY_TURN_SNAPSHOT_ROW_LIMIT));
    params.push(("boundary", int(boundary)));
    params.push(("latest", opt_int(latest)));
    params.push(("tail_rows", int(tail_rows)));
    // The row limit is a non-negative integer here, so Node always runs the tail query.
    let tail = if window.defer_work && latest.is_some() {
        query(
            connection,
            &format!("{ELIGIBLE}{TAIL_WORK_START}"),
            &params,
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
        )?
        .first()
        .copied()
    } else {
        None
    };
    let long_turn = tail.is_some_and(|(_, long_turn)| long_turn == Some(1));
    let work_start = boundary.max(tail.and_then(|(ordinal, _)| ordinal).unwrap_or(0));
    params.push(("work_start", int(work_start)));
    params.push(("has_latest", flag(latest.is_some())));
    params.push(("no_latest", flag(latest.is_none())));
    params.push(("long_turn", flag(long_turn)));
    Ok((format!("{ELIGIBLE}{RETAINED}"), params))
}

// ---------------------------------------------------------------------------------------------
// readCanonicalProjection with a window

/// One windowed turn item row: its payload and, on the first row of a folded group, the group.
struct WindowItemRow {
    payload_json: String,
    work_last_id: Option<String>,
    work_last_ordinal: Option<i64>,
    work_item_count: Option<i64>,
}

/// The fields of the items `cohortJson(field)` lists: every string value, in item order.
fn cohort(items: &[Value], field: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for item in items {
        match item.get(field) {
            None | Some(Value::Null) => {}
            Some(Value::String(value)) => out.push(value.clone()),
            // `String(value)` of anything else: the codecs only let ids through.
            Some(_) => return None,
        }
    }
    Some(out)
}

/// The item with `deferredWork` first, where the turn item schema puts it.
pub(crate) fn with_deferred_work(item: Value, deferred_work: Value) -> Value {
    let Value::Object(fields) = item else {
        return item;
    };
    let mut out = Map::new();
    out.insert("deferredWork".into(), deferred_work);
    for (key, value) in fields {
        if key != "deferredWork" {
            out.insert(key, value);
        }
    }
    Value::Object(out)
}

/// `readCanonicalProjection(threadId, window, fields)`, where `fields` is either every field or,
/// for a fork's source, `["runs", "attempts", "turnItems"]` (`source_fields_only`).
fn read_canonical_projection_window(
    connection: &Connection,
    thread_id: &str,
    window: &ProjectionWindow,
    source_fields_only: bool,
) -> rusqlite::Result<Canonical> {
    let thread_rows = payloads(connection, THREAD_SQL, thread_id)?;
    let Some(thread_row) = thread_rows.into_iter().next() else {
        return Ok(Canonical::NotFound);
    };

    let (retained, mut params) = retained_window_rows(connection, thread_id, window)?;
    let rows = query(
        connection,
        &format!("{retained}{WINDOW_TURN_ITEMS}"),
        &params,
        |row| {
            Ok(WindowItemRow {
                payload_json: row.get(0)?,
                work_last_id: row.get(1)?,
                work_last_ordinal: row.get(2)?,
                work_item_count: row.get(3)?,
            })
        },
    )?;
    // Node decodes the items before it reads anything else, so a rejected item fails here.
    let mut turn_items = Vec::with_capacity(rows.len());
    for row in rows {
        let item = match decode_turn_item_payload(&row.payload_json) {
            TurnItemPayload::Item(item) => item,
            TurnItemPayload::ByValue(item) if window.by_value => item,
            TurnItemPayload::Rejected => return Ok(Canonical::ReadError),
            TurnItemPayload::ByValue(_) | TurnItemPayload::HandBack => {
                return Ok(Canonical::HandBack);
            }
        };
        let item = match (row.work_last_id, row.work_item_count, row.work_last_ordinal) {
            (Some(last_id), Some(item_count), Some(last_ordinal)) => {
                let mut deferred = Map::new();
                deferred.insert(
                    "cursor".into(),
                    Value::String(encode_thread_history_cursor(
                        0,
                        thread_id,
                        &last_id,
                        last_ordinal,
                        true,
                    )),
                );
                deferred.insert("itemCount".into(), Value::from(item_count));
                deferred.insert("lastOrdinal".into(), Value::from(last_ordinal));
                with_deferred_work(item, Value::Object(deferred))
            }
            _ => item,
        };
        turn_items.push(item);
    }

    let cohort_of = |field: &str| cohort(&turn_items, field);
    let (
        Some(run_ids),
        Some(item_node_ids),
        Some(provider_thread_ids),
        Some(provider_turn_ids),
        Some(message_ids),
        Some(plan_ids),
        Some(checkpoint_ids),
        Some(handoff_ids),
    ) = (
        cohort_of("runId"),
        cohort_of("nodeId"),
        cohort_of("providerThreadId"),
        cohort_of("providerTurnId"),
        cohort_of("messageId"),
        cohort_of("planId"),
        cohort_of("checkpointId"),
        cohort_of("contextHandoffId"),
    )
    else {
        return Ok(Canonical::HandBack);
    };
    params.push(("cohort_run_ids", ids_json(&run_ids)));
    params.push(("cohort_item_node_ids", ids_json(&item_node_ids)));
    let node_ids = if source_fields_only {
        item_node_ids
    } else {
        query(connection, COHORT_NODE_IDS, &params, |row| row.get(0))?
    };
    params.push(("cohort_node_ids", ids_json(&node_ids)));
    params.push(("cohort_provider_thread_ids", ids_json(&provider_thread_ids)));
    params.push(("cohort_provider_turn_ids", ids_json(&provider_turn_ids)));
    params.push(("cohort_message_ids", ids_json(&message_ids)));
    params.push(("cohort_plan_ids", ids_json(&plan_ids)));
    params.push(("cohort_checkpoint_ids", ids_json(&checkpoint_ids)));
    params.push(("cohort_handoff_ids", ids_json(&handoff_ids)));

    // `latestTodoList`: the source fields still hold `runs`, so it is always read.
    let latest_todo = query(connection, LATEST_TODO_LIST, &params, |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?
    .into_iter()
    .next();
    let (todo_plan_id, todo_run_id, todo_provider_thread_id, todo_last_plan_id) =
        latest_todo.unwrap_or_default();
    params.push(("todo_plan_id", text(todo_plan_id.as_deref())));
    params.push(("todo_run_id", text(todo_run_id.as_deref())));
    params.push((
        "todo_provider_thread_id",
        text(todo_provider_thread_id.as_deref()),
    ));
    params.push(("todo_last_plan_id", text(todo_last_plan_id.as_deref())));

    let read = |sql: &str| -> rusqlite::Result<Vec<String>> {
        query(connection, sql, &params, |row| row.get(0))
    };
    let mut outcome = Outcome::new(window.by_value);
    let thread = decode_all(&mut outcome, vec![thread_row], decode_thread_row).pop();

    let presented_shell_run = if window.anchor_item_id.is_none() && window.required_run_id.is_none()
    {
        format!("OR run_id = {PRESENTED_SHELL_RUN}")
    } else {
        String::new()
    };
    let runs_sql = RUNS.replace("{presented_shell_run}", &presented_shell_run);
    let runs = decode_all(&mut outcome, read(&runs_sql)?, decode_run_payload);
    let attempts = decode_all(&mut outcome, read(ATTEMPTS)?, decode_run_attempt_payload);
    let mut records = OtherRecords::default();
    if !source_fields_only {
        let mut nodes = query(connection, NODES, &params, |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        nodes.sort_by_key(|(_, position)| *position);
        records.nodes = decode_all(
            &mut outcome,
            nodes.into_iter().map(|(payload, _)| payload).collect(),
            decode_node_payload,
        );
        records.subagents = decode_all(&mut outcome, read(SUBAGENTS)?, decode_subagent_payload);
        records.provider_sessions = decode_all(
            &mut outcome,
            read(PROVIDER_SESSIONS)?,
            decode_provider_session_payload,
        );
        records.provider_threads = decode_all(
            &mut outcome,
            read(PROVIDER_THREADS)?,
            decode_provider_thread_payload,
        );
        records.provider_turns = decode_all(
            &mut outcome,
            read(PROVIDER_TURNS)?,
            decode_provider_turn_payload,
        );
        records.runtime_requests = decode_all(
            &mut outcome,
            read(RUNTIME_REQUESTS)?,
            decode_runtime_request_payload,
        );
        records.messages = decode_all(&mut outcome, read(MESSAGES)?, decode_message_payload);
        records.plans = decode_all(&mut outcome, read(PLANS)?, decode_plan_payload);
        records.checkpoint_scopes = decode_all(
            &mut outcome,
            read(CHECKPOINT_SCOPES)?,
            decode_checkpoint_scope_payload,
        );
        records.checkpoints =
            decode_all(&mut outcome, read(CHECKPOINTS)?, decode_checkpoint_payload);
        records.context_handoffs = decode_all(
            &mut outcome,
            read(CONTEXT_HANDOFFS)?,
            decode_context_handoff_payload,
        );
        records.context_transfers = decode_all(
            &mut outcome,
            read(CONTEXT_TRANSFERS)?,
            decode_context_transfer_payload,
        );
    }

    if outcome.rejected {
        return Ok(Canonical::ReadError);
    }
    let Some(thread) = thread else {
        return Ok(Canonical::HandBack);
    };
    if outcome.handed_back {
        return Ok(Canonical::HandBack);
    }
    let Some(messages) = sort_messages_by_turn_item_order(records.messages, &turn_items) else {
        return Ok(Canonical::HandBack);
    };
    Ok(Canonical::Found(Box::new(CanonicalProjection {
        thread,
        runs,
        attempts,
        nodes: records.nodes,
        subagents: records.subagents,
        provider_sessions: records.provider_sessions,
        provider_threads: records.provider_threads,
        provider_turns: records.provider_turns,
        runtime_requests: records.runtime_requests,
        messages,
        plans: records.plans,
        turn_items,
        checkpoint_scopes: records.checkpoint_scopes,
        checkpoints: records.checkpoints,
        context_handoffs: records.context_handoffs,
        context_transfers: records.context_transfers,
    })))
}

/// The records a fork's source read leaves empty.
#[derive(Default)]
struct OtherRecords {
    nodes: Vec<Value>,
    subagents: Vec<Value>,
    provider_sessions: Vec<Value>,
    provider_threads: Vec<Value>,
    provider_turns: Vec<Value>,
    runtime_requests: Vec<Value>,
    messages: Vec<Value>,
    plans: Vec<Value>,
    checkpoint_scopes: Vec<Value>,
    checkpoints: Vec<Value>,
    context_handoffs: Vec<Value>,
    context_transfers: Vec<Value>,
}

// ---------------------------------------------------------------------------------------------
// readProjection with a window

fn found(projection: CanonicalProjection, visible: Vec<Value>) -> Projected {
    Projected::Found(Box::new(ReadProjection {
        projection,
        visible,
    }))
}

fn local_only(projection: CanonicalProjection) -> Projected {
    let visible = local_visible_turn_items(&projection);
    found(projection, visible)
}

/// `readProjection(threadId, seenThreadIds, window)`.
fn read_projection_window(
    connection: &Connection,
    thread_id: &str,
    seen_thread_ids: &[String],
    window: &ProjectionWindow,
) -> rusqlite::Result<Projected> {
    let foreign_anchor = window
        .history_anchor
        .as_ref()
        .is_some_and(|anchor| anchor.thread_id != thread_id);
    let local_window = if window.suppress_local || foreign_anchor {
        ProjectionWindow {
            row_limit: 0,
            anchor_item_id: None,
            ..window.clone()
        }
    } else {
        window.clone()
    };
    let projection = match read_canonical_projection_window(
        connection,
        thread_id,
        &local_window,
        !seen_thread_ids.is_empty(),
    )? {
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
        None => return Ok(local_only(projection)),
        Some((Some(source_thread_id), Some(source_run_id))) => (source_thread_id, source_run_id),
        // The thread codec only lets a run fork through with both ids.
        Some(_) => return Ok(Projected::HandBack),
    };
    if seen_thread_ids.contains(&source_thread_id) {
        return Ok(local_only(projection));
    }

    // Page unanchored local segments fully before inherited turns affect the boundary.
    if window.user_turn_limit.is_some()
        && local_window.row_limit > 0
        && i64::try_from(projection.turn_items.len()).unwrap_or(i64::MAX) >= local_window.row_limit
        && !projection
            .turn_items
            .iter()
            .any(is_thread_history_user_turn)
    {
        return Ok(local_only(projection));
    }

    let Some(fork_created_at) = str_field(&projection.thread, "createdAt").map(str::to_owned)
    else {
        return Ok(Projected::HandBack);
    };
    let history_anchor = window.history_anchor.as_ref();
    let anchor_belongs_to_source =
        history_anchor.is_some_and(|anchor| anchor.thread_id == source_thread_id);
    let anchor = query(
        connection,
        SOURCE_WINDOW_ANCHOR,
        &[
            ("source_thread_id", text(Some(&source_thread_id))),
            ("source_run_id", text(Some(&source_run_id))),
            ("anchor_in_source", flag(anchor_belongs_to_source)),
            (
                "history_anchor_item",
                text(history_anchor.map(|anchor| anchor.item_id.as_str())),
            ),
        ],
        |row| row.get::<_, String>(0),
    )?
    .into_iter()
    .next();
    let anchor_is_in_descendant = history_anchor.is_some_and(|anchor| {
        anchor.thread_id != thread_id && anchor.thread_id != source_thread_id
    });
    let suppress_local = anchor.is_none() || anchor_is_in_descendant;
    let source_window = ProjectionWindow {
        row_limit: window.row_limit,
        user_turn_limit: window.user_turn_limit,
        defer_work: window.defer_work,
        anchor_item_id: if suppress_local { None } else { anchor },
        required_run_id: Some(source_run_id.clone()),
        suppress_local,
        fork_created_at: Some(fork_created_at),
        history_anchor: history_anchor
            .filter(|anchor| anchor.thread_id != thread_id)
            .cloned(),
        by_value: window.by_value,
    };

    // Filled local pages need only the inherited count for cursor positions.
    if let Some(user_turn_limit) = window.user_turn_limit
        && window.history_anchor.is_none()
        && seen_thread_ids.is_empty()
        && i64::try_from(
            active_local_turn_items(&projection)
                .iter()
                .filter(|row| row.get("item").is_some_and(is_thread_history_user_turn))
                .count(),
        )
        .unwrap_or(i64::MAX)
            >= user_turn_limit.max(i64::from(THREAD_HISTORY_MAX_USER_TURNS))
    {
        let counting = ProjectionWindow {
            row_limit: if source_window.suppress_local {
                0
            } else {
                source_window.row_limit
            },
            ..source_window.clone()
        };
        let (retained, mut params) =
            retained_window_rows(connection, &source_thread_id, &counting)?;
        params.push(("source_run_id", text(Some(&source_run_id))));
        let counted = query(
            connection,
            &format!("{retained}{INHERITED_ROW_COUNT}"),
            &params,
            |row| row.get::<_, Option<i64>>(0),
        )?;
        if let Some(Some(inherited_row_count)) = counted.first().copied() {
            let Ok(inherited_row_count) = usize::try_from(inherited_row_count) else {
                return Ok(Projected::HandBack);
            };
            let Some(visible) = build_visible_turn_items_after_inherited(
                &projection,
                &source_thread_id,
                &source_run_id,
                inherited_row_count,
            ) else {
                return Ok(Projected::HandBack);
            };
            return Ok(found(projection, visible));
        }
    }

    let mut seen = seen_thread_ids.to_vec();
    seen.push(thread_id.to_owned());
    let source = match read_projection_window(connection, &source_thread_id, &seen, &source_window)?
    {
        Projected::Found(source) => source,
        other => return Ok(other),
    };
    let Some(visible) =
        build_visible_turn_items(&projection, &source, &source_thread_id, &source_run_id)
    else {
        return Ok(Projected::HandBack);
    };
    Ok(found(projection, visible))
}

// ---------------------------------------------------------------------------------------------
// getThreadSnapshotWindow

/// `getThreadSnapshotWindow(threadId, options)`.
pub fn get_thread_snapshot_window(
    connection: &Connection,
    thread_id: &str,
    options: &SnapshotWindowOptions,
) -> rusqlite::Result<ThreadSnapshotWindowRead> {
    let history_anchor = match &options.anchor_item_id {
        None => None,
        Some(item_id) => {
            let anchor_thread_id = match &options.anchor_thread_id {
                Some(anchor_thread_id) => anchor_thread_id.clone(),
                None => query(
                    connection,
                    ANCHOR_THREAD,
                    &[("anchor", text(Some(item_id)))],
                    |row| row.get::<_, String>(0),
                )?
                .into_iter()
                .next()
                .unwrap_or_else(|| thread_id.to_owned()),
            };
            Some(HistoryAnchor {
                thread_id: anchor_thread_id,
                item_id: item_id.clone(),
            })
        }
    };
    let window = ProjectionWindow {
        row_limit: i64::from(options.row_limit),
        user_turn_limit: options.user_turn_limit.map(i64::from),
        defer_work: options.defer_work,
        anchor_item_id: history_anchor
            .as_ref()
            .filter(|anchor| anchor.thread_id == thread_id)
            .map(|anchor| anchor.item_id.clone()),
        required_run_id: options.required_run_id.clone(),
        suppress_local: false,
        fork_created_at: None,
        history_anchor,
        by_value: options.by_value,
    };
    let read = match read_projection_window(connection, thread_id, &[], &window)? {
        Projected::Found(read) => *read,
        Projected::NotFound(id) => return Ok(ThreadSnapshotWindowRead::ThreadNotFound(id)),
        Projected::ReadError(id) => return Ok(ThreadSnapshotWindowRead::ReadError(id)),
        Projected::HandBack => return Ok(ThreadSnapshotWindowRead::HandBack),
    };
    let ReadProjection {
        mut projection,
        visible,
    } = read;
    if !is_null_or_missing(&projection.thread, "deletedAt") {
        return Ok(ThreadSnapshotWindowRead::ThreadNotFound(thread_id.into()));
    }

    // Pending requests outlive their turn's window; clients read their prompt from the card.
    let mut pending_cards = Vec::new();
    for payload in query(
        connection,
        PENDING_CARDS,
        &[("thread_id", text(Some(thread_id)))],
        |row| row.get::<_, String>(0),
    )? {
        match decode_turn_item_payload(&payload) {
            TurnItemPayload::Item(item) => pending_cards.push(item),
            TurnItemPayload::ByValue(item) if options.by_value => pending_cards.push(item),
            TurnItemPayload::Rejected => {
                return Ok(ThreadSnapshotWindowRead::ReadError(thread_id.into()));
            }
            TurnItemPayload::ByValue(_) | TurnItemPayload::HandBack => {
                return Ok(ThreadSnapshotWindowRead::HandBack);
            }
        }
    }
    let retained_ids: Vec<&str> = projection
        .turn_items
        .iter()
        .filter_map(|item| str_field(item, "id"))
        .collect();
    let pending_cards: Vec<Value> = pending_cards
        .into_iter()
        .filter(|item| !str_field(item, "id").is_some_and(|id| retained_ids.contains(&id)))
        .collect();
    if !pending_cards.is_empty() {
        let mut items = std::mem::take(&mut projection.turn_items);
        items.extend(pending_cards);
        let Some(sorted) = sort_by_ordinal_then_id(items) else {
            return Ok(ThreadSnapshotWindowRead::HandBack);
        };
        projection.turn_items = sorted;
    }

    let sequence = query(
        connection,
        SNAPSHOT_SEQUENCE,
        &[("thread_id", text(Some(thread_id)))],
        |row| row.get::<_, Option<i64>>(0),
    )?;
    Ok(ThreadSnapshotWindowRead::Snapshot(ThreadSnapshotWindow {
        schema_version: ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION,
        snapshot_sequence: sequence.first().copied().flatten().unwrap_or(0),
        projection: projection.into_json(visible),
    }))
}

/// `toSorted((left, right) => left.ordinal - right.ordinal || left.id.localeCompare(right.id))`.
/// `None` when two ids outside ASCII meet, where the ICU order is not ported.
fn sort_by_ordinal_then_id(mut items: Vec<Value>) -> Option<Vec<Value>> {
    let mut unported = false;
    items.sort_by(|left, right| {
        let by_ordinal = number_field(left, "ordinal")
            .partial_cmp(&number_field(right, "ordinal"))
            .unwrap_or(Ordering::Equal);
        by_ordinal.then_with(|| {
            let left = str_field(left, "id").unwrap_or_default();
            let right = str_field(right, "id").unwrap_or_default();
            if !left.is_ascii() || !right.is_ascii() {
                unported = true;
            }
            locale_compare(left, right)
        })
    });
    (!unported).then_some(items)
}

// ---------------------------------------------------------------------------------------------
// SQL, as `ProjectionStore.ts` writes it. `:name` marks each value Node interpolates.

/// `presentedShellRunId(threadId)`: the newest run not held or outlived before it started.
const PRESENTED_SHELL_RUN: &str = r#"(
  SELECT candidate.run_id
  FROM orchestration_v2_projection_runs candidate
  WHERE candidate.thread_id = :thread_id
    AND NOT (
      candidate.status = 'queued'
      AND json_extract(candidate.payload_json, '$.queueHeld') IS 1
    )
    AND NOT (
      candidate.status = 'cancelled'
      AND json_extract(candidate.payload_json, '$.startedAt') IS NULL
      AND candidate.completed_at IS NOT NULL
      AND EXISTS (
        SELECT 1 FROM orchestration_v2_projection_runs earlier
        WHERE earlier.thread_id = candidate.thread_id
          AND earlier.ordinal < candidate.ordinal
          AND earlier.status <> 'queued'
          AND NOT (
            earlier.status <> 'failed'
            AND EXISTS (
              SELECT 1 FROM orchestration_v2_projection_messages prompt
              WHERE prompt.message_id = json_extract(earlier.payload_json, '$.userMessageId')
                AND (
                  prompt.role = 'user'
                  AND lower(trim(json_extract(prompt.payload_json, '$.text'),
                    char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
                      8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
                  )) = '/compact'
                  AND coalesce(json_array_length(prompt.payload_json, '$.attachments'), 0) = 0
                  AND (
                    json_extract(prompt.payload_json, '$.idleCompaction') IS NOT NULL
                    OR (
                      json_extract(prompt.payload_json, '$.createdBy') = 'agent'
                      AND json_extract(prompt.payload_json, '$.creationSource') = 'server'
                    )
                  )
                )
            ) AND NOT EXISTS (
              SELECT 1 FROM orchestration_v2_projection_turn_items compaction
              WHERE compaction.thread_id = earlier.thread_id AND compaction.run_id = earlier.run_id
                AND compaction.type = 'compaction'
                AND compaction.status = 'failed'
            )
          )
          AND (
            earlier.completed_at IS NULL
            OR julianday(earlier.completed_at) >= julianday(candidate.completed_at)
          )
      )
    )
    AND NOT (
      candidate.status <> 'failed'
      AND EXISTS (
        SELECT 1 FROM orchestration_v2_projection_messages prompt
        WHERE prompt.message_id = json_extract(candidate.payload_json, '$.userMessageId')
          AND (
            prompt.role = 'user'
            AND lower(trim(json_extract(prompt.payload_json, '$.text'),
              char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
                8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
            )) = '/compact'
            AND coalesce(json_array_length(prompt.payload_json, '$.attachments'), 0) = 0
            AND (
              json_extract(prompt.payload_json, '$.idleCompaction') IS NOT NULL
              OR (
                json_extract(prompt.payload_json, '$.createdBy') = 'agent'
                AND json_extract(prompt.payload_json, '$.creationSource') = 'server'
              )
            )
          )
      ) AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_turn_items compaction
        WHERE compaction.thread_id = candidate.thread_id AND compaction.run_id = candidate.run_id
          AND compaction.type = 'compaction'
          AND compaction.status = 'failed'
      )
    )
  ORDER BY candidate.ordinal DESC, candidate.run_id DESC
  LIMIT 1
)"#;

const ELIGIBLE: &str = r#"
WITH eligible AS NOT MATERIALIZED (
  SELECT item.rowid AS item_rowid, item.payload_json, item.ordinal, item.turn_item_id,
    item.run_id, item.node_id, item.type, item.status, item.inline_work_output,
    run.status AS run_status,
    attempt.attempt_id, attempt.status AS attempt_status
  FROM orchestration_v2_projection_turn_items AS item
  LEFT JOIN orchestration_v2_projection_runs AS run
    ON run.run_id = item.run_id
  LEFT JOIN orchestration_v2_projection_nodes AS node
    ON :defer = 1 AND node.node_id = item.node_id
  LEFT JOIN orchestration_v2_projection_run_attempts AS attempt
    ON :defer = 1 AND attempt.attempt_id = (
      SELECT attempt_id FROM orchestration_v2_projection_run_attempts
      WHERE run_id = item.run_id AND root_node_id = COALESCE(node.root_node_id, item.node_id)
      ORDER BY attempt_ordinal DESC LIMIT 1
    )
  WHERE item.thread_id = :thread_id
    AND item.ordinal <= COALESCE(
      (
        SELECT ordinal
        FROM orchestration_v2_projection_turn_items
        WHERE thread_id = :thread_id
          AND turn_item_id = :anchor
        LIMIT 1
      ),
      9223372036854775807
    )
    -- The fork cutoff below filters rewound runs; undelivered queued input stays hidden.
    AND (
      :required_run IS NOT NULL
      OR run.status IS NULL
      OR run.status <> 'rolled_back'
    )
    AND NOT (
      item.type = 'user_message'
      AND (
        COALESCE(run.status IN ('queued', 'cancelled'), 0)
        OR (
          run.status = 'rolled_back'
          AND EXISTS (
            SELECT 1
            FROM orchestration_v2_projection_run_attempts AS attempt
            WHERE attempt.run_id = run.run_id
              AND attempt.status = 'cancelled'
          )
        )
      )
      AND json_extract(item.payload_json, '$.inputIntent') = 'queued_turn'
      AND (run.status = 'queued' OR json_extract(run.payload_json, '$.startedAt') IS NULL)
    )
    AND (
      :required_run IS NULL
      OR (
        item.run_id IS NULL
        AND EXISTS (
          SELECT 1
          FROM orchestration_v2_projection_threads AS source_thread
          WHERE source_thread.thread_id = item.thread_id
            AND json_extract(source_thread.payload_json, '$.historyOrigin') = 'v1_import'
        )
      )
      OR (
        run.ordinal <= (
          SELECT required_run.ordinal
          FROM orchestration_v2_projection_runs AS required_run
          WHERE required_run.thread_id = item.thread_id
            AND required_run.run_id = :required_run
          LIMIT 1
        )
        AND NOT COALESCE(
          run.status = 'rolled_back'
            AND julianday(run.completed_at) < julianday(:fork_created_at),
          0
        )
      )
    )
    AND NOT (
      item.type = 'run_interrupt_result'
      AND EXISTS (
        SELECT 1
        FROM orchestration_v2_projection_run_attempts AS attempt
        WHERE attempt.run_id = item.run_id
          AND attempt.root_node_id = item.node_id
          AND attempt.status = 'superseded'
      )
      AND NOT EXISTS (
        SELECT 1
        FROM orchestration_v2_projection_turn_items AS request
        WHERE request.thread_id = item.thread_id
          AND request.run_id = item.run_id
          AND request.type = 'run_interrupt_request'
      )
    )
)
"#;

const ANCHORS: &str = r#"
, run_starts AS (
  -- A wake (PR watch, task completion) starts its run with a
  -- notification instead of a user message. Read the first
  -- input of each run, newest run first, and add the
  -- notifications to the user-message turn starts. A run
  -- without an eligible first input (queued, rolled back) is
  -- skipped, so it cannot hide older turns. CROSS JOIN keeps
  -- the runs as the outer loop, and each probe reads only the
  -- first rows of a run.
  SELECT start.ordinal, start.type
  FROM orchestration_v2_projection_runs AS recent_run
  CROSS JOIN eligible AS start ON start.item_rowid = (
    SELECT first_input.rowid
    FROM orchestration_v2_projection_turn_items AS first_input
    WHERE first_input.run_id = recent_run.run_id
      AND first_input.type IN ('user_message', 'notification')
    ORDER BY first_input.ordinal
    LIMIT 1
  )
  WHERE recent_run.thread_id = :thread_id
    AND recent_run.ordinal <= COALESCE(
      (
        SELECT anchor_run.ordinal
        FROM orchestration_v2_projection_turn_items AS anchor_item
        JOIN orchestration_v2_projection_runs AS anchor_run
          ON anchor_run.run_id = anchor_item.run_id
        WHERE anchor_item.thread_id = :thread_id
          AND anchor_item.turn_item_id = :anchor
        LIMIT 1
      ),
      9223372036854775807
    )
    AND :user_turn_limit IS NOT NULL
  ORDER BY recent_run.ordinal DESC
  LIMIT 152
), turn_anchors AS (
  SELECT ordinal, payload_json
  FROM (
    SELECT ordinal, payload_json
    FROM eligible
    WHERE type = 'user_message'
      AND json_extract(payload_json, '$.inputIntent') IN ('turn_start', 'queued_turn')
      AND :user_turn_limit IS NOT NULL
    ORDER BY ordinal DESC
    LIMIT 152
  )
  UNION ALL
  SELECT ordinal, NULL FROM run_starts WHERE type = 'notification'
  ORDER BY ordinal DESC
  LIMIT 152
), user_anchors AS (
  SELECT ordinal
  FROM turn_anchors
  WHERE json_extract(payload_json, '$.createdBy') = 'user'
  ORDER BY ordinal DESC
  LIMIT :user_anchor_limit
), boundary AS (
  SELECT CASE
    WHEN COUNT(*) >= :user_anchor_limit THEN MIN(ordinal)
    WHEN (SELECT COUNT(*) FROM turn_anchors) >= 152
      THEN (SELECT MIN(ordinal) FROM turn_anchors)
    ELSE 0
  END AS ordinal
  FROM user_anchors
)
SELECT ordinal, (SELECT MAX(ordinal) FROM user_anchors) AS latest FROM boundary
"#;

const TAIL_WORK_START: &str = r#"
, live_run AS (
  -- The oldest live run is the one at work; queued runs follow it.
  SELECT live.run_id FROM orchestration_v2_projection_runs AS live
  WHERE live.thread_id = :thread_id
    AND live.status IN ('queued','preparing','starting','running','waiting')
    AND :required_run IS NULL
    AND NOT EXISTS (
      SELECT 1 FROM orchestration_v2_projection_run_attempts
      WHERE run_id = live.run_id AND status = 'superseded'
    )
  ORDER BY +live.ordinal ASC LIMIT 1
), visible_tail AS (
  SELECT ordinal FROM (
    SELECT ordinal FROM eligible
    WHERE ordinal >= :boundary
      AND type NOT IN ('command_execution', 'reasoning', 'file_change', 'file_search', 'web_search', 'dynamic_tool')
    ORDER BY ordinal DESC
    LIMIT :tail_rows
  )
  UNION
  SELECT ordinal FROM (
    SELECT live_item.ordinal
    FROM orchestration_v2_projection_turn_items AS live_item
    -- The unary plus keeps this on the run index, whose ordinal order ends
    -- the walk at the limit.
    WHERE live_item.run_id = (SELECT run_id FROM live_run)
      AND +live_item.thread_id = :thread_id
      AND live_item.ordinal >= :boundary
      AND live_item.ordinal <= COALESCE(
        (
          SELECT ordinal FROM orchestration_v2_projection_turn_items
          WHERE thread_id = :thread_id
            AND turn_item_id = :anchor
          LIMIT 1
        ),
        9223372036854775807
      )
    ORDER BY live_item.ordinal DESC
    LIMIT :tail_rows
  )
  ORDER BY ordinal DESC
  LIMIT :tail_rows
), turn AS (
  SELECT (
    SELECT COUNT(*) FROM visible_tail WHERE ordinal >= :latest
  ) > 500 AS long_turn
), tail AS (
  SELECT visible_tail.ordinal FROM visible_tail
  ORDER BY visible_tail.ordinal DESC
  LIMIT 1 OFFSET (
    SELECT MAX(CASE WHEN long_turn THEN :row_limit ELSE :tail_rows END, 1) - 1
    FROM turn
  )
), tail_runs AS (
  SELECT DISTINCT item.run_id
  FROM tail CROSS JOIN eligible AS item
  WHERE item.ordinal >= tail.ordinal AND item.run_id IS NOT NULL
)
SELECT MIN(MIN(CASE
  -- Only a completed run or a superseded attempt folds work, and folding is
  -- what needs the whole segment. Any other run keeps every row.
  WHEN (
    SELECT status FROM orchestration_v2_projection_runs
    WHERE run_id = tail_runs.run_id
  ) IS NOT 'completed' AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_run_attempts
    WHERE run_id = tail_runs.run_id AND status = 'superseded'
  ) THEN tail.ordinal
  ELSE COALESCE(
    (
      SELECT start.ordinal FROM eligible AS start
      WHERE start.run_id = tail_runs.run_id AND start.type = 'user_message'
        AND start.ordinal <= tail.ordinal
      ORDER BY start.ordinal DESC LIMIT 1
    ),
    (
      SELECT MIN(first.ordinal) FROM orchestration_v2_projection_turn_items AS first
      WHERE first.thread_id = :thread_id AND first.run_id = tail_runs.run_id
    ),
    tail.ordinal
  )
END, tail.ordinal)) AS ordinal, (SELECT long_turn FROM turn) AS long_turn
FROM tail LEFT JOIN tail_runs
"#;

const RETAINED: &str = r#"
, blocked_runs AS MATERIALIZED (
  SELECT DISTINCT run_id FROM orchestration_v2_projection_turn_items
  WHERE thread_id = :thread_id AND run_id IS NOT NULL
    AND :defer = 1
    -- Only a run that can fold asks whether it is blocked. A live run cannot,
    -- and this check would read every row it ever wrote.
    AND run_id IN (
      SELECT run_id FROM eligible
      WHERE ordinal >= :work_start AND run_id IS NOT NULL
        AND (run_status = 'completed' OR attempt_status = 'superseded')
    )
    AND (type IN ('run_interrupt_request', 'run_interrupt_result')
      OR (type = 'error' AND status = 'failed' AND parent_item_id IS NULL))
), work_segments AS (
  SELECT item_rowid, ordinal, turn_item_id, run_id, type, attempt_id,
    MAX(CASE WHEN type = 'user_message' THEN ordinal ELSE 0 END)
      OVER (PARTITION BY run_id ORDER BY ordinal) AS segment,
    CASE WHEN status = 'completed' AND (run_status = 'completed' OR attempt_status = 'superseded')
      AND type IN ('command_execution', 'reasoning', 'file_change', 'file_search', 'web_search', 'dynamic_tool')
      AND inline_work_output = 0
      AND run_id NOT IN (SELECT run_id FROM blocked_runs)
      THEN 1 ELSE 0 END AS can_defer
  FROM eligible AS item
  WHERE :defer = 1
    AND :has_latest = 1
    AND ordinal >= :work_start
), deferred_work AS (
  SELECT run_id, segment, attempt_id, MIN(ordinal) AS first_ordinal,
    MAX(ordinal) AS last_ordinal, COUNT(*) AS item_count
  FROM work_segments WHERE can_defer = 1
  GROUP BY run_id, segment, attempt_id HAVING COUNT(*) > 150
), window_items AS NOT MATERIALIZED (
  SELECT item_rowid, ordinal, turn_item_id, run_id, type
  FROM eligible WHERE :defer = 0
    OR :no_latest = 1
  UNION ALL
  SELECT item.item_rowid, item.ordinal, item.turn_item_id, item.run_id, item.type
  FROM work_segments item LEFT JOIN deferred_work deferred
    ON deferred.run_id = item.run_id AND deferred.segment = item.segment
    AND deferred.attempt_id IS item.attempt_id
  WHERE item.can_defer = 0 OR deferred.run_id IS NULL OR item.ordinal = deferred.first_ordinal
), latest_user_turn AS (
  -- Mirrors selectOlderTimelinePage: whole turns while the
  -- newest user turn fits the turn row budget, otherwise the
  -- window pages from inside that turn with the row limit.
  SELECT COUNT(*) AS row_count
  FROM (
    SELECT 1
    FROM window_items
    WHERE ordinal >= :latest
    LIMIT 501
  )
), selected AS (
  -- Choose and sort rows by ID, then fetch payloads in that
  -- order. A turn window can hold megabytes of tool output, and
  -- carrying it through the union and sort cost about a second.
  SELECT item_rowid, ordinal, turn_item_id, run_id, type
  FROM window_items
  WHERE ordinal >= :boundary
  ORDER BY ordinal DESC, turn_item_id DESC
  -- Every LIMIT here and in latest_user_turn must stay <= tailRows, or rows below workStart go missing.
  LIMIT CASE
    WHEN :row_limit = 0 THEN 0
    WHEN :long_turn = 1 THEN :row_limit
    WHEN (SELECT row_count FROM latest_user_turn)
      BETWEEN 1 AND 500
      THEN 502
    ELSE :row_limit
  END
), retained AS MATERIALIZED (
  SELECT item_rowid, ordinal, turn_item_id FROM selected
  UNION
  SELECT request.rowid AS item_rowid, request.ordinal, request.turn_item_id
  FROM orchestration_v2_projection_turn_items AS request
  WHERE request.run_id IN (
      SELECT run_id FROM selected
      WHERE type = 'run_interrupt_result' AND run_id IS NOT NULL
    )
    AND request.type = 'run_interrupt_request'
  UNION
  SELECT latest.item_rowid, latest.ordinal, latest.turn_item_id
  FROM (
    SELECT rowid AS item_rowid, ordinal, turn_item_id
    FROM orchestration_v2_projection_turn_items
    WHERE thread_id = :thread_id
      AND :anchor IS NULL
      AND :required_run IS NULL
    ORDER BY ordinal DESC, turn_item_id DESC
    LIMIT 1
  ) AS latest
  ORDER BY ordinal ASC, turn_item_id ASC
)
"#;

const WINDOW_TURN_ITEMS: &str = r#"
SELECT item.payload_json, tail.turn_item_id AS work_last_id,
  deferred.last_ordinal AS work_last_ordinal, deferred.item_count AS work_item_count
FROM retained
CROSS JOIN orchestration_v2_projection_turn_items AS item
  ON item.rowid = retained.item_rowid
LEFT JOIN deferred_work deferred ON deferred.run_id = item.run_id
  AND deferred.first_ordinal = item.ordinal
LEFT JOIN orchestration_v2_projection_turn_items tail
  ON tail.turn_item_id = (
    SELECT turn_item_id FROM orchestration_v2_projection_turn_items
    WHERE thread_id = item.thread_id AND ordinal = deferred.last_ordinal
    ORDER BY turn_item_id DESC LIMIT 1
  )
ORDER BY retained.ordinal ASC, retained.turn_item_id ASC
"#;

const COHORT_NODE_IDS: &str = r#"
      WITH RECURSIVE retained(node_id) AS (
        SELECT value FROM json_each(:cohort_item_node_ids)
        UNION
        SELECT node_id FROM orchestration_v2_projection_nodes AS live
          INDEXED BY orchestration_v2_projection_nodes_live_idx
        WHERE thread_id = :thread_id AND status IN ('pending','starting','running','waiting')
          AND NOT (
live.kind = 'todo_list' AND live.run_id IS NOT NULL AND NOT EXISTS (
  SELECT 1 FROM orchestration_v2_projection_runs AS todo_run
    INDEXED BY orchestration_v2_projection_runs_run_status_idx
  WHERE todo_run.run_id = live.run_id
    AND todo_run.status IN ('queued','preparing','starting','running','waiting')
))
        UNION
        SELECT root_node_id FROM orchestration_v2_projection_run_attempts
        WHERE thread_id = :thread_id AND (
          status IN ('pending','starting','running','waiting')
          OR run_id IN (SELECT value FROM json_each(:cohort_run_ids))
          OR run_id = :required_run)
        UNION
        SELECT json_extract(payload_json, '$.rootNodeId') FROM orchestration_v2_projection_runs
        WHERE thread_id = :thread_id AND (
          status IN ('queued','preparing','starting','running','waiting')
          OR run_id IN (SELECT value FROM json_each(:cohort_run_ids))
          OR run_id = :required_run)
        UNION
        SELECT node_id FROM orchestration_v2_projection_runtime_requests
        WHERE thread_id = :thread_id AND status IN ('pending','waiting')
        UNION
        SELECT parent_node_id FROM orchestration_v2_projection_subagents
        WHERE thread_id = :thread_id AND status IN ('pending','starting','running','waiting')
        UNION
        SELECT node_id FROM orchestration_v2_projection_provider_turns
        WHERE thread_id = :thread_id AND status IN ('starting','running','waiting')
        UNION
        SELECT parent.parent_node_id FROM orchestration_v2_projection_nodes AS parent
        INNER JOIN retained ON parent.node_id = retained.node_id
        WHERE parent.thread_id = :thread_id AND parent.parent_node_id IS NOT NULL
      )
      -- Sort IDs before fetching bodies, so large payloads never enter
      -- SQLite's temporary sort. The node read restores this order by key.
      SELECT retained.node_id
      FROM retained
      LEFT JOIN orchestration_v2_projection_nodes AS node
        ON node.node_id = retained.node_id AND node.thread_id = :thread_id
      WHERE retained.node_id IS NOT NULL
      ORDER BY COALESCE(node.started_at, ''), retained.node_id ASC
"#;

const LATEST_TODO_LIST: &str = r#"
WITH latest_owner AS MATERIALIZED (
  SELECT plan.plan_id, owner.run_id, owner.provider_thread_id
  FROM orchestration_v2_projection_plans AS plan
  INNER JOIN orchestration_v2_projection_runs AS owner
    ON owner.thread_id = plan.thread_id AND owner.run_id = plan.run_id
  WHERE plan.thread_id = :thread_id
    AND plan.kind = 'todo_list' AND plan.status <> 'superseded'
  ORDER BY owner.ordinal DESC, plan.plan_id DESC
  LIMIT 1
)
SELECT COALESCE(CASE WHEN EXISTS (
  SELECT 1 FROM orchestration_v2_projection_plans
  WHERE thread_id = :thread_id AND run_id = owner.run_id
    AND kind = 'todo_list' AND status <> 'superseded'
    AND plan_id <> owner.plan_id
) THEN (
  -- Plan UUIDs cannot order replacements within a run.
  SELECT plan.plan_id
  FROM orchestration_v2_projection_turn_items AS item
  CROSS JOIN orchestration_v2_projection_plans AS plan
    ON plan.plan_id = json_extract(item.payload_json, '$.planId')
  WHERE item.run_id = owner.run_id AND item.thread_id = :thread_id
    AND item.type = 'todo_list'
    AND plan.run_id = owner.run_id AND plan.thread_id = :thread_id
    AND plan.kind = 'todo_list' AND plan.status <> 'superseded'
  ORDER BY item.ordinal DESC
  LIMIT 1
) END, owner.plan_id) AS plan_id, owner.run_id, owner.provider_thread_id,
(
  SELECT MAX(plan_id) FROM orchestration_v2_projection_plans
  WHERE thread_id = :thread_id AND run_id = owner.run_id
) AS last_plan_id
FROM latest_owner AS owner
"#;

const RUNS: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_runs
WHERE thread_id = :thread_id
  AND (status IN ('queued','preparing','starting','running','waiting')
    OR run_id IN (SELECT value FROM json_each(:cohort_run_ids))
    OR run_id = :required_run
    {presented_shell_run}
    -- Queued or cancelled turns must not hide the latest actual session.
    OR run_id = :todo_run_id
    OR run_id = (
      SELECT run_id FROM orchestration_v2_projection_runs
      WHERE thread_id = :thread_id
        AND provider_thread_id IS NOT NULL
        AND json_extract(payload_json, '$.startedAt') IS NOT NULL
        AND :todo_plan_id IS NOT NULL
      ORDER BY ordinal DESC
      LIMIT 1
    ))
ORDER BY ordinal ASC
"#;

const ATTEMPTS: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_run_attempts
WHERE thread_id = :thread_id
  AND (status IN ('pending','starting','running','waiting')
    OR run_id IN (SELECT value FROM json_each(:cohort_run_ids)))
ORDER BY run_id ASC, attempt_ordinal ASC
"#;

const NODES: &str = r#"
SELECT node.payload_json, retained.key AS position
FROM json_each(:cohort_node_ids) AS retained
CROSS JOIN orchestration_v2_projection_nodes AS node
  ON node.node_id = retained.value
WHERE node.thread_id = :thread_id
"#;

const SUBAGENTS: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_subagents
WHERE thread_id = :thread_id
  AND (status IN ('pending','starting','running','waiting')
    OR run_id IN (SELECT value FROM json_each(:cohort_run_ids))
    OR parent_node_id IN (SELECT value FROM json_each(:cohort_node_ids)))
ORDER BY COALESCE(started_at, ''), subagent_id ASC
"#;

const PROVIDER_SESSIONS: &str = r#"
SELECT DISTINCT sessions.payload_json
FROM orchestration_v2_projection_provider_sessions AS sessions
INNER JOIN orchestration_v2_projection_provider_session_bindings AS bindings
  ON bindings.provider_session_id = sessions.provider_session_id
LEFT JOIN orchestration_v2_projection_provider_threads AS threads
  ON threads.provider_session_id = sessions.provider_session_id
WHERE bindings.thread_id = :thread_id
  AND (sessions.status IN ('starting','running','waiting')
    OR threads.provider_thread_id IN (SELECT value FROM json_each(:cohort_provider_thread_ids)))
ORDER BY sessions.updated_at ASC, sessions.provider_session_id ASC
"#;

const PROVIDER_THREADS: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_provider_threads
WHERE (thread_id = :thread_id AND status = 'active')
  OR provider_thread_id IN (SELECT value FROM json_each(:cohort_provider_thread_ids))
  OR owner_node_id IN (SELECT value FROM json_each(:cohort_node_ids))
  OR (thread_id = :thread_id
    AND provider_thread_id = :todo_provider_thread_id)
ORDER BY COALESCE(first_run_ordinal, 0), provider_thread_id ASC
"#;

const PROVIDER_TURNS: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_provider_turns
WHERE thread_id = :thread_id
  AND (status IN ('starting','running','waiting')
    OR provider_turn_id IN (SELECT value FROM json_each(:cohort_provider_turn_ids))
    OR node_id IN (SELECT value FROM json_each(:cohort_node_ids)))
ORDER BY provider_thread_id ASC, ordinal ASC
"#;

const RUNTIME_REQUESTS: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_runtime_requests
WHERE thread_id = :thread_id
  AND (status IN ('pending','waiting')
    OR node_id IN (SELECT value FROM json_each(:cohort_node_ids))
    OR provider_turn_id IN (SELECT value FROM json_each(:cohort_provider_turn_ids)))
ORDER BY created_at ASC, runtime_request_id ASC
"#;

const MESSAGES: &str = r#"
-- Look the window's messages up by key and the live runs' by run. One filter
-- over the thread reads every message the thread ever had.
SELECT payload_json FROM (
  SELECT message.payload_json, message.created_at, message.message_id
  FROM json_each(:cohort_message_ids) AS wanted
  CROSS JOIN orchestration_v2_projection_messages AS message
    ON message.message_id = wanted.value
  WHERE message.thread_id = :thread_id
  UNION
  SELECT message.payload_json, message.created_at, message.message_id
  FROM orchestration_v2_projection_runs AS run
  CROSS JOIN orchestration_v2_projection_messages AS message
    ON message.run_id = run.run_id
  WHERE run.thread_id = :thread_id
    AND run.status IN ('queued', 'preparing', 'starting', 'running', 'waiting')
    AND message.thread_id = :thread_id
)
ORDER BY created_at ASC, message_id ASC
"#;

const PLANS: &str = r#"
          SELECT payload_json FROM orchestration_v2_projection_plans AS plan
          WHERE plan.thread_id = :thread_id
            AND (
              (plan.status = 'active' AND NOT (
plan.kind = 'todo_list' AND plan.run_id IS NOT NULL AND NOT EXISTS (
  SELECT 1 FROM orchestration_v2_projection_runs AS todo_run
    INDEXED BY orchestration_v2_projection_runs_run_status_idx
  WHERE todo_run.run_id = plan.run_id
    AND todo_run.status IN ('queued','preparing','starting','running','waiting')
)))
              OR plan.plan_id = :todo_plan_id
              OR plan.plan_id IN (
                SELECT value FROM json_each(:cohort_plan_ids)
              )
            )
          -- Keep the selected artifact last within its run for equal-run consumers.
          ORDER BY CASE WHEN plan_id = :todo_plan_id
            THEN :todo_last_plan_id ELSE plan_id END ASC,
            plan_id = :todo_plan_id ASC
"#;

const CHECKPOINT_SCOPES: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
WHERE thread_id = :thread_id
  AND (run_id IN (SELECT value FROM json_each(:cohort_run_ids))
    OR node_id IN (SELECT value FROM json_each(:cohort_node_ids))
    -- A repository scope names the run that first used it; every later run's
    -- checkpoints still need its label.
    OR kind = 'manual')
ORDER BY ordinal_within_parent ASC, scope_id ASC
"#;

const CHECKPOINTS: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_checkpoints
WHERE thread_id = :thread_id
  AND (status IN ('pending','capturing')
    OR (run_id IS NULL AND ordinal_within_scope = 0 AND status = 'ready')
    -- The diff of the last finished turn stays in reach while a long run is at work.
    OR checkpoint_id = (
      SELECT checkpoint_id FROM orchestration_v2_projection_checkpoints
      WHERE thread_id = :thread_id AND status = 'ready'
        AND app_run_ordinal IS NOT NULL
      ORDER BY app_run_ordinal DESC LIMIT 1
    )
    OR checkpoint_id IN (SELECT value FROM json_each(:cohort_checkpoint_ids))
    OR run_id IN (SELECT value FROM json_each(:cohort_run_ids))
    OR node_id IN (SELECT value FROM json_each(:cohort_node_ids)))
ORDER BY scope_id ASC, ordinal_within_scope ASC
"#;

const CONTEXT_HANDOFFS: &str = r#"
-- Megabytes on a long thread, and projectContextHandoffForWire drops both.
SELECT json_remove(payload_json, '$.history', '$.delivery') AS payload_json
FROM orchestration_v2_projection_context_handoffs AS handoff
WHERE handoff.thread_id = :thread_id
  AND (
    handoff.status IN ('pending', 'ready')
    OR handoff.context_handoff_id IN (
      SELECT value FROM json_each(:cohort_handoff_ids)
    )
  )
ORDER BY rowid ASC
"#;

const CONTEXT_TRANSFERS: &str = r#"
SELECT payload_json FROM orchestration_v2_projection_context_transfers
WHERE (source_thread_id = :thread_id OR target_thread_id = :thread_id)
  AND (status IN ('pending','running','waiting')
    OR target_run_id IN (SELECT value FROM json_each(:cohort_run_ids))
    OR json_extract(payload_json, '$.contextHandoffId') IN
      (SELECT value FROM json_each(:cohort_handoff_ids)))
ORDER BY rowid ASC
"#;

const SOURCE_WINDOW_ANCHOR: &str = r#"
WITH fork_run AS (
  SELECT ordinal
  FROM orchestration_v2_projection_runs
  WHERE thread_id = :source_thread_id
    AND run_id = :source_run_id
  LIMIT 1
), fork_boundary AS (
  SELECT (
    SELECT item.ordinal
    FROM orchestration_v2_projection_turn_items AS item
    WHERE item.run_id = run.run_id
    ORDER BY item.ordinal DESC
    LIMIT 1
  ) AS ordinal
  FROM orchestration_v2_projection_runs AS run
  WHERE run.thread_id = :source_thread_id
    AND run.ordinal <= (SELECT ordinal FROM fork_run)
    AND EXISTS (
      SELECT 1
      FROM orchestration_v2_projection_turn_items AS item
      WHERE item.run_id = run.run_id
      LIMIT 1
    )
  ORDER BY run.ordinal DESC
  LIMIT 1
), effective_boundary AS (
  SELECT COALESCE(
    (SELECT ordinal FROM fork_boundary),
    (
      SELECT ordinal
      FROM orchestration_v2_projection_turn_items
      WHERE thread_id = :source_thread_id
        AND run_id IS NULL
        AND json_extract(payload_json, '$.historyOrigin') = 'v1_import'
      ORDER BY ordinal DESC, turn_item_id DESC
      LIMIT 1
    ),
    -1
  ) AS ordinal
)
SELECT turn_item_id
FROM orchestration_v2_projection_turn_items
WHERE thread_id = :source_thread_id
  AND ordinal <= COALESCE(
    (SELECT ordinal FROM effective_boundary),
    -1
  )
  AND (
    :anchor_in_source = 0
    OR ordinal <= COALESCE(
      (SELECT ordinal FROM orchestration_v2_projection_turn_items
       WHERE thread_id = :source_thread_id
         AND turn_item_id = :history_anchor_item
       LIMIT 1),
      (SELECT ordinal FROM effective_boundary),
      -1
    )
  )
ORDER BY ordinal DESC, turn_item_id DESC
LIMIT 1
"#;

const INHERITED_ROW_COUNT: &str = r#"
SELECT CASE
  WHEN json_extract(source.payload_json, '$.forkedFrom.type') = 'run' THEN NULL
  WHEN NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_runs
    WHERE thread_id = source.thread_id AND run_id = :source_run_id
  ) THEN 0
  ELSE (SELECT COUNT(*) FROM retained)
END AS inherited_rows
FROM orchestration_v2_projection_threads AS source
WHERE source.thread_id = :thread_id
"#;

const ANCHOR_THREAD: &str = r#"
SELECT thread_id
FROM orchestration_v2_projection_turn_items
WHERE turn_item_id = :anchor
LIMIT 1
"#;

const PENDING_CARDS: &str = r#"
SELECT item.payload_json
FROM orchestration_v2_projection_runtime_requests AS request
CROSS JOIN orchestration_v2_projection_turn_items AS item
  ON item.node_id = request.node_id
  AND item.type IN ('approval_request', 'user_input_request')
  AND json_extract(item.payload_json, '$.requestId') = request.runtime_request_id
WHERE request.thread_id = :thread_id AND request.status = 'pending'
  AND item.thread_id = :thread_id
"#;

const SNAPSHOT_SEQUENCE: &str = r#"
SELECT MAX(sequence) AS snapshot_sequence
FROM orchestration_events
WHERE application_event_version = 2
  AND aggregate_kind = 'thread'
  AND stream_id = :thread_id
"#;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    // Recorded by `rust/fixtures/golden/thread_projection/generate.mts`: the DDL of a database
    // built by the real migrations, each world's rows, and Node's encoded
    // `getThreadSnapshotWindow(threadId, options)`.
    const SCHEMA: &str = include_str!("../../../fixtures/golden/thread_projection/schema.sql");
    const WORLD: &str = include_str!("../../../fixtures/golden/thread_projection/world.sql");
    const FORKS: &str = include_str!("../../../fixtures/golden/thread_projection/forks.sql");
    const WORK: &str = include_str!("../../../fixtures/golden/thread_projection/work.sql");

    fn open(world: &str) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(world).unwrap();
        connection
    }

    fn golden(name: &str) -> String {
        let path = format!(
            "{}/../../fixtures/golden/thread_projection/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::to_string(&serde_json::from_str::<Value>(&text).unwrap()).unwrap()
    }

    fn node_output(read: ThreadSnapshotWindowRead) -> String {
        let value = match read {
            ThreadSnapshotWindowRead::Snapshot(snapshot) => snapshot.into_json(),
            ThreadSnapshotWindowRead::ThreadNotFound(thread_id) => serde_json::json!({
                "error": "ProjectionStoreThreadNotFoundError",
                "threadId": thread_id,
            }),
            ThreadSnapshotWindowRead::ReadError(thread_id) => serde_json::json!({
                "error": "ProjectionStoreReadError",
                "threadId": thread_id,
            }),
            ThreadSnapshotWindowRead::HandBack => return "hand back".to_owned(),
        };
        serde_json::to_string(&value).unwrap()
    }

    fn rows(row_limit: u32) -> SnapshotWindowOptions {
        SnapshotWindowOptions {
            row_limit,
            ..SnapshotWindowOptions::default()
        }
    }

    fn turns(row_limit: u32) -> SnapshotWindowOptions {
        SnapshotWindowOptions {
            row_limit,
            user_turn_limit: Some(THREAD_HISTORY_MAX_USER_TURNS),
            defer_work: true,
            ..SnapshotWindowOptions::default()
        }
    }

    fn anchored(row_limit: u32, anchor_item_id: &str) -> SnapshotWindowOptions {
        SnapshotWindowOptions {
            row_limit,
            anchor_item_id: Some(anchor_item_id.into()),
            ..SnapshotWindowOptions::default()
        }
    }

    fn check(
        connection: &Connection,
        case: &str,
        thread_id: &str,
        options: &SnapshotWindowOptions,
    ) {
        let read = get_thread_snapshot_window(connection, thread_id, options).unwrap();
        assert_eq!(node_output(read), golden(case), "{case}");
    }

    /// The row limits of 1, 5 and the snapshot's, and the WebSocket snapshot's user-turn window.
    fn check_windows(connection: &Connection, case: &str, thread_id: &str) {
        check(
            connection,
            &format!("window_{case}_rows_1"),
            thread_id,
            &rows(1),
        );
        check(
            connection,
            &format!("window_{case}_rows_5"),
            thread_id,
            &rows(5),
        );
        check(
            connection,
            &format!("window_{case}_rows_snapshot"),
            thread_id,
            &rows(THREAD_HISTORY_SNAPSHOT_ROW_LIMIT),
        );
        check(
            connection,
            &format!("window_{case}_turns"),
            thread_id,
            &turns(THREAD_HISTORY_SNAPSHOT_ROW_LIMIT),
        );
    }

    #[test]
    fn thread_projection_window_plain_thread() {
        let connection = open(WORLD);
        check_windows(&connection, "plain", "plain");
        check(
            &connection,
            "window_plain_anchor",
            "plain",
            &anchored(5, "item-plain-checkpoint"),
        );
        check(&connection, "window_rolled_back_rows_5", "rolled", &rows(5));
    }

    #[test]
    fn thread_projection_window_keeps_pending_request_cards() {
        let connection = open(WORLD);
        check(&connection, "window_pending_rows_1", "pending", &rows(1));
    }

    #[test]
    fn thread_projection_window_missing_rejected_and_deleted_threads() {
        let connection = open(WORLD);
        check(&connection, "window_missing_thread", "missing", &rows(5));
        check(&connection, "window_rejected_item", "broken", &rows(5));
        let forks = open(FORKS);
        check(&forks, "window_deleted_thread", "gone", &rows(5));
    }

    #[test]
    fn thread_projection_window_two_level_run_fork() {
        let connection = open(FORKS);
        check_windows(&connection, "run_fork_two_levels", "f2");
        check_windows(&connection, "run_fork", "f1");
    }

    #[test]
    fn thread_projection_window_history_anchors_across_forks() {
        let connection = open(FORKS);
        check(
            &connection,
            "window_fork_anchor_in_source",
            "f2",
            &anchored(5, "item-f1-1"),
        );
        check(
            &connection,
            "window_fork_anchor_two_levels_up",
            "f2",
            &anchored(5, "item-src-4"),
        );
        check(
            &connection,
            "window_fork_anchor_given_thread",
            "f2",
            &SnapshotWindowOptions {
                anchor_thread_id: Some("src".into()),
                ..anchored(5, "item-src-1")
            },
        );
        check(
            &connection,
            "window_fork_anchor_local",
            "f2",
            &anchored(1, "item-f2-1"),
        );
    }

    #[test]
    fn thread_projection_window_fork_pages() {
        let connection = open(FORKS);
        let user_turns = |row_limit| SnapshotWindowOptions {
            row_limit,
            user_turn_limit: Some(10),
            ..SnapshotWindowOptions::default()
        };
        check(
            &connection,
            "window_fork_counts_inherited_rows",
            "fturns",
            &user_turns(THREAD_HISTORY_SNAPSHOT_ROW_LIMIT),
        );
        check(
            &connection,
            "window_fork_counts_inherited_rows_small",
            "fturns",
            &user_turns(5),
        );
        check(
            &connection,
            "window_fork_local_page_without_turns",
            "fquiet",
            &user_turns(5),
        );
    }

    #[test]
    fn thread_projection_window_fork_edge_cases() {
        let connection = open(FORKS);
        check(&connection, "window_fork_cycle", "c1", &rows(5));
        check(
            &connection,
            "window_fork_of_deleted_source",
            "fdeleted",
            &rows(5),
        );
        check(
            &connection,
            "window_fork_source_missing",
            "fmissing",
            &rows(5),
        );
        check(
            &connection,
            "window_fork_source_rejected",
            "fbadsrc",
            &rows(5),
        );
        check(
            &connection,
            "window_fork_run_rolled_back_after_fork",
            "fafter",
            &rows(5),
        );
    }

    #[test]
    fn thread_projection_window_deferred_work_groups() {
        let connection = open(WORK);
        check_windows(&connection, "work", "work");
        check(&connection, "window_work_turns_rows_5", "work", &turns(5));
        check(&connection, "window_work_turns_rows_1", "work", &turns(1));
        check(
            &connection,
            "window_work_turns_without_deferring",
            "work",
            &SnapshotWindowOptions {
                defer_work: false,
                ..turns(THREAD_HISTORY_SNAPSHOT_ROW_LIMIT)
            },
        );
    }

    #[test]
    fn thread_projection_window_inline_dynamic_tool_output() {
        let connection = open(WORK);
        check_windows(&connection, "inline", "inline");
        check(
            &connection,
            "window_inline_turns_rows_5",
            "inline",
            &turns(5),
        );
    }

    #[test]
    fn thread_projection_window_user_turn_boundary() {
        let connection = open(WORK);
        check_windows(&connection, "turns", "turns");
        check(
            &connection,
            "window_turns_anchor",
            "turns",
            &SnapshotWindowOptions {
                anchor_item_id: Some("item-t6-cmd-1".into()),
                ..turns(5)
            },
        );
    }

    #[test]
    fn thread_projection_window_inline_work_output_matches_the_write() {
        let connection = open(WORK);
        let mut stmt = connection
            .prepare(
                "SELECT payload_json, inline_work_output
                 FROM orchestration_v2_projection_turn_items",
            )
            .unwrap();
        let rows: Vec<(String, i64)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // Only dynamic tools are written with the flag.
        for (payload, flag) in rows {
            if payload.contains("\"type\":\"dynamic_tool\"") {
                assert_eq!(is_inline_work_output(&payload), flag == 1, "{payload}");
            }
        }
        assert!(is_inline_work_output(
            r#"{"toolName":"x","b":"TEAM_Handoff"}"#
        ));
        assert!(is_inline_work_output(r#"{"a":"HTMLRENDER"}"#));
        assert!(!is_inline_work_output(
            r#"{"a":"delegate_task\"","toolName":"x"}"#
        ));
        assert!(!is_inline_work_output(r#"{"toolName":"delegate😀task"}"#));
        assert!(is_inline_work_output(r#"{"toolName":"delegateétask"}"#));
    }

    #[test]
    fn thread_projection_window_cursor_encoding() {
        assert_eq!(
            encode_thread_history_cursor(0, "work", "item-w1-cmd-160", 161, true),
            "eyJ2IjoxLCJzZXEiOjAsInN0Ijoid29yayIsInNpIjoiaXRlbS13MS1jbWQtMTYwIiwicCI6MTYxLCJpbmNsdXNpdmUiOnRydWV9"
        );
        assert_eq!(base64url(b"a"), "YQ");
        assert_eq!(base64url(b"ab"), "YWI");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn thread_projection_window_hands_back_rows_the_codecs_do_not_cover() {
        let connection = open(FORKS);
        // Lone surrogates: JSON.parse takes them, serde_json does not.
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_turn_items
                 SET payload_json = replace(payload_json, '\"hello\"', '\"\\ud800\"')
                 WHERE turn_item_id = 'item-f2-1'",
            )
            .unwrap();
        assert_eq!(
            get_thread_snapshot_window(&connection, "f2", &rows(5)).unwrap(),
            ThreadSnapshotWindowRead::HandBack
        );
        let by_value = SnapshotWindowOptions {
            by_value: true,
            ..rows(5)
        };
        let read = get_thread_snapshot_window(&connection, "f2", &by_value).unwrap();
        assert!(node_output(read).contains('\u{fffd}'));
    }
}
