//! `ProjectionStoreV2.getThreadHistoryPage(threadId, cursor, throughEntryId, conversationOnly,
//! workMode)`: the keyset-paged history window clients scroll through, ported from
//! `apps/server/src/orchestration-v2/ProjectionStore.ts` with what it calls in
//! `threadHistoryPaging.ts` (`decodeThreadHistoryCursor`, `findCursorEndIndex`,
//! `olderHistoryPagePolicy`, `selectHistoryPageFromCursor`, `selectOlderTimelinePage`,
//! `selectDeferredWorkPage`, `deferWorkHistoryRows`, `selectRecentTimelineWindow` and
//! `missingInterruptRequests`).
//!
//! The page is selected from the whole timeline index (`readTimelineIndex`), the read Node falls
//! back to when its windowed read (`selectHistoryPageInWindow`) cannot vouch for a page; the
//! window only reads fewer rows for the same page. As in Node, only the page's own items are
//! decoded.
//!
//! Only the orchestrator makes this read, so it takes rows by value. It is handed back to Node
//! (`HandBack`) for text that is not JSON to this port and for a cursor that is not plain base64url
//! JSON.

use std::collections::{HashMap, HashSet};

use ortres_shared::js_json;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value, json};

use crate::control_reads::single_records::find_thread;
use crate::control_reads::{ControlReadError, ReadCause, ReadSavepoint};
use crate::payload_scalars::iso_millis;
use crate::projection_run_payloads::{ProjectionPayload, decode_subagent_payload};
use crate::thread_projection::{
    TurnItemVisibility, inherited_run_fork, number_field, projected_turn_item, str_field,
};
use crate::thread_projection_fork::{
    create_inherited_turn_item_visibility, fork_inherited_run_ordinals,
    is_turn_item_at_or_before_run, make_fork_marker_turn_item,
};
use crate::thread_projection_window::{
    THREAD_HISTORY_MAX_ITEMS, THREAD_HISTORY_MAX_TURN_ITEMS, THREAD_HISTORY_MAX_USER_TURNS,
    encode_thread_history_cursor, with_deferred_work,
};
use crate::thread_projection_wire::project_turn_item;
use crate::thread_records::records::{ThreadRecords, get_thread_records};
use crate::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use crate::turn_item_payload::{TurnItemPayload, decode_turn_item_payload, utf16_len};

/// `THREAD_HISTORY_PAGE_POLICY.maxEncodedBytes`.
const THREAD_HISTORY_MAX_ENCODED_BYTES: usize = 1_048_576;
/// `OLDER_THREAD_USER_TURN_LIMIT`.
const OLDER_THREAD_USER_TURN_LIMIT: usize = 20;
/// `THREAD_HISTORY_MAX_RAW_TURNS`.
const THREAD_HISTORY_MAX_RAW_TURNS: usize = 150;
/// `THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT`.
const THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT: usize = 150;
/// `THREAD_HISTORY_CURSOR_MAX_LENGTH`.
const THREAD_HISTORY_CURSOR_MAX_LENGTH: usize = 4_096;
/// `DEFERRED_WORK_ITEM_TYPES`.
const DEFERRED_WORK_ITEM_TYPES: [&str; 6] = [
    "command_execution",
    "reasoning",
    "file_change",
    "file_search",
    "web_search",
    "dynamic_tool",
];

/// `workMode`: `"deferred"` folds long groups of completed work, `"work"` reads one folded group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryWorkMode {
    Deferred,
    Work,
}

/// What `getThreadHistoryPage` gives.
#[derive(Debug, Clone, PartialEq)]
pub enum ThreadHistoryPageRead {
    /// `{ snapshotSequence, items, nextCursor, hasMoreHistory, subagents? }`, the rows and
    /// subagents encoded as Node encodes `OrchestrationV2ProjectedTurnItem` and
    /// `OrchestrationV2Subagent`.
    Page(Value),
    /// `ProjectionStoreThreadNotFoundError` for this thread id.
    ThreadNotFound(String),
    /// `ProjectionStoreReadError` for this thread id.
    ReadError(String),
    /// A row or a case this port does not cover; let Node read it.
    HandBack,
}

/// The arguments of `getThreadHistoryPage`.
#[derive(Debug, Clone, Copy)]
pub struct ThreadHistoryPageRequest<'a> {
    pub thread_id: &'a str,
    pub cursor: &'a str,
    pub through_entry_id: Option<&'a str>,
    pub conversation_only: bool,
    pub work_mode: Option<HistoryWorkMode>,
}

/// Why a read stops before its page.
enum Stop {
    NotFound(String),
    ReadError,
    HandBack,
}

type Step<T> = Result<T, Stop>;

/// `getThreadHistoryPage(threadId, cursor, throughEntryId, conversationOnly, workMode)`, whose
/// statements all see the same database state.
pub fn get_thread_history_page(
    connection: &Connection,
    request: &ThreadHistoryPageRequest<'_>,
) -> Result<ThreadHistoryPageRead, rusqlite::Error> {
    let _savepoint = ReadSavepoint::open(connection)?;
    Ok(match history_page(connection, request)? {
        Ok(page) => ThreadHistoryPageRead::Page(page),
        Err(Stop::NotFound(thread_id)) => ThreadHistoryPageRead::ThreadNotFound(thread_id),
        Err(Stop::ReadError) => ThreadHistoryPageRead::ReadError(request.thread_id.to_owned()),
        Err(Stop::HandBack) => ThreadHistoryPageRead::HandBack,
    })
}

// ---------------------------------------------------------------------------------------------
// The timeline index

/// `TimelineIndexItem`: the index columns of a turn item.
#[derive(Debug, Clone)]
struct IndexItem {
    id: String,
    thread_id: String,
    run_id: Option<String>,
    node_id: Option<String>,
    parent_item_id: Option<String>,
    kind: String,
    status: String,
    ordinal: i64,
    input_intent: Option<String>,
    created_by: Option<String>,
    message_id: Option<String>,
    run_status: Option<String>,
    /// `None` when the item has no `attemptId` key (the fork marker), `Some(None)` for `null`.
    attempt_id: Option<Option<String>>,
    attempt_status: Option<String>,
    persistent_output: bool,
    deferred_work: Option<Value>,
}

impl IndexItem {
    /// The fields `createOrchestrationV2TurnItemVisibility` and `isTurnItemAtOrBeforeRun` read.
    fn visibility_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), Value::String(self.id.clone()));
        out.insert("threadId".into(), Value::String(self.thread_id.clone()));
        out.insert("runId".into(), opt_text(self.run_id.as_deref()));
        out.insert("nodeId".into(), opt_text(self.node_id.as_deref()));
        out.insert("type".into(), Value::String(self.kind.clone()));
        if let Some(intent) = &self.input_intent {
            out.insert("inputIntent".into(), Value::String(intent.clone()));
        }
        Value::Object(out)
    }

    /// `isDeferrableWorkItem`.
    fn is_deferrable_work(&self) -> bool {
        self.status == "completed"
            && !self.persistent_output
            && DEFERRED_WORK_ITEM_TYPES.contains(&self.kind.as_str())
    }

    /// `isFoldableWorkItem`.
    fn is_foldable_work(&self) -> bool {
        self.run_id.is_some()
            && (self.run_status.as_deref() == Some("completed")
                || self.attempt_status.as_deref() == Some("superseded"))
            && self.is_deferrable_work()
    }
}

fn opt_text(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |value| Value::String(value.to_owned()))
}

/// `IndexedTimelineRow`: an index row with its `position` (renumbered within a page) and its
/// `canonicalPosition` in the full visible index.
#[derive(Debug, Clone)]
struct IndexRow {
    source_thread_id: String,
    source_item_id: String,
    visibility: &'static str,
    item: IndexItem,
    synthetic: Option<Value>,
    position: usize,
    canonical_position: usize,
}

/// `TimelineIndex`.
struct TimelineIndex {
    /// `getThreadRecords(threadId, ["runs", "attempts"])`.
    records: ThreadRecords,
    local: Vec<IndexRow>,
    visible: Vec<IndexRow>,
}

const INDEX_SQL: &str = "SELECT item.turn_item_id, item.run_id, item.node_id, item.parent_item_id, item.type, item.status, item.ordinal,
          NULL AS attempt_id,
          NULL AS attempt_status,
          CASE WHEN item.type = 'user_message' THEN json_extract(item.payload_json, '$.inputIntent') END AS input_intent,
          CASE WHEN item.type = 'user_message' THEN json_extract(item.payload_json, '$.createdBy') END AS created_by,
          CASE WHEN item.type IN ('user_message', 'assistant_message') THEN json_extract(item.payload_json, '$.messageId') END AS message_id
        FROM orchestration_v2_projection_turn_items AS item
        WHERE item.thread_id = ?1
        ORDER BY item.ordinal ASC, item.turn_item_id ASC";

const INDEX_WITH_ATTEMPTS_SQL: &str = "SELECT item.turn_item_id, item.run_id, item.node_id, item.parent_item_id, item.type, item.status, item.ordinal,
          attempt.attempt_id AS attempt_id,
          attempt.status AS attempt_status,
          CASE WHEN item.type = 'user_message' THEN json_extract(item.payload_json, '$.inputIntent') END AS input_intent,
          CASE WHEN item.type = 'user_message' THEN json_extract(item.payload_json, '$.createdBy') END AS created_by,
          CASE WHEN item.type IN ('user_message', 'assistant_message') THEN json_extract(item.payload_json, '$.messageId') END AS message_id
        FROM orchestration_v2_projection_turn_items AS item
        LEFT JOIN orchestration_v2_projection_nodes AS node ON node.node_id = item.node_id
        LEFT JOIN orchestration_v2_projection_run_attempts AS attempt ON attempt.attempt_id = (
          SELECT attempt_id FROM orchestration_v2_projection_run_attempts
          WHERE run_id = item.run_id AND root_node_id = COALESCE(node.root_node_id, item.node_id)
          ORDER BY attempt_ordinal DESC LIMIT 1
        )
        WHERE item.thread_id = ?1
        ORDER BY item.ordinal ASC, item.turn_item_id ASC";

/// A column as text or `null`; `Err` for any other SQLite type, which this port hands back.
fn text_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Result<Option<String>, ()>> {
    Ok(match row.get::<_, SqlValue>(index)? {
        SqlValue::Null => Ok(None),
        SqlValue::Text(text) => Ok(Some(text)),
        _ => Err(()),
    })
}

/// The columns of one index row; `None` when a column is not what the codecs guarantee.
struct IndexColumns {
    id: String,
    run_id: Option<String>,
    node_id: Option<String>,
    parent_item_id: Option<String>,
    kind: String,
    status: String,
    ordinal: i64,
    attempt_id: Option<String>,
    attempt_status: Option<String>,
    input_intent: Option<String>,
    created_by: Option<String>,
    message_id: Option<String>,
}

fn index_columns(row: &Row<'_>) -> rusqlite::Result<Option<IndexColumns>> {
    let mut texts = Vec::with_capacity(12);
    for index in [0, 1, 2, 3, 4, 5, 7, 8, 9, 10, 11] {
        match text_column(row, index)? {
            Ok(value) => texts.push(value),
            Err(()) => return Ok(None),
        }
    }
    let SqlValue::Integer(ordinal) = row.get::<_, SqlValue>(6)? else {
        return Ok(None);
    };
    let mut texts = texts.into_iter();
    let mut next = || texts.next().flatten();
    let (id, run_id, node_id, parent_item_id, kind, status) =
        (next(), next(), next(), next(), next(), next());
    let (attempt_id, attempt_status, input_intent, created_by, message_id) =
        (next(), next(), next(), next(), next());
    let (Some(id), Some(kind), Some(status)) = (id, kind, status) else {
        return Ok(None);
    };
    Ok(Some(IndexColumns {
        id,
        run_id,
        node_id,
        parent_item_id,
        kind,
        status,
        ordinal,
        attempt_id,
        attempt_status,
        input_intent,
        created_by,
        message_id,
    }))
}

/// Whether the thread is a run fork, which `openLocalTimeline` leaves to the whole index.
fn inherits_rows(connection: &Connection, thread_id: &str) -> bool {
    matches!(
        find_thread(connection, thread_id),
        Ok(Some(thread)) if inherited_run_fork(&thread).is_some()
    )
}

/// `readTimelineIndex(threadId, seen, includeAttempts)`.
fn read_timeline_index(
    connection: &Connection,
    thread_id: &str,
    seen: &[String],
    include_attempts: bool,
) -> Result<Step<TimelineIndex>, rusqlite::Error> {
    let records = get_thread_records(
        connection,
        thread_id,
        &[ProjectionRecordField::Runs, ProjectionRecordField::Attempts],
        &ProjectionRecordFilter::default(),
    );
    let records = match records {
        Ok(records) => records,
        Err(ControlReadError::ThreadNotFound(error)) => {
            return Ok(Err(Stop::NotFound(error.thread_id)));
        }
        Err(ControlReadError::Read(error)) => {
            return match error.cause {
                ReadCause::Sql(cause) => Err(cause),
                // Node's windowed read takes only columns of runs and attempts, so it can still
                // answer a thread that inherits no rows when one of their payloads is unreadable.
                ReadCause::Rejected if seen.is_empty() && !inherits_rows(connection, thread_id) => {
                    Ok(Err(Stop::HandBack))
                }
                ReadCause::Rejected => Ok(Err(Stop::ReadError)),
                ReadCause::HandBack => Ok(Err(Stop::HandBack)),
            };
        }
    };
    let mut stmt = connection.prepare(if include_attempts {
        INDEX_WITH_ATTEMPTS_SQL
    } else {
        INDEX_SQL
    })?;
    let columns: Vec<Option<IndexColumns>> = stmt
        .query_map([thread_id], index_columns)?
        .collect::<rusqlite::Result<_>>()?;
    let mut run_statuses: HashMap<&str, &str> = HashMap::new();
    for run in &records.runs {
        if let (Some(id), Some(status)) = (str_field(run, "id"), str_field(run, "status")) {
            run_statuses.insert(id, status);
        }
    }
    let mut items = Vec::with_capacity(columns.len());
    for column in columns {
        let Some(column) = column else {
            return Ok(Err(Stop::HandBack));
        };
        let run_status = column
            .run_id
            .as_deref()
            .and_then(|run_id| run_statuses.get(run_id))
            .map(|status| (*status).to_owned());
        items.push(IndexItem {
            id: column.id,
            thread_id: thread_id.to_owned(),
            run_id: column.run_id,
            node_id: column.node_id,
            parent_item_id: column.parent_item_id,
            kind: column.kind,
            status: column.status,
            ordinal: column.ordinal,
            input_intent: column.input_intent,
            created_by: column.created_by,
            message_id: column.message_id,
            run_status,
            attempt_id: Some(column.attempt_id),
            attempt_status: column.attempt_status,
            persistent_output: false,
            deferred_work: None,
        });
    }
    let local: Vec<IndexRow> = items
        .into_iter()
        .map(|item| IndexRow {
            source_thread_id: thread_id.to_owned(),
            source_item_id: item.id.clone(),
            visibility: "local",
            item,
            synthetic: None,
            position: 0,
            canonical_position: 0,
        })
        .collect();
    let values: Vec<Value> = local
        .iter()
        .map(|row| row.item.visibility_value())
        .collect();
    let is_visible = TurnItemVisibility::new(&records.runs, &records.attempts, &values);
    let visible: Vec<IndexRow> = local
        .iter()
        .zip(&values)
        .filter(|(_, value)| is_visible.is_visible(value))
        .map(|(row, _)| row.clone())
        .collect();
    let fork = inherited_run_fork(&records.thread).map(|forked_from| {
        (
            str_field(forked_from, "threadId").map(str::to_owned),
            str_field(forked_from, "runId").map(str::to_owned),
        )
    });
    let (fork_thread_id, fork_run_id) = match fork {
        None => {
            return Ok(Ok(TimelineIndex {
                records,
                local,
                visible,
            }));
        }
        Some((Some(fork_thread_id), Some(fork_run_id))) => (fork_thread_id, fork_run_id),
        Some(_) => return Ok(Err(Stop::HandBack)),
    };
    if seen.contains(&fork_thread_id) {
        return Ok(Ok(TimelineIndex {
            records,
            local,
            visible,
        }));
    }
    let mut seen = seen.to_vec();
    seen.push(thread_id.to_owned());
    let source = match read_timeline_index(connection, &fork_thread_id, &seen, include_attempts)? {
        Ok(source) => source,
        Err(stop) => return Ok(Err(stop)),
    };
    let Some(inherited) = inherited_rows(&records, &source, &fork_thread_id, &fork_run_id) else {
        return Ok(Err(Stop::HandBack));
    };
    let Some(marker) = make_fork_marker_turn_item(&records.thread, &fork_thread_id, &fork_run_id)
    else {
        return Ok(Err(Stop::HandBack));
    };
    let Some(marker_item) = synthetic_index_item(&marker) else {
        return Ok(Err(Stop::HandBack));
    };
    let mut all = inherited;
    all.push(IndexRow {
        source_thread_id: fork_thread_id,
        source_item_id: marker_item.id.clone(),
        visibility: "synthetic",
        item: marker_item,
        synthetic: Some(marker),
        position: 0,
        canonical_position: 0,
    });
    all.extend(visible);
    Ok(Ok(TimelineIndex {
        records,
        local,
        visible: all,
    }))
}

/// The source rows a run fork inherits: the source's own inherited rows and markers, then its
/// local rows through the fork run.
fn inherited_rows(
    records: &ThreadRecords,
    source: &TimelineIndex,
    fork_thread_id: &str,
    fork_run_id: &str,
) -> Option<Vec<IndexRow>> {
    let Some(source_run) = source
        .records
        .runs
        .iter()
        .find(|run| str_field(run, "id") == Some(fork_run_id))
    else {
        return Some(Vec::new());
    };
    let source_run_ordinal = number_field(source_run, "ordinal")?;
    let fork_created_at = iso_millis(str_field(&records.thread, "createdAt")?)?;
    let ordinals = fork_inherited_run_ordinals(&source.records.runs, fork_created_at)?;
    let source_items: Vec<Value> = source
        .local
        .iter()
        .map(|row| row.item.visibility_value())
        .collect();
    let is_inherited_visible = create_inherited_turn_item_visibility(
        &source.records.runs,
        &source.records.attempts,
        &source_items,
    );
    let history_origin = str_field(&source.records.thread, "historyOrigin");
    let inherit = |row: &IndexRow| IndexRow {
        visibility: "inherited",
        ..row.clone()
    };
    let mut rows: Vec<IndexRow> = source
        .visible
        .iter()
        .filter(|row| row.item.thread_id != fork_thread_id || row.item.kind == "fork")
        .map(inherit)
        .collect();
    rows.extend(
        source
            .local
            .iter()
            .filter(|row| {
                let value = row.item.visibility_value();
                is_inherited_visible.is_visible(&value)
                    && is_turn_item_at_or_before_run(
                        history_origin,
                        &value,
                        &ordinals,
                        source_run_ordinal,
                    )
            })
            .map(inherit),
    );
    Some(rows)
}

/// The index item of the synthetic fork marker, which has no `attemptId` key.
fn synthetic_index_item(marker: &Value) -> Option<IndexItem> {
    Some(IndexItem {
        id: str_field(marker, "id")?.to_owned(),
        thread_id: str_field(marker, "threadId")?.to_owned(),
        run_id: None,
        node_id: None,
        parent_item_id: None,
        kind: str_field(marker, "type")?.to_owned(),
        status: str_field(marker, "status")?.to_owned(),
        ordinal: marker.get("ordinal")?.as_i64()?,
        input_intent: None,
        created_by: None,
        message_id: None,
        run_status: None,
        attempt_id: None,
        attempt_status: None,
        persistent_output: false,
        deferred_work: None,
    })
}

// ---------------------------------------------------------------------------------------------
// Cursors

/// `ThreadHistoryCursorPayload`, as far as paging reads it.
struct Cursor {
    st: String,
    si: String,
    p: f64,
    inclusive: bool,
}

/// `decodeThreadHistoryCursor(cursor)`: `Err(ReadError)` where Node throws
/// `InvalidThreadHistoryCursorError`, `Err(HandBack)` where this port cannot tell.
fn decode_cursor(cursor: &str) -> Step<Cursor> {
    if cursor.is_empty() || utf16_len(cursor) > THREAD_HISTORY_CURSOR_MAX_LENGTH {
        return Err(Stop::ReadError);
    }
    // `Buffer.from(cursor, "base64url")` also takes the other alphabet, padding and stray
    // characters; only plain base64url is decoded here.
    let bytes = base64url_decode(cursor).ok_or(Stop::HandBack)?;
    // `toString("utf8")` replaces ill-formed sequences as `from_utf8_lossy` does.
    let json = String::from_utf8_lossy(&bytes);
    let parsed: Value = match serde_json::from_str(&json) {
        Ok(parsed) => parsed,
        Err(error) => {
            // `JSON.parse` also takes lone surrogate escapes, numbers out of `f64` range and
            // deeper nesting.
            let message = error.to_string();
            return Err(
                if json.contains("\\u")
                    || message.contains("recursion")
                    || message.contains("number")
                {
                    Stop::HandBack
                } else {
                    Stop::ReadError
                },
            );
        }
    };
    let object = parsed.as_object().ok_or(Stop::ReadError)?;
    let integer = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite() && value.fract() == 0.0 && *value >= 0.0)
    };
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    };
    let v_is_one = object.get("v").and_then(Value::as_f64) == Some(1.0);
    let inclusive = match object.get("inclusive") {
        None => false,
        Some(Value::Bool(inclusive)) => *inclusive,
        Some(_) => return Err(Stop::ReadError),
    };
    match (
        v_is_one,
        integer("seq"),
        text("st"),
        text("si"),
        integer("p"),
    ) {
        (true, Some(_), Some(st), Some(si), Some(p)) => Ok(Cursor {
            st: st.to_owned(),
            si: si.to_owned(),
            p,
            inclusive,
        }),
        _ => Err(Stop::ReadError),
    }
}

/// Plain base64url without padding; `None` for anything else.
fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    if input.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// Page selection over rows

/// What the paging functions read of a row, for index rows and for materialized rows alike.
trait PageRow: Clone {
    fn position(&self) -> usize;
    fn set_position(&mut self, position: usize);
    fn source_thread_id(&self) -> &str;
    fn source_item_id(&self) -> &str;
    fn kind(&self) -> &str;
    fn input_intent(&self) -> Option<&str>;
    fn created_by(&self) -> Option<&str>;
    fn run_id(&self) -> Option<&str>;
}

impl PageRow for IndexRow {
    fn position(&self) -> usize {
        self.position
    }
    fn set_position(&mut self, position: usize) {
        self.position = position;
    }
    fn source_thread_id(&self) -> &str {
        &self.source_thread_id
    }
    fn source_item_id(&self) -> &str {
        &self.source_item_id
    }
    fn kind(&self) -> &str {
        &self.item.kind
    }
    fn input_intent(&self) -> Option<&str> {
        self.item.input_intent.as_deref()
    }
    fn created_by(&self) -> Option<&str> {
        self.item.created_by.as_deref()
    }
    fn run_id(&self) -> Option<&str> {
        self.item.run_id.as_deref()
    }
}

/// An `OrchestrationV2ProjectedTurnItem` with its encoded item.
#[derive(Debug, Clone)]
struct WireRow {
    position: usize,
    visibility: &'static str,
    source_thread_id: String,
    source_item_id: String,
    item: Value,
    /// What `item` holds for keys that are `undefined` in Node, which its count skips.
    undefined_bytes: usize,
}

impl WireRow {
    /// `projectedRowEncodedBytes`. Half an emoji is U+FFFD here, 3 bytes where Node counts the 6
    /// of its escape, so a page of such rows can hold a row more than Node's at the very limit.
    fn encoded_bytes(&self) -> usize {
        js_json::stringify(&encoded(self))
            .map_or(0, |json| json.len())
            .saturating_sub(self.undefined_bytes)
    }
}

impl PageRow for WireRow {
    fn position(&self) -> usize {
        self.position
    }
    fn set_position(&mut self, position: usize) {
        self.position = position;
    }
    fn source_thread_id(&self) -> &str {
        &self.source_thread_id
    }
    fn source_item_id(&self) -> &str {
        &self.source_item_id
    }
    fn kind(&self) -> &str {
        str_field(&self.item, "type").unwrap_or_default()
    }
    fn input_intent(&self) -> Option<&str> {
        str_field(&self.item, "inputIntent")
    }
    fn created_by(&self) -> Option<&str> {
        str_field(&self.item, "createdBy")
    }
    fn run_id(&self) -> Option<&str> {
        str_field(&self.item, "runId")
    }
}

/// `isThreadHistoryTurnStart`.
fn is_turn_start(row: &impl PageRow) -> bool {
    row.kind() == "user_message" && matches!(row.input_intent(), Some("turn_start" | "queued_turn"))
}

/// `isThreadHistoryUserTurn`.
fn is_user_turn(row: &impl PageRow) -> bool {
    is_turn_start(row) && row.created_by() == Some("user")
}

/// `isConversationHistoryItem`.
fn is_conversation_history_item(kind: &str) -> bool {
    !matches!(
        kind,
        "command_execution" | "reasoning" | "file_change" | "dynamic_tool"
    )
}

/// `threadHistoryTurnStarts(items)` with no earlier runs.
fn turn_starts(rows: &[impl PageRow]) -> Vec<bool> {
    let mut started: HashSet<&str> = HashSet::new();
    rows.iter()
        .map(|row| {
            let kind = row.kind();
            if kind != "user_message" && kind != "notification" {
                return false;
            }
            let run_id = row.run_id();
            let first_input = run_id.is_some_and(|run_id| !started.contains(run_id));
            if let Some(run_id) = run_id {
                started.insert(run_id);
            }
            if kind == "notification" {
                first_input
            } else {
                is_turn_start(row)
            }
        })
        .collect()
}

/// `ThreadHistoryPagePolicy`.
#[derive(Debug, Clone, Copy)]
struct Policy {
    max_user_turns: usize,
    max_items: usize,
    max_turn_items: usize,
    max_encoded_bytes: usize,
}

/// `THREAD_HISTORY_PAGE_POLICY`.
fn page_policy() -> Policy {
    Policy {
        max_user_turns: THREAD_HISTORY_MAX_USER_TURNS as usize,
        max_items: THREAD_HISTORY_MAX_ITEMS as usize,
        max_turn_items: THREAD_HISTORY_MAX_TURN_ITEMS as usize,
        max_encoded_bytes: THREAD_HISTORY_MAX_ENCODED_BYTES,
    }
}

/// `SelectTimelinePageResult` without `oldestScanned`, which only a `prefix` sets.
struct PageResult<R> {
    items: Vec<R>,
    next_cursor: Option<String>,
    has_more_history: bool,
}

/// `rowEncodedBytes: () => 0`: the byte budget only cuts rows that are read.
fn free(_: &IndexRow) -> usize {
    0
}

/// `selectOlderTimelinePage({ items, exclusiveEndIndex, snapshotSequence, policy,
/// rowEncodedBytes })`.
fn select_older_page<R: PageRow>(
    items: &[R],
    exclusive_end_index: usize,
    snapshot_sequence: i64,
    policy: Policy,
    row_encoded_bytes: impl Fn(&R) -> usize,
) -> PageResult<R> {
    let end = exclusive_end_index.min(items.len());
    if end == 0 {
        return PageResult {
            items: Vec::new(),
            next_cursor: None,
            has_more_history: false,
        };
    }
    let candidates = &items[..end];
    let starts = turn_starts(candidates);
    let turn_limit = candidates
        .iter()
        .any(is_user_turn)
        .then_some(policy.max_user_turns);
    let max_items = if turn_limit.is_none() {
        policy.max_items
    } else {
        policy.max_turn_items
    };
    let mut selected: Vec<R> = Vec::new();
    let mut encoded_bytes = 0usize;
    let mut user_turns = 0usize;
    let mut raw_turns = 0usize;
    for index in (0..end).rev() {
        if !selected.is_empty()
            && (selected.len() >= max_items
                || turn_limit.is_some_and(|limit| {
                    user_turns >= limit || raw_turns >= THREAD_HISTORY_MAX_RAW_TURNS
                }))
        {
            break;
        }
        let row = &items[index];
        encoded_bytes += row_encoded_bytes(row);
        if !selected.is_empty() && encoded_bytes > policy.max_encoded_bytes {
            break;
        }
        selected.push(row.clone());
        if is_user_turn(row) {
            user_turns += 1;
        }
        if starts[index] {
            raw_turns += 1;
        }
    }
    if user_turns == 0 {
        selected.truncate(policy.max_items);
    }
    selected.reverse();
    let oldest_index = selected.first().and_then(|oldest| {
        items.iter().position(|row| {
            row.source_thread_id() == oldest.source_thread_id()
                && row.source_item_id() == oldest.source_item_id()
        })
    });
    let has_more_history = oldest_index.is_some_and(|index| index > 0);
    let next_cursor = match selected.first() {
        Some(oldest) if has_more_history => Some(encode_thread_history_cursor(
            snapshot_sequence,
            oldest.source_thread_id(),
            oldest.source_item_id(),
            oldest.position() as i64,
            false,
        )),
        _ => None,
    };
    for (position, row) in selected.iter_mut().enumerate() {
        row.set_position(position);
    }
    PageResult {
        items: selected,
        next_cursor,
        has_more_history,
    }
}

/// `findCursorEndIndex(items, cursor)`.
fn find_cursor_end_index(items: &[IndexRow], cursor: &Cursor) -> usize {
    if let Some(index) = items
        .iter()
        .position(|row| row.source_thread_id == cursor.st && row.source_item_id == cursor.si)
    {
        return index + usize::from(cursor.inclusive);
    }
    // Inclusive deferred cursors carry source ordinals; ordinary cursors carry visible positions.
    items
        .iter()
        .position(|row| {
            if cursor.inclusive {
                row.source_thread_id == cursor.st && (row.item.ordinal as f64) > cursor.p
            } else {
                row.position as f64 >= cursor.p
            }
        })
        .unwrap_or(items.len())
}

/// `olderHistoryPagePolicy({ items, cursor, throughEntryId })`.
fn older_history_page_policy(
    items: &[IndexRow],
    cursor: &Cursor,
    through_entry_id: Option<&str>,
) -> Policy {
    let policy = Policy {
        max_user_turns: OLDER_THREAD_USER_TURN_LIMIT,
        ..page_policy()
    };
    let Some(through_entry_id) = through_entry_id else {
        return policy;
    };
    let anchor_index = find_cursor_end_index(items, cursor);
    let Some(target_index) = items
        .iter()
        .position(|row| row.item.message_id.as_deref().unwrap_or(&row.item.id) == through_entry_id)
    else {
        return policy;
    };
    if target_index >= anchor_index {
        return policy;
    }
    let turns = items[target_index..anchor_index]
        .iter()
        .filter(|row| is_user_turn(*row))
        .count();
    let extra = usize::from(!is_user_turn(&items[target_index]));
    Policy {
        max_user_turns: (OLDER_THREAD_USER_TURN_LIMIT * 2)
            .min(OLDER_THREAD_USER_TURN_LIMIT.max(turns + extra)),
        max_items: policy.max_items * 2,
        max_turn_items: policy.max_turn_items * 2,
        max_encoded_bytes: policy.max_encoded_bytes,
    }
}

/// `deferWorkHistoryRows(items)`.
fn defer_work_history_rows(items: &[IndexRow]) -> Vec<IndexRow> {
    let blocked: HashSet<&str> = items
        .iter()
        .filter_map(|row| {
            let item = &row.item;
            let run_id = item.run_id.as_deref()?;
            (item.kind == "run_interrupt_request"
                || item.kind == "run_interrupt_result"
                || (item.kind == "error"
                    && item.status == "failed"
                    && item.parent_item_id.is_none()))
            .then_some(run_id)
        })
        .collect();
    let mut segments: HashMap<&str, usize> = HashMap::new();
    let mut group_keys: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (index, row) in items.iter().enumerate() {
        let item = &row.item;
        let Some(run_id) = item.run_id.as_deref() else {
            continue;
        };
        if item.kind == "user_message" {
            *segments.entry(run_id).or_insert(0) += 1;
        }
        if blocked.contains(run_id) || !item.is_foldable_work() {
            continue;
        }
        let key = format!(
            "{}:{}:{}:{}",
            row.source_thread_id,
            run_id,
            segments.get(run_id).copied().unwrap_or(0),
            item.attempt_id.clone().flatten().unwrap_or_default()
        );
        let group = *group_keys.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[group].push(index);
    }
    let mut omitted: HashSet<usize> = HashSet::new();
    let mut anchors: HashMap<usize, Value> = HashMap::new();
    for group in &groups {
        if group.len() <= THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT {
            continue;
        }
        let (Some(&first), Some(&last)) = (group.first(), group.last()) else {
            continue;
        };
        omitted.extend(group.iter().skip(1));
        let last = &items[last];
        anchors.insert(
            first,
            json!({
                "cursor": encode_thread_history_cursor(
                    0,
                    &last.source_thread_id,
                    &last.source_item_id,
                    last.item.ordinal,
                    true,
                ),
                "itemCount": group.len(),
                "lastOrdinal": last.item.ordinal,
            }),
        );
    }
    items
        .iter()
        .enumerate()
        .filter(|(index, _)| !omitted.contains(index))
        .map(|(index, row)| {
            let mut row = row.clone();
            if let Some(deferred_work) = anchors.remove(&index) {
                row.item.deferred_work = Some(deferred_work);
            }
            row
        })
        .collect()
}

/// `selectDeferredWorkPage({ items, cursor, throughEntryId, snapshotSequence })`.
fn select_deferred_work_page(
    items: &[IndexRow],
    cursor: &Cursor,
    through_entry_id: Option<&str>,
    snapshot_sequence: i64,
) -> Step<PageResult<IndexRow>> {
    let end = find_cursor_end_index(items, cursor);
    let start = through_entry_id
        .and_then(|through| items.iter().position(|row| row.source_item_id == through))
        .ok_or(Stop::ReadError)?;
    if start >= end {
        return Err(Stop::ReadError);
    }
    let anchor = &items[start];
    let rows: Vec<IndexRow> = items[start..end]
        .iter()
        .filter(|row| {
            row.source_thread_id == anchor.source_thread_id
                && row.item.run_id == anchor.item.run_id
                && row.item.attempt_id == anchor.item.attempt_id
                && row.item.is_deferrable_work()
        })
        .cloned()
        .collect();
    Ok(select_older_page(
        &rows,
        rows.len(),
        snapshot_sequence,
        page_policy(),
        free,
    ))
}

/// The `select` closure of `getThreadHistoryPage`: the page from the full index.
struct Selection {
    policy: Policy,
    page: PageResult<IndexRow>,
}

fn select(
    indexed: &[IndexRow],
    request: &ThreadHistoryPageRequest<'_>,
    cursor: &Cursor,
    snapshot_sequence: i64,
) -> Step<Selection> {
    let history_items = if request.work_mode == Some(HistoryWorkMode::Deferred) {
        defer_work_history_rows(indexed)
    } else {
        indexed.to_vec()
    };
    let policy = older_history_page_policy(indexed, cursor, request.through_entry_id);
    // Folding can hide the cursor's row; the page then ends at the first row kept from it on.
    let end = indexed
        .get(find_cursor_end_index(indexed, cursor))
        .and_then(|cursor_row| {
            history_items
                .iter()
                .position(|row| row.canonical_position >= cursor_row.canonical_position)
        });
    let page = if request.work_mode == Some(HistoryWorkMode::Work) {
        select_deferred_work_page(indexed, cursor, request.through_entry_id, snapshot_sequence)?
    } else {
        // `selectHistoryPageFromCursor` gets the policy and no `throughEntryId`, so it keeps it.
        select_older_page(
            &history_items,
            end.unwrap_or(history_items.len()),
            snapshot_sequence,
            policy,
            free,
        )
    };
    Ok(Selection { policy, page })
}

/// `missingInterruptRequests(items, page)`.
fn missing_interrupt_requests(items: &[IndexRow], page: &[WireRow]) -> Vec<IndexRow> {
    let mut runs: HashSet<&str> = page
        .iter()
        .filter(|row| row.kind() == "run_interrupt_result")
        .filter_map(PageRow::run_id)
        .collect();
    for row in page {
        if row.kind() == "run_interrupt_request"
            && let Some(run_id) = row.run_id()
        {
            runs.remove(run_id);
        }
    }
    if runs.is_empty() {
        return Vec::new();
    }
    items
        .iter()
        .filter(|row| {
            row.item.kind == "run_interrupt_request"
                && row
                    .item
                    .run_id
                    .as_deref()
                    .is_some_and(|run_id| runs.contains(run_id))
        })
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------------------------
// The read

const SNAPSHOT_SEQUENCE_SQL: &str = "SELECT COALESCE(MAX(sequence), 0) AS sequence
          FROM orchestration_events WHERE application_event_version = 2
          AND aggregate_kind = 'thread' AND stream_id = ?1";

const PERSISTENT_OUTPUTS_SQL: &str = "SELECT item.thread_id, item.turn_item_id
          FROM json_each(?1) AS wanted
          CROSS JOIN orchestration_v2_projection_turn_items AS item
            ON item.thread_id = json_extract(wanted.value, '$.threadId')
            AND item.run_id IS json_extract(wanted.value, '$.id')
          WHERE item.status = 'completed' AND item.inline_work_output = 1";

const SUBAGENTS_SQL: &str = "SELECT payload_json FROM orchestration_v2_projection_subagents
            WHERE thread_id = ?1
              AND subagent_id IN (SELECT value FROM json_each(?2))
            ORDER BY COALESCE(started_at, ''), subagent_id ASC";

fn history_page(
    connection: &Connection,
    request: &ThreadHistoryPageRequest<'_>,
) -> Result<Step<Value>, rusqlite::Error> {
    let thread_id = request.thread_id;
    let with_work = request.work_mode.is_some();
    let index = match read_timeline_index(connection, thread_id, &[], with_work)? {
        Ok(index) => index,
        Err(stop) => return Ok(Err(stop)),
    };
    if index.records.thread.get("deletedAt") != Some(&Value::Null) {
        return Ok(Err(Stop::NotFound(thread_id.to_owned())));
    }
    let snapshot_sequence: i64 =
        connection.query_row(SNAPSHOT_SEQUENCE_SQL, [thread_id], |row| row.get(0))?;
    let indexed: Vec<IndexRow> = index
        .visible
        .iter()
        .enumerate()
        .map(|(position, row)| IndexRow {
            position,
            canonical_position: position,
            ..row.clone()
        })
        .collect();
    let cursor = match decode_cursor(request.cursor) {
        Ok(cursor) => cursor,
        Err(stop) => return Ok(Err(stop)),
    };
    let mut selection = match select(&indexed, request, &cursor, snapshot_sequence) {
        Ok(selection) => selection,
        Err(stop) => return Ok(Err(stop)),
    };

    // The full index does not say which rows hold inline output: scan the runs the page spans,
    // then select again with what they hold.
    if with_work {
        let mut scanned: HashSet<String> = HashSet::new();
        let mut persistent: HashSet<(String, String)> = HashSet::new();
        let cursor_position =
            (find_cursor_end_index(&indexed, &cursor) as isize).min(indexed.len() as isize - 1);
        loop {
            let page = &selection.page.items;
            let mut span: Vec<isize> = page
                .first()
                .into_iter()
                .chain(page.last())
                .map(|row| row.canonical_position as isize)
                .collect();
            if cursor_position >= 0 {
                span.push(cursor_position);
            }
            let (Some(&low), Some(&high)) = (span.iter().min(), span.iter().max()) else {
                break;
            };
            let candidates: &[IndexRow] = if request.work_mode == Some(HistoryWorkMode::Work) {
                &page[..page.len().min(1)]
            } else {
                &indexed[low.max(0) as usize..(high as usize + 1).min(indexed.len())]
            };
            let mut runs: Vec<Value> = Vec::new();
            for row in candidates {
                let item = &row.item;
                let wanted = request.work_mode == Some(HistoryWorkMode::Work)
                    || (item.run_id.is_some()
                        && (item.run_status.as_deref() == Some("completed")
                            || item.attempt_status.as_deref() == Some("superseded")));
                let key = format!(
                    "{}:{}",
                    row.source_thread_id,
                    item.run_id.as_deref().unwrap_or("null")
                );
                if wanted && scanned.insert(key) {
                    runs.push(json!({
                        "threadId": row.source_thread_id,
                        "id": item.run_id,
                    }));
                }
            }
            if runs.is_empty() {
                break;
            }
            let mut stmt = connection.prepare(PERSISTENT_OUTPUTS_SQL)?;
            let found: Vec<(String, String)> = stmt
                .query_map([Value::Array(runs).to_string()], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if found.is_empty() {
                break;
            }
            persistent.extend(found);
            let marked: Vec<IndexRow> = indexed
                .iter()
                .map(|row| {
                    let mut row = row.clone();
                    if persistent
                        .contains(&(row.source_thread_id.clone(), row.source_item_id.clone()))
                    {
                        row.item.persistent_output = true;
                    }
                    row
                })
                .collect();
            selection = match select(&marked, request, &cursor, snapshot_sequence) {
                Ok(selection) => selection,
                Err(stop) => return Ok(Err(stop)),
            };
        }
    }

    let page = selection.page;
    let policy = if request.work_mode == Some(HistoryWorkMode::Work) {
        page_policy()
    } else {
        selection.policy
    };
    let end = page
        .items
        .last()
        .map_or(0, |row| row.canonical_position + 1);
    let has_user_turns = request.conversation_only
        && indexed
            .iter()
            .any(|row| row.canonical_position < end && is_user_turn(row));
    let page_rows: Vec<IndexRow> = if has_user_turns {
        page.items
            .iter()
            .filter(|row| is_conversation_history_item(&row.item.kind))
            .cloned()
            .collect()
    } else {
        page.items.clone()
    };
    let items = match materialize(connection, &page_rows)? {
        Ok(items) => items,
        Err(stop) => return Ok(Err(stop)),
    };
    let bounded = select_older_page(
        &items,
        items.len(),
        snapshot_sequence,
        policy,
        WireRow::encoded_bytes,
    );
    let requests = if request.work_mode == Some(HistoryWorkMode::Work) {
        Vec::new()
    } else {
        let interrupts = if bounded
            .items
            .iter()
            .any(|row| row.kind() == "run_interrupt_result")
        {
            indexed.as_slice()
        } else {
            &[]
        };
        let missing = missing_interrupt_requests(interrupts, &bounded.items);
        match materialize(connection, &missing)? {
            Ok(requests) => requests,
            Err(stop) => return Ok(Err(stop)),
        }
    };
    let mut rows: Vec<WireRow> = requests
        .into_iter()
        .chain(bounded.items)
        .enumerate()
        .map(|(position, mut row)| {
            row.position = position;
            row
        })
        .collect();
    if request.conversation_only {
        rows.retain(|row| is_conversation_history_item(row.kind()));
    }

    // A bounded snapshot keeps only recent or active subagents.
    let subagent_ids: Vec<String> = rows
        .iter()
        .filter(|row| row.kind() == "subagent" && row.source_thread_id == thread_id)
        .filter_map(|row| str_field(&row.item, "subagentId").map(str::to_owned))
        .collect();
    let mut subagents = Vec::new();
    if !subagent_ids.is_empty() {
        let mut stmt = connection.prepare(SUBAGENTS_SQL)?;
        let payloads: Vec<String> = stmt
            .query_map(
                [thread_id.to_owned(), Value::from(subagent_ids).to_string()],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        for payload in payloads {
            match decode_subagent_payload(&payload) {
                ProjectionPayload::Row(subagent) | ProjectionPayload::ByValue(subagent) => {
                    subagents.push(subagent);
                }
                ProjectionPayload::Rejected => return Ok(Err(Stop::ReadError)),
                ProjectionPayload::HandBack => return Ok(Err(Stop::HandBack)),
            }
        }
    }

    let (next_cursor, has_more_history) = if bounded.has_more_history {
        (bounded.next_cursor, true)
    } else {
        (page.next_cursor, page.has_more_history)
    };
    let mut out = Map::new();
    out.insert("snapshotSequence".into(), Value::from(snapshot_sequence));
    out.insert(
        "items".into(),
        Value::Array(rows.iter().map(encoded).collect()),
    );
    out.insert("nextCursor".into(), opt_text(next_cursor.as_deref()));
    out.insert("hasMoreHistory".into(), Value::Bool(has_more_history));
    if !subagents.is_empty() {
        out.insert("subagents".into(), Value::Array(subagents));
    }
    Ok(Ok(Value::Object(out)))
}

fn encoded(row: &WireRow) -> Value {
    projected_turn_item(
        row.position,
        row.visibility,
        Value::String(row.source_thread_id.clone()),
        Value::String(row.source_item_id.clone()),
        row.item.clone(),
    )
}

const ITEM_PAYLOADS_SQL: &str = "SELECT item.thread_id, item.turn_item_id, item.payload_json
          FROM orchestration_v2_projection_turn_items item JOIN json_each(?1) wanted
          ON item.thread_id = json_extract(wanted.value, '$.threadId')
            AND item.turn_item_id = json_extract(wanted.value, '$.id')";

/// `materializeHistoryRows(rows)`: each row's stored item (or the synthetic one), with the row's
/// `deferredWork`, through `projectTurnItemForWire`, at its canonical position.
fn materialize(
    connection: &Connection,
    rows: &[IndexRow],
) -> Result<Step<Vec<WireRow>>, rusqlite::Error> {
    if rows.is_empty() {
        return Ok(Ok(Vec::new()));
    }
    let sources: Vec<Value> = rows
        .iter()
        .filter(|row| row.synthetic.is_none())
        .map(|row| json!({"threadId": row.source_thread_id, "id": row.source_item_id}))
        .collect();
    let mut stmt = connection.prepare(ITEM_PAYLOADS_SQL)?;
    let payloads: HashMap<(String, String), String> = stmt
        .query_map([Value::Array(sources).to_string()], |row| {
            Ok(((row.get(0)?, row.get(1)?), row.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let read = |row: &IndexRow| {
        let item = match &row.synthetic {
            Some(synthetic) => synthetic.clone(),
            None => {
                let identity = (row.source_thread_id.clone(), row.source_item_id.clone());
                let payload = payloads.get(&identity).ok_or(Stop::ReadError)?;
                match decode_turn_item_payload(payload) {
                    TurnItemPayload::Item(item) | TurnItemPayload::ByValue(item) => item,
                    TurnItemPayload::Rejected => return Err(Stop::ReadError),
                    TurnItemPayload::HandBack => return Err(Stop::HandBack),
                }
            }
        };
        let item = match &row.item.deferred_work {
            Some(deferred_work) => with_deferred_work(item, deferred_work.clone()),
            None => item,
        };
        let projected = project_turn_item(&item).ok_or(Stop::HandBack)?;
        Ok(WireRow {
            position: row.canonical_position,
            visibility: row.visibility,
            source_thread_id: row.source_thread_id.clone(),
            source_item_id: row.source_item_id.clone(),
            item: projected.value,
            undefined_bytes: projected.undefined_bytes,
        })
    };
    Ok(rows.iter().map(read).collect())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    // Recorded by `rust/fixtures/golden/thread_projection/generate.mts`: the DDL of a database
    // built by the real migrations, the history world's rows, and Node's
    // `getThreadHistoryPage` for each page of a walk.
    const SCHEMA: &str = include_str!("../../../fixtures/golden/thread_projection/schema.sql");
    const HISTORY: &str = include_str!("../../../fixtures/golden/thread_projection/history.sql");
    const WIRE: &str = include_str!("../../../fixtures/golden/thread_projection/wire.sql");
    const WORK: &str = include_str!("../../../fixtures/golden/thread_projection/work.sql");

    fn open_world(rows: &str) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(rows).unwrap();
        connection
    }

    fn open() -> Connection {
        open_world(HISTORY)
    }

    fn golden(name: &str) -> Value {
        let path = format!(
            "{}/../../fixtures/golden/thread_projection/history_{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn node_output(read: ThreadHistoryPageRead) -> String {
        let value = match read {
            ThreadHistoryPageRead::Page(page) => page,
            ThreadHistoryPageRead::ThreadNotFound(thread_id) => json!({
                "error": "ProjectionStoreThreadNotFoundError",
                "threadId": thread_id,
            }),
            ThreadHistoryPageRead::ReadError(thread_id) => json!({
                "error": "ProjectionStoreReadError",
                "threadId": thread_id,
            }),
            ThreadHistoryPageRead::HandBack => return "hand back".to_owned(),
        };
        serde_json::to_string(&value).unwrap()
    }

    /// Reads each page of the golden walk: the first from the recorded cursor, every later one
    /// from the cursor this port gave, which must be the cursor Node gave.
    fn check(connection: &Connection, case: &str) {
        let golden = golden(case);
        let thread_id = golden["threadId"].as_str().unwrap();
        let through_entry_id = golden.get("throughEntryId").and_then(Value::as_str);
        let conversation_only = golden.get("conversationOnly") == Some(&Value::Bool(true));
        let work_mode = match golden.get("workMode").and_then(Value::as_str) {
            None => None,
            Some("deferred") => Some(HistoryWorkMode::Deferred),
            Some("work") => Some(HistoryWorkMode::Work),
            Some(other) => panic!("work mode {other}"),
        };
        let pages = golden["pages"].as_array().unwrap();
        let mut cursor = pages[0]["cursor"].as_str().unwrap().to_owned();
        for (index, entry) in pages.iter().enumerate() {
            assert_eq!(
                cursor,
                entry["cursor"].as_str().unwrap(),
                "{case} cursor {index}"
            );
            let read = get_thread_history_page(
                connection,
                &ThreadHistoryPageRequest {
                    thread_id,
                    cursor: &cursor,
                    through_entry_id,
                    conversation_only,
                    work_mode,
                },
            )
            .unwrap();
            let output = node_output(read);
            assert_eq!(
                output,
                serde_json::to_string(&entry["page"]).unwrap(),
                "{case} page {index}"
            );
            if let Some(next) = entry["page"]["nextCursor"].as_str() {
                cursor = next.to_owned();
            }
        }
    }

    #[test]
    fn walks_a_thread_of_user_turns_from_the_newest_page_back() {
        let connection = open();
        check(&connection, "chat");
        check(&connection, "chat_conversation");
        check(&connection, "chat_websocket");
    }

    #[test]
    fn walks_a_thread_without_user_turns_and_keeps_split_interrupt_requests() {
        let connection = open();
        check(&connection, "agent");
        check(&connection, "agent_conversation");
    }

    #[test]
    fn walks_run_forks_through_their_inherited_rows() {
        let connection = open();
        check(&connection, "fork");
        check(&connection, "fork_conversation");
        check(&connection, "fork_two_levels");
        check(&connection, "fork_two_levels_conversation");
        check(&connection, "fork_two_levels_through_source");
    }

    #[test]
    fn jumps_forward_from_the_start_to_target_entries() {
        let connection = open();
        for target in [
            "message_item_chat_1_user",
            "message_item_chat_5_user",
            "item_chat_12_cmd",
            "message_item_chat_24_user",
            "item_chat_30_wake",
            "message_item_chat_44_answer",
            "item_chat_1_user",
        ] {
            check(&connection, &format!("chat_through_{target}"));
            check(&connection, &format!("chat_through_{target}_conversation"));
        }
    }

    #[test]
    fn folds_deferred_work_and_reads_each_folded_group() {
        let connection = open();
        check(&connection, "work_deferred");
        check(&connection, "work_deferred_conversation");
        check(&connection, "work_plain");
        check(&connection, "work_group_1");
        check(&connection, "work_group_2");
    }

    #[test]
    fn answers_the_rows_the_wire_projection_trims() {
        check(&open_world(WIRE), "wire");
        check(&open_world(WORK), "inline");
    }

    /// Each read changes rows first; its pages list only the ids of their items.
    fn check_changed(case: &str) {
        for read in golden(case).as_array().unwrap() {
            let connection = open();
            for statement in read["statements"].as_array().unwrap() {
                connection
                    .execute_batch(statement.as_str().unwrap())
                    .unwrap();
            }
            for (index, entry) in read["pages"].as_array().unwrap().iter().enumerate() {
                let mut page = get_thread_history_page(
                    &connection,
                    &ThreadHistoryPageRequest {
                        thread_id: read["threadId"].as_str().unwrap(),
                        cursor: entry["cursor"].as_str().unwrap(),
                        through_entry_id: None,
                        conversation_only: false,
                        work_mode: None,
                    },
                )
                .unwrap();
                if let ThreadHistoryPageRead::Page(page) = &mut page {
                    for row in page["items"].as_array_mut().unwrap() {
                        *row = row["sourceItemId"].take();
                    }
                }
                assert_eq!(
                    node_output(page),
                    entry["page"].to_string(),
                    "{case} page {index}"
                );
            }
        }
    }

    #[test]
    fn cuts_a_page_at_the_byte_node_cuts_it() {
        check_changed("byte_budget");
    }

    /// Node answers an ordinary thread from a window when the cursor is on an item, and fails it
    /// when the cursor is past the end. A fork fails under its own id, not its source's.
    #[test]
    fn leaves_an_unreadable_run_to_node_unless_the_thread_is_a_fork() {
        let mut answers = Vec::new();
        for read in golden("unreadable_run").as_array().unwrap() {
            let connection = open();
            for statement in read["statements"].as_array().unwrap() {
                assert_eq!(
                    connection.execute(statement.as_str().unwrap(), []).unwrap(),
                    1
                );
            }
            let thread_id = read["threadId"].as_str().unwrap();
            let node = &read["pages"][0];
            let page = get_thread_history_page(
                &connection,
                &ThreadHistoryPageRequest {
                    thread_id,
                    cursor: node["cursor"].as_str().unwrap(),
                    through_entry_id: None,
                    conversation_only: false,
                    work_mode: None,
                },
            )
            .unwrap();
            assert!(connection.is_autocommit());
            let node_answers = node["page"]["error"].is_null();
            if matches!(thread_id, "hf1" | "hf2") {
                assert_eq!(node_output(page), node["page"].to_string());
            } else {
                assert_eq!(page, ThreadHistoryPageRead::HandBack);
            }
            answers.push((thread_id.to_owned(), node_answers));
        }
        assert_eq!(
            answers,
            [
                ("chat", true),
                ("chat", false),
                ("hwork", true),
                ("hf1", false),
                ("hf2", false),
            ]
            .map(|(thread_id, answers)| (thread_id.to_owned(), answers))
        );
    }

    #[test]
    fn fails_only_the_page_that_holds_an_unreadable_row() {
        check_changed("unreadable_row");
    }

    #[test]
    fn fails_like_node() {
        let connection = open();
        check(&connection, "missing_thread");
        check(&connection, "deleted_thread");
        check(&connection, "invalid_cursor");
        check(&connection, "work_without_anchor_row");
    }

    #[test]
    fn hands_back_cursors_node_decodes_leniently() {
        let connection = open();
        for cursor in ["bad+cursor", "YQ==", "abcde"] {
            let read = get_thread_history_page(
                &connection,
                &ThreadHistoryPageRequest {
                    thread_id: "chat",
                    cursor,
                    through_entry_id: None,
                    conversation_only: false,
                    work_mode: None,
                },
            )
            .unwrap();
            assert_eq!(read, ThreadHistoryPageRead::HandBack, "{cursor}");
        }
    }

    #[test]
    fn half_an_emoji_in_an_item_or_a_subagent_is_read_by_value() {
        let connection = open();
        let golden = golden("chat");
        let pages = || -> Vec<ThreadHistoryPageRead> {
            let pages = golden["pages"].as_array().unwrap().iter();
            let read = |entry: &Value| {
                let request = ThreadHistoryPageRequest {
                    thread_id: "chat",
                    cursor: entry["cursor"].as_str().unwrap(),
                    through_entry_id: None,
                    conversation_only: false,
                    work_mode: None,
                };
                get_thread_history_page(&connection, &request).unwrap()
            };
            pages.map(read).collect()
        };
        let edit = |from: &str, to: &str| {
            for table in ["turn_items", "subagents"] {
                let sql = format!(
                    "UPDATE orchestration_v2_projection_{table}
                     SET payload_json = replace(payload_json, ?1, ?2)"
                );
                connection.execute(&sql, [from, to]).unwrap();
            }
        };
        edit(r#""text":""#, r#""text":"\ud83d"#);
        edit(r#""prompt":""#, r#""prompt":"\ud83d"#);
        let cut = pages();
        assert!(
            cut.iter()
                .all(|page| matches!(page, ThreadHistoryPageRead::Page(_)))
        );
        edit(r"\ud83d", "\u{fffd}");
        assert_eq!(cut, pages());
    }
}
