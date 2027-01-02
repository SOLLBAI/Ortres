//! `ProjectionStoreV2.getTimelinePage(threadId, options)` (`ProjectionStore.ts` in
//! `apps/server/src/orchestration-v2`): the page of a thread's visible timeline that guest shares
//! (`{ itemId,
//! limit: 1 }`, `{ attachmentId, limit: 1 }`) and the orchestrator MCP (`afterPosition`,
//! `beforePosition`, `view`, `itemId`) read.
//!
//! Like Node, a page comes from one of two reads:
//!
//! - `openLocalTimeline` + `readLocalTimelinePage` + `matchLocalTimelineRows`, for a thread that is
//!   not a run fork when there is no `attachmentId`: only the rows from the start position to the
//!   page end are read, and positions come from counting the rows before them less the rows a
//!   rolled-back run, a held queued turn or a replaced attempt's stop result hides. A backward
//!   page reads forward from ever earlier starts.
//! - the full timeline index (`readSnapshotTimelineIndex` / `readTimelineIndex`), for run forks
//!   (whose rows come from their sources) and attachment lookups.
//!
//! Node also takes the full index when it has one cached for the thread's current snapshot
//! (`timelineIndexes`, filled by attachment lookups and history pages). This port has no such
//! cache, so it reads as Node does with a cold cache. The two reads give the same page for every
//! walk the goldens record; they differ only on empty pages at or past the ends, on `limit: 0`
//! backward pages, and on `hasMore` of an `itemId` lookup that also passes `beforePosition`
//! (`timeline_page.mts` prints the cases where they differ).
//!
//! Rows are decoded only for the page, with the O49a codec: a row Node's decode rejects fails the
//! read with `ProjectionStoreReadError` (with the id of the thread that holds it), a row the codec
//! hands back hands the read back. Only the orchestrator makes this read, so it takes rows by
//! value. Options outside what the local read accepts (a limit or position that is not a safe
//! integer, or a negative limit), whose `slice` arithmetic is not ported, hand back too.

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value};

use crate::control_reads::decode_thread_row;
use crate::projection_run_payloads::{
    ProjectionPayload, decode_run_attempt_payload, decode_run_payload,
};
use crate::thread_projection::{
    CanonicalProjection, Outcome, ReadProjection, THREAD_SQL, TurnItemVisibility, decode_all,
    inherited_run_fork, local_visible_turn_items, payloads, str_field,
};
use crate::thread_projection_fork::build_visible_turn_items;
use crate::turn_item_payload::{TurnItemPayload, decode_turn_item_payload};

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `ProjectionTimelinePageOptions["view"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineView {
    Messages,
    Activity,
}

/// `ProjectionTimelinePageOptions`. Positions and the limit are JS numbers; `beforePosition` may
/// be `f64::INFINITY`, as the orchestrator MCP passes it for the newest page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimelinePageOptions {
    pub after_position: Option<f64>,
    pub before_position: Option<f64>,
    pub item_id: Option<String>,
    pub attachment_id: Option<String>,
    pub view: Option<TimelineView>,
    pub limit: f64,
}

/// `ProjectionTimelinePage`, its items encoded as `OrchestrationV2ProjectedTurnItem`.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelinePage {
    pub items: Vec<Value>,
    pub total_items: i64,
    pub has_more: bool,
    pub has_earlier: bool,
}

impl TimelinePage {
    /// `{ items, totalItems, hasMore, hasEarlier }`.
    pub fn into_json(self) -> Value {
        let mut out = Map::new();
        out.insert("items".into(), Value::Array(self.items));
        out.insert("totalItems".into(), Value::from(self.total_items));
        out.insert("hasMore".into(), Value::Bool(self.has_more));
        out.insert("hasEarlier".into(), Value::Bool(self.has_earlier));
        Value::Object(out)
    }
}

/// What `getTimelinePage(threadId, options)` gives.
#[derive(Debug, Clone, PartialEq)]
pub enum TimelinePageRead {
    Page(TimelinePage),
    /// `ProjectionStoreThreadNotFoundError` for this thread id.
    ThreadNotFound(String),
    /// `ProjectionStoreReadError` for this thread id.
    ReadError(String),
    /// A row, an option or a case this port does not cover; let Node read it.
    Deferred,
}

/// `beforePosition` once it passed the local read's checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Before {
    At(i64),
    Infinite,
}

impl Before {
    /// `row.position < before`.
    fn above(self, position: i64) -> bool {
        match self {
            Self::At(before) => position < before,
            Self::Infinite => true,
        }
    }
}

/// The options with integer positions.
#[derive(Debug, Clone)]
struct Options {
    after_position: Option<i64>,
    before_position: Option<Before>,
    item_id: Option<String>,
    attachment_id: Option<String>,
    view: Option<TimelineView>,
    limit: i64,
}

fn safe_integer(value: f64) -> Option<i64> {
    // In range, so the cast is exact.
    #[allow(clippy::cast_possible_truncation)]
    (value.is_finite() && value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER)
        .then_some(value as i64)
}

/// The checks `getTimelinePage` makes before it opens the local timeline, without the
/// `attachmentId` one. `None` for options only the full index takes: this port hands them back.
fn integer_options(options: &TimelinePageOptions) -> Option<Options> {
    let limit = safe_integer(options.limit).filter(|limit| *limit >= 0)?;
    let after_position = match options.after_position {
        None => None,
        Some(after) => Some(safe_integer(after)?),
    };
    let before_position = match options.before_position {
        None => None,
        Some(before) if before == f64::INFINITY => Some(Before::Infinite),
        Some(before) => Some(Before::At(safe_integer(before)?)),
    };
    Some(Options {
        after_position,
        before_position,
        item_id: options.item_id.clone(),
        attachment_id: options.attachment_id.clone(),
        view: options.view,
        limit,
    })
}

/// A page row before its payload is read: `TimelineIndexRow & { position }`. A synthetic row
/// carries the fork marker it shows.
#[derive(Debug, Clone)]
struct PageRow {
    position: i64,
    visibility: String,
    source_thread_id: String,
    source_item_id: String,
    synthetic: Option<Value>,
}

struct Selected {
    page: Vec<PageRow>,
    total_items: i64,
    has_more: bool,
    has_earlier: bool,
}

enum Lookup<T> {
    Found(T),
    NotFound(String),
    ReadError(String),
    Deferred,
}

/// `getTimelinePage(threadId, options)`.
pub fn get_timeline_page(
    connection: &Connection,
    thread_id: &str,
    options: &TimelinePageOptions,
) -> rusqlite::Result<TimelinePageRead> {
    let Some(options) = integer_options(options) else {
        return Ok(TimelinePageRead::Deferred);
    };
    let local = if options.attachment_id.is_none() {
        match open_local_timeline(connection, thread_id)? {
            Lookup::Found(local) => local,
            Lookup::NotFound(id) => return Ok(TimelinePageRead::ThreadNotFound(id)),
            Lookup::ReadError(id) => return Ok(TimelinePageRead::ReadError(id)),
            Lookup::Deferred => return Ok(TimelinePageRead::Deferred),
        }
    } else {
        None
    };
    let selected = match local {
        Some(local) => read_local_timeline_page(connection, &local, &options)?,
        None => match read_whole_timeline_page(connection, thread_id, &options)? {
            Lookup::Found(selected) => selected,
            Lookup::NotFound(id) => return Ok(TimelinePageRead::ThreadNotFound(id)),
            Lookup::ReadError(id) => return Ok(TimelinePageRead::ReadError(id)),
            Lookup::Deferred => return Ok(TimelinePageRead::Deferred),
        },
    };

    let mut items = Vec::with_capacity(selected.page.len());
    for row in selected.page {
        let item = match row.synthetic {
            Some(marker) => marker,
            None => {
                let payload = query(
                    connection,
                    PAGE_PAYLOAD_SQL,
                    &[
                        ("thread_id", text(&row.source_thread_id)),
                        ("item_id", text(&row.source_item_id)),
                    ],
                    |row| row.get::<_, String>(0),
                )?;
                // "Timeline item disappeared during snapshot".
                let Some(payload) = payload.into_iter().next() else {
                    return Ok(TimelinePageRead::ReadError(thread_id.to_owned()));
                };
                match decode_turn_item_payload(&payload) {
                    TurnItemPayload::Item(item) | TurnItemPayload::ByValue(item) => item,
                    TurnItemPayload::Rejected => {
                        return Ok(TimelinePageRead::ReadError(row.source_thread_id));
                    }
                    TurnItemPayload::Deferred => return Ok(TimelinePageRead::Deferred),
                }
            }
        };
        items.push(projected_turn_item_at(
            row.position,
            &row.visibility,
            row.source_thread_id,
            row.source_item_id,
            item,
        ));
    }
    Ok(TimelinePageRead::Page(TimelinePage {
        items,
        total_items: selected.total_items,
        has_more: selected.has_more,
        has_earlier: selected.has_earlier,
    }))
}

fn projected_turn_item_at(
    position: i64,
    visibility: &str,
    source_thread_id: String,
    source_item_id: String,
    item: Value,
) -> Value {
    let mut row = Map::new();
    row.insert("position".into(), Value::from(position));
    row.insert("visibility".into(), Value::String(visibility.into()));
    row.insert("sourceThreadId".into(), Value::String(source_thread_id));
    row.insert("sourceItemId".into(), Value::String(source_item_id));
    row.insert("item".into(), item);
    Value::Object(row)
}

const PAGE_PAYLOAD_SQL: &str = "SELECT item.payload_json
FROM orchestration_v2_projection_turn_items AS item
WHERE item.thread_id = :thread_id AND item.turn_item_id = :item_id";

// ---------------------------------------------------------------------------------------------
// SQL helpers

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

fn ids_json<'a>(ids: impl IntoIterator<Item = &'a str>) -> SqlValue {
    SqlValue::Text(Value::from(ids.into_iter().collect::<Vec<_>>()).to_string())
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

/// The columns of a `TimelineIndexItem` this read uses: what visibility, fork inheritance and the
/// page need. Node's index reads also extract `createdBy` and `messageId`, so a payload SQLite
/// can not parse fails here as it does there.
const INDEX_COLUMNS: &str = "item.turn_item_id, item.thread_id, item.run_id, item.node_id,
  item.type, item.ordinal,
  CASE WHEN item.type = 'user_message' THEN json_extract(item.payload_json, '$.inputIntent') END AS input_intent,
  CASE WHEN item.type = 'user_message' THEN json_extract(item.payload_json, '$.createdBy') END AS created_by,
  CASE WHEN item.type IN ('user_message', 'assistant_message') THEN json_extract(item.payload_json, '$.messageId') END AS message_id";

/// One `TimelineIndexItem`, as the JSON the visibility and fork helpers read. It never has the
/// fork marker's `targetThreadId`.
fn index_item(row: &Row<'_>) -> rusqlite::Result<Value> {
    let mut item = Map::new();
    item.insert("id".into(), Value::String(row.get(0)?));
    item.insert("threadId".into(), Value::String(row.get(1)?));
    let nullable = |value: Option<String>| value.map_or(Value::Null, Value::String);
    item.insert("runId".into(), nullable(row.get(2)?));
    item.insert("nodeId".into(), nullable(row.get(3)?));
    item.insert("type".into(), Value::String(row.get(4)?));
    item.insert("ordinal".into(), Value::from(row.get::<_, i64>(5)?));
    match row.get::<_, SqlValue>(6)? {
        SqlValue::Null => {}
        SqlValue::Text(intent) => {
            item.insert("inputIntent".into(), Value::String(intent));
        }
        // Not a string, so never `queued_turn`.
        _ => {
            item.insert("inputIntent".into(), Value::Bool(false));
        }
    }
    Ok(Value::Object(item))
}

fn item_ordinal(item: &Value) -> i64 {
    item.get("ordinal").and_then(Value::as_i64).unwrap_or(0)
}

fn item_id(item: &Value) -> &str {
    str_field(item, "id").unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// openLocalTimeline

const OWN_ROWS_ONLY_SQL: &str = "SELECT 1 FROM orchestration_v2_projection_threads
WHERE thread_id = :thread_id
  AND NOT (json_extract(payload_json, '$.forkedFrom.type') IS 'run'
    AND json_extract(payload_json, '$.lineage.sideChat') IS NOT 1)";

const HIDING_RUNS_SQL: &str = "SELECT run_id AS id, status FROM orchestration_v2_projection_runs
WHERE thread_id = :thread_id
  AND (status IN ('rolled_back', 'queued')
    OR (status = 'cancelled' AND json_extract(payload_json, '$.startedAt') IS NULL))";

const SUPERSEDED_SQL: &str = "SELECT run_id AS runId, root_node_id AS rootNodeId, status
FROM orchestration_v2_projection_run_attempts
WHERE thread_id = :thread_id AND status = 'superseded'";

const STOP_REQUESTS_SQL: &str = "SELECT DISTINCT run_id FROM orchestration_v2_projection_turn_items
WHERE thread_id = :thread_id AND type = 'run_interrupt_request'";

const CANDIDATE_COLUMNS: &str = "item.turn_item_id, item.run_id, item.node_id, item.type,
  item.ordinal, CASE WHEN item.type = 'user_message'
    THEN json_extract(item.payload_json, '$.inputIntent') END AS input_intent";

/// `DEFERRED_WORK_ITEM_TYPES`, the types the conversation index leaves out.
const CONVERSATION_INDEX_EXCLUDED_TYPES: &str = "('command_execution', 'reasoning', 'file_change', 'file_search', 'web_search', 'dynamic_tool')";

/// A row `openLocalTimeline` found hidden.
struct HiddenRow {
    turn_item_id: String,
    ordinal: i64,
}

/// What `openLocalTimeline` returns: the visibility of the thread's rows and its hidden rows.
struct LocalTimeline {
    thread_id: String,
    visibility: TurnItemVisibility,
    hidden: Vec<HiddenRow>,
}

/// `openLocalTimeline(threadId)`. `Found(None)` when the full index answers instead: the thread
/// is a run fork (its rows come from other threads) or is not stored.
fn open_local_timeline(
    connection: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Lookup<Option<LocalTimeline>>> {
    let thread_param = [("thread_id", text(thread_id))];
    // Checked in SQL, so a fork loads no runs and no thread here before the full index does.
    if query(connection, OWN_ROWS_ONLY_SQL, &thread_param, |_| Ok(()))?.is_empty() {
        return Ok(Lookup::Found(None));
    }
    // `getThreadRecords(threadId, [])`: the thread alone.
    let Some(thread_row) = payloads(connection, THREAD_SQL, thread_id)?
        .into_iter()
        .next()
    else {
        return Ok(Lookup::Found(None));
    };
    let thread = match decode_thread_row(&thread_row) {
        ProjectionPayload::Row(thread) | ProjectionPayload::ByValue(thread) => thread,
        ProjectionPayload::Rejected => return Ok(Lookup::ReadError(thread_id.to_owned())),
        ProjectionPayload::Deferred => return Ok(Lookup::Deferred),
    };
    if inherited_run_fork(&thread).is_some() {
        return Ok(Lookup::Found(None));
    }

    // Only these runs and attempts can hide rows, and their columns are all visibility reads.
    let hiding_runs = query(connection, HIDING_RUNS_SQL, &thread_param, |row| {
        let mut run = Map::new();
        run.insert("id".into(), Value::String(row.get(0)?));
        run.insert("status".into(), Value::String(row.get(1)?));
        Ok(Value::Object(run))
    })?;
    let superseded = query(connection, SUPERSEDED_SQL, &thread_param, |row| {
        let mut attempt = Map::new();
        attempt.insert("runId".into(), Value::String(row.get(0)?));
        attempt.insert(
            "rootNodeId".into(),
            row.get::<_, Option<String>>(1)?
                .map_or(Value::Null, Value::String),
        );
        attempt.insert("status".into(), Value::String(row.get(2)?));
        Ok(Value::Object(attempt))
    })?;
    let stop_requests: Vec<Option<String>> = if superseded.is_empty() {
        Vec::new()
    } else {
        query(connection, STOP_REQUESTS_SQL, &thread_param, |row| {
            row.get::<_, Option<String>>(0)
        })?
    };
    let stop_items: Vec<Value> = stop_requests
        .iter()
        .map(|run_id| {
            let mut item = Map::new();
            item.insert("type".into(), Value::String("run_interrupt_request".into()));
            item.insert(
                "runId".into(),
                run_id.clone().map_or(Value::Null, Value::String),
            );
            item.insert("nodeId".into(), Value::Null);
            Value::Object(item)
        })
        .collect();
    let visibility = TurnItemVisibility::new(&hiding_runs, &superseded, &stop_items);

    // Every row of a rolled-back run, the queued turn of a queued run or a cancelled one that
    // never started, and the stop result of a replaced attempt.
    let stopped_runs: HashSet<Option<&str>> = stop_requests.iter().map(Option::as_deref).collect();
    let runs_with_status = |statuses: &[&str]| -> Vec<String> {
        hiding_runs
            .iter()
            .filter(|run| str_field(run, "status").is_some_and(|status| statuses.contains(&status)))
            .filter_map(|run| str_field(run, "id").map(str::to_owned))
            .collect()
    };
    let rolled_back = runs_with_status(&["rolled_back"]);
    let held_input = runs_with_status(&["queued", "cancelled"]);
    let mut steered: Vec<String> = Vec::new();
    for attempt in &superseded {
        let Some(run_id) = str_field(attempt, "runId") else {
            continue;
        };
        if !steered.iter().any(|known| known == run_id)
            && !stopped_runs.contains(&Some(run_id))
            && !rolled_back.iter().any(|known| known == run_id)
        {
            steered.push(run_id.to_owned());
        }
    }
    let candidate = |row: &Row<'_>| -> rusqlite::Result<(String, Value)> {
        let turn_item_id: String = row.get(0)?;
        let mut item = Map::new();
        item.insert("type".into(), Value::String(row.get(3)?));
        item.insert("runId".into(), Value::String(row.get(1)?));
        item.insert(
            "nodeId".into(),
            row.get::<_, Option<String>>(2)?
                .map_or(Value::Null, Value::String),
        );
        item.insert("ordinal".into(), Value::from(row.get::<_, i64>(4)?));
        if let Some(intent) = row.get::<_, Option<SqlValue>>(5)? {
            item.insert(
                "inputIntent".into(),
                match intent {
                    SqlValue::Text(intent) => Value::String(intent),
                    _ => Value::Bool(false),
                },
            );
        }
        Ok((turn_item_id, Value::Object(item)))
    };
    let mut candidates = Vec::new();
    if !rolled_back.is_empty() {
        candidates.extend(query(
            connection,
            &format!(
                "SELECT {CANDIDATE_COLUMNS}
FROM json_each(:rolled_back) AS wanted
CROSS JOIN orchestration_v2_projection_turn_items AS item
  INDEXED BY orchestration_v2_projection_turn_items_thread_run_idx
  ON item.thread_id = :thread_id AND item.run_id = wanted.value"
            ),
            &[
                ("thread_id", text(thread_id)),
                (
                    "rolled_back",
                    ids_json(rolled_back.iter().map(String::as_str)),
                ),
            ],
            candidate,
        )?);
    }
    if held_input.len() + steered.len() > 0 {
        candidates.extend(query(
            connection,
            &format!(
                "SELECT {CANDIDATE_COLUMNS}
FROM orchestration_v2_projection_turn_items AS item
  INDEXED BY orchestration_v2_projection_turn_items_conversation_idx
WHERE item.thread_id = :thread_id
  AND item.type NOT IN {CONVERSATION_INDEX_EXCLUDED_TYPES}
  AND ((item.type = 'user_message'
      AND item.run_id IN (SELECT value FROM json_each(:held_input)))
    OR (item.type = 'run_interrupt_result'
      AND item.run_id IN (SELECT value FROM json_each(:steered))))"
            ),
            &[
                ("thread_id", text(thread_id)),
                (
                    "held_input",
                    ids_json(held_input.iter().map(String::as_str)),
                ),
                ("steered", ids_json(steered.iter().map(String::as_str))),
            ],
            candidate,
        )?);
    }
    let hidden = candidates
        .into_iter()
        .filter(|(_, item)| !visibility.is_visible(item))
        .map(|(turn_item_id, item)| HiddenRow {
            turn_item_id,
            ordinal: item_ordinal(&item),
        })
        .collect();
    Ok(Lookup::Found(Some(LocalTimeline {
        thread_id: thread_id.to_owned(),
        visibility,
        hidden,
    })))
}

const COUNT_BEFORE_SQL: &str =
    "SELECT COUNT(*) AS count FROM orchestration_v2_projection_turn_items
WHERE thread_id = :thread_id AND (ordinal, turn_item_id) < (:ordinal, :item_id)";

impl LocalTimeline {
    /// `visibleBefore(ordinal, itemId = "")`: the visible rows that sort before the given ordinal
    /// and item id.
    fn visible_before(
        &self,
        connection: &Connection,
        ordinal: i64,
        item_id: &str,
    ) -> rusqlite::Result<i64> {
        let count = query(
            connection,
            COUNT_BEFORE_SQL,
            &[
                ("thread_id", text(&self.thread_id)),
                ("ordinal", SqlValue::Integer(ordinal)),
                ("item_id", text(item_id)),
            ],
            |row| row.get::<_, i64>(0),
        )?
        .first()
        .copied()
        .unwrap_or(0);
        // `Buffer.compare` of the UTF-8 bytes, which is `str`'s order.
        let hidden_before = self
            .hidden
            .iter()
            .filter(|row| {
                row.ordinal < ordinal
                    || (row.ordinal == ordinal && row.turn_item_id.as_str() < item_id)
            })
            .count();
        Ok(count - to_i64(hidden_before))
    }

    /// `read(where, limit)`: `readTimelineWindow(threadId, false, where, limit)`.
    fn read(
        &self,
        connection: &Connection,
        condition: &str,
        params: &[(&str, SqlValue)],
        limit: Option<i64>,
    ) -> rusqlite::Result<Vec<Value>> {
        let limit_clause = if limit.is_some() { "LIMIT :limit" } else { "" };
        let sql = format!(
            "SELECT {INDEX_COLUMNS}
FROM orchestration_v2_projection_turn_items AS item
WHERE item.thread_id = :thread_id {condition}
ORDER BY item.ordinal ASC, item.turn_item_id ASC {limit_clause}"
        );
        let mut bound: Vec<(&str, SqlValue)> = vec![("thread_id", text(&self.thread_id))];
        bound.extend(params.iter().cloned());
        if let Some(limit) = limit {
            bound.push(("limit", SqlValue::Integer(limit)));
        }
        query(connection, &sql, &bound, index_item)
    }
}

fn to_i64(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

// ---------------------------------------------------------------------------------------------
// matchLocalTimelineRows and readLocalTimelinePage

const MESSAGE_TYPES: &str = "('user_message', 'assistant_message', 'proposed_plan')";

const START_SQL: &str = "SELECT ordinal FROM orchestration_v2_projection_turn_items
WHERE thread_id = :thread_id
ORDER BY ordinal ASC, turn_item_id ASC LIMIT 1 OFFSET :offset";

const SPAN_SQL: &str = "SELECT turn_item_id FROM orchestration_v2_projection_turn_items
WHERE thread_id = :thread_id AND ordinal >= :start AND ordinal <= :last
ORDER BY ordinal ASC, turn_item_id ASC";

const TOTAL_SQL: &str = "SELECT COUNT(*) AS count FROM orchestration_v2_projection_turn_items
WHERE thread_id = :thread_id";

/// A local row with its position in the full visible index.
struct LocalRow {
    position: i64,
    item: Value,
}

impl LocalRow {
    fn into_page_row(self) -> PageRow {
        PageRow {
            position: self.position,
            visibility: "local".into(),
            source_thread_id: str_field(&self.item, "threadId")
                .unwrap_or_default()
                .to_owned(),
            source_item_id: item_id(&self.item).to_owned(),
            synthetic: None,
        }
    }
}

/// `matchLocalTimelineRows(local, options, totalItems)`: the rows `getTimelinePage` matches, cut
/// after the first `limit + 1`, with their positions in the full visible index, and whether
/// matches exist before them.
fn match_local_timeline_rows(
    connection: &Connection,
    local: &LocalTimeline,
    options: &Options,
    total_items: i64,
) -> rusqlite::Result<(Vec<LocalRow>, bool)> {
    if let Some(wanted) = &options.item_id {
        let found: Vec<Value> = local
            .read(
                connection,
                "AND item.turn_item_id = :item_id",
                &[("item_id", text(wanted))],
                None,
            )?
            .into_iter()
            .filter(|item| local.visibility.is_visible(item))
            .collect();
        let mut matching = Vec::with_capacity(found.len());
        for item in found {
            let position = local.visible_before(connection, item_ordinal(&item), item_id(&item))?;
            matching.push(LocalRow { position, item });
        }
        return Ok((matching, false));
    }
    let after_position = options.after_position.unwrap_or(-1);
    let first_position = after_position.saturating_add(1).max(0);
    // The row at this raw offset sorts at or before the first wanted row: hidden rows only push
    // visible rows to later offsets.
    let starts = query(
        connection,
        START_SQL,
        &[
            ("thread_id", text(&local.thread_id)),
            ("offset", SqlValue::Integer(first_position)),
        ],
        |row| row.get::<_, i64>(0),
    )?;
    let Some(start) = starts.first().copied() else {
        return Ok((Vec::new(), false));
    };
    let base = local.visible_before(connection, start, "")?;
    let hidden_after = to_i64(
        local
            .hidden
            .iter()
            .filter(|row| row.ordinal >= start)
            .count(),
    );
    let messages_only = options.view != Some(TimelineView::Activity);
    let limit = first_position
        .saturating_sub(base)
        .saturating_add(options.limit.min(total_items))
        .saturating_add(1)
        .saturating_add(hidden_after);
    let condition = if messages_only {
        format!("AND item.ordinal >= :start AND item.type IN {MESSAGE_TYPES}")
    } else {
        "AND item.ordinal >= :start".to_owned()
    };
    let candidates: Vec<Value> = local
        .read(
            connection,
            &condition,
            &[("start", SqlValue::Integer(start))],
            Some(limit),
        )?
        .into_iter()
        .filter(|item| local.visibility.is_visible(item))
        .collect();
    let mut positions: HashMap<String, i64> = HashMap::new();
    if let Some(last) = candidates.last().filter(|_| messages_only) {
        let hidden_ids: HashSet<&str> = local
            .hidden
            .iter()
            .map(|row| row.turn_item_id.as_str())
            .collect();
        let span = query(
            connection,
            SPAN_SQL,
            &[
                ("thread_id", text(&local.thread_id)),
                ("start", SqlValue::Integer(start)),
                ("last", SqlValue::Integer(item_ordinal(last))),
            ],
            |row| row.get::<_, String>(0),
        )?;
        for turn_item_id in span {
            if !hidden_ids.contains(turn_item_id.as_str()) {
                let position = base + to_i64(positions.len());
                positions.insert(turn_item_id, position);
            }
        }
    }
    let row_count = candidates.len();
    let matching: Vec<LocalRow> = candidates
        .into_iter()
        .enumerate()
        .map(|(offset, item)| {
            let position = if messages_only {
                positions.get(item_id(&item)).copied().unwrap_or(-1)
            } else {
                base + to_i64(offset)
            };
            LocalRow { position, item }
        })
        .filter(|row| row.position > after_position)
        .collect();
    // At most `hidden.length` of the first matches before the start are hidden.
    let has_earlier = matching.len() < row_count
        || (base > 0
            && (!messages_only
                || local
                    .read(
                        connection,
                        &format!("AND item.ordinal < :start AND item.type IN {MESSAGE_TYPES}"),
                        &[("start", SqlValue::Integer(start))],
                        Some(to_i64(local.hidden.len()) + 1),
                    )?
                    .iter()
                    .any(|item| local.visibility.is_visible(item))));
    Ok((matching, has_earlier))
}

/// `readLocalTimelinePage(local, options)`. A backward page reads forward from ever earlier
/// starts until it holds `limit` matches or reaches `afterPosition`.
fn read_local_timeline_page(
    connection: &Connection,
    local: &LocalTimeline,
    options: &Options,
) -> rusqlite::Result<Selected> {
    let total = query(
        connection,
        TOTAL_SQL,
        &[("thread_id", text(&local.thread_id))],
        |row| row.get::<_, i64>(0),
    )?
    .first()
    .copied()
    .unwrap_or(0);
    let total_items = total - to_i64(local.hidden.len());
    let limit = usize::try_from(options.limit).unwrap_or(usize::MAX);
    let before_position = match options.before_position {
        Some(before) if options.item_id.is_none() => before,
        _ => {
            let (matching, has_earlier) =
                match_local_timeline_rows(connection, local, options, total_items)?;
            let has_more = matching.len() > limit;
            return Ok(Selected {
                page: matching
                    .into_iter()
                    .take(limit)
                    .map(LocalRow::into_page_row)
                    .collect(),
                total_items,
                has_more,
                has_earlier,
            });
        }
    };
    let after_position = options.after_position.unwrap_or(-1);
    let end = match before_position {
        Before::At(before) => before.min(total_items),
        Before::Infinite => total_items,
    };
    let mut span = options.limit.max(1);
    loop {
        // The `span` positions before `end` hold at most `span` matches, so a forward read of
        // `span + 1` from the start holds all of them and shows whether any follow.
        let from = after_position.max(end.saturating_sub(span).saturating_sub(1));
        let read_options = Options {
            after_position: Some(from),
            limit: span,
            ..options.clone()
        };
        let (matching, read_has_earlier) =
            match_local_timeline_rows(connection, local, &read_options, total_items)?;
        let read_count = matching.len();
        let before: Vec<LocalRow> = matching
            .into_iter()
            .filter(|row| row.position < end)
            .collect();
        if before.len() >= limit || from == after_position {
            let before_count = before.len();
            let page: Vec<PageRow> = before
                .into_iter()
                .skip(before_count.saturating_sub(limit))
                .map(LocalRow::into_page_row)
                .collect();
            return Ok(Selected {
                has_more: read_count > before_count,
                has_earlier: read_has_earlier || before_count > page.len(),
                page,
                total_items,
            });
        }
        span = span.saturating_mul(2);
    }
}

// ---------------------------------------------------------------------------------------------
// readTimelineIndex and the full-index page

const RUNS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_runs
WHERE thread_id = ?1
ORDER BY ordinal ASC";

const ATTEMPTS_SQL: &str = "SELECT payload_json
FROM orchestration_v2_projection_run_attempts
WHERE thread_id = ?1
ORDER BY run_id ASC, attempt_ordinal ASC";

/// `getThreadRecords(threadId, ["runs", "attempts"])` and the thread's index rows, as a
/// `CanonicalProjection` whose `turnItems` are the index items and whose other records are empty.
fn read_index_records(
    connection: &Connection,
    thread_id: &str,
) -> rusqlite::Result<Lookup<CanonicalProjection>> {
    let Some(thread_row) = payloads(connection, THREAD_SQL, thread_id)?
        .into_iter()
        .next()
    else {
        return Ok(Lookup::NotFound(thread_id.to_owned()));
    };
    let mut outcome = Outcome::new(true);
    let thread = decode_all(&mut outcome, vec![thread_row], decode_thread_row).pop();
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
    if outcome.rejected {
        return Ok(Lookup::ReadError(thread_id.to_owned()));
    }
    let (Some(thread), false) = (thread, outcome.handed_back) else {
        return Ok(Lookup::Deferred);
    };
    let turn_items = query(
        connection,
        &format!(
            "SELECT {INDEX_COLUMNS}
FROM orchestration_v2_projection_turn_items AS item
WHERE item.thread_id = :thread_id
ORDER BY item.ordinal ASC, item.turn_item_id ASC"
        ),
        &[("thread_id", text(thread_id))],
        index_item,
    )?;
    Ok(Lookup::Found(CanonicalProjection {
        thread,
        runs,
        attempts,
        nodes: Vec::new(),
        subagents: Vec::new(),
        provider_sessions: Vec::new(),
        provider_threads: Vec::new(),
        provider_turns: Vec::new(),
        runtime_requests: Vec::new(),
        messages: Vec::new(),
        plans: Vec::new(),
        turn_items,
        checkpoint_scopes: Vec::new(),
        checkpoints: Vec::new(),
        context_handoffs: Vec::new(),
        context_transfers: Vec::new(),
    }))
}

/// `readTimelineIndex(threadId, seen)`: its `visible` rows are the ones `buildVisibleTurnItems`
/// gives the projection, with index items in place of the payloads. Errors keep the id of the
/// thread whose read failed.
fn read_timeline_index(
    connection: &Connection,
    thread_id: &str,
    seen: &[String],
) -> rusqlite::Result<Lookup<ReadProjection>> {
    let projection = match read_index_records(connection, thread_id)? {
        Lookup::Found(projection) => projection,
        Lookup::NotFound(id) => return Ok(Lookup::NotFound(id)),
        Lookup::ReadError(id) => return Ok(Lookup::ReadError(id)),
        Lookup::Deferred => return Ok(Lookup::Deferred),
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
            return Ok(Lookup::Found(ReadProjection {
                projection,
                visible,
            }));
        }
        Some((Some(source_thread_id), Some(source_run_id))) => (source_thread_id, source_run_id),
        Some(_) => return Ok(Lookup::Deferred),
    };
    if seen.contains(&source_thread_id) {
        let visible = local_visible_turn_items(&projection);
        return Ok(Lookup::Found(ReadProjection {
            projection,
            visible,
        }));
    }
    let mut seen = seen.to_vec();
    seen.push(thread_id.to_owned());
    let source = match read_timeline_index(connection, &source_thread_id, &seen)? {
        Lookup::Found(source) => source,
        Lookup::NotFound(id) => return Ok(Lookup::NotFound(id)),
        Lookup::ReadError(id) => return Ok(Lookup::ReadError(id)),
        Lookup::Deferred => return Ok(Lookup::Deferred),
    };
    let Some(visible) =
        build_visible_turn_items(&projection, &source, &source_thread_id, &source_run_id)
    else {
        return Ok(Lookup::Deferred);
    };
    Ok(Lookup::Found(ReadProjection {
        projection,
        visible,
    }))
}

/// A row of `readTimelineIndex(threadId).visible`, as find-in-thread reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleIndexRow {
    pub source_thread_id: String,
    pub source_item_id: String,
    pub item_type: String,
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisibleIndexRead {
    Rows(Vec<VisibleIndexRow>),
    ThreadNotFound(String),
    ReadError(String),
    Deferred,
}

/// The visible timeline index of a thread with its inherited fork history, in timeline order.
/// It reads no payloads, and makes no transaction of its own.
pub fn read_visible_index(
    connection: &Connection,
    thread_id: &str,
) -> rusqlite::Result<VisibleIndexRead> {
    let index = match read_timeline_index(connection, thread_id, &[])? {
        Lookup::Found(index) => index,
        Lookup::NotFound(id) => return Ok(VisibleIndexRead::ThreadNotFound(id)),
        Lookup::ReadError(id) => return Ok(VisibleIndexRead::ReadError(id)),
        Lookup::Deferred => return Ok(VisibleIndexRead::Deferred),
    };
    let rows = index.visible.iter().map(|row| {
        let item = row.get("item").unwrap_or(&Value::Null);
        VisibleIndexRow {
            source_thread_id: str_field(row, "sourceThreadId")
                .unwrap_or_default()
                .to_owned(),
            source_item_id: str_field(row, "sourceItemId")
                .unwrap_or_default()
                .to_owned(),
            item_type: str_field(item, "type").unwrap_or_default().to_owned(),
            run_id: str_field(item, "runId").map(str::to_owned),
        }
    });
    Ok(VisibleIndexRead::Rows(rows.collect()))
}

const ATTACHMENT_OWNERS_SQL: &str = "SELECT item.thread_id, item.turn_item_id
FROM orchestration_v2_projection_turn_items AS item,
  json_each(item.payload_json, '$.attachments') AS attachment
WHERE item.thread_id IN (SELECT value FROM json_each(:thread_ids))
  AND item.type = 'user_message'
  AND json_extract(attachment.value, '$.id') = :attachment_id";

/// A row of the full index with its position.
struct IndexRow<'a> {
    position: i64,
    row: &'a Value,
}

impl IndexRow<'_> {
    fn field(&self, key: &str) -> &str {
        str_field(self.row, key).unwrap_or_default()
    }

    fn item(&self) -> &Value {
        self.row.get("item").unwrap_or(&Value::Null)
    }

    fn into_page_row(self) -> PageRow {
        let item = self.item();
        // Index items never carry `targetThreadId`; only fork markers, which have no row of
        // their own to read, do (`row.synthetic`, kept when a fork inherits the marker).
        let synthetic = item.get("targetThreadId").is_some().then(|| item.clone());
        PageRow {
            position: self.position,
            visibility: self.field("visibility").to_owned(),
            source_thread_id: self.field("sourceThreadId").to_owned(),
            source_item_id: self.field("sourceItemId").to_owned(),
            synthetic,
        }
    }
}

/// The `whole` read of `getTimelinePage`: the page from the full timeline index.
fn read_whole_timeline_page(
    connection: &Connection,
    thread_id: &str,
    options: &Options,
) -> rusqlite::Result<Lookup<Selected>> {
    let index = match read_timeline_index(connection, thread_id, &[])? {
        Lookup::Found(index) => index,
        Lookup::NotFound(id) => return Ok(Lookup::NotFound(id)),
        Lookup::ReadError(id) => return Ok(Lookup::ReadError(id)),
        Lookup::Deferred => return Ok(Lookup::Deferred),
    };
    let visible = &index.visible;
    let attachment_owners: Option<HashSet<String>> = match &options.attachment_id {
        None => None,
        Some(attachment_id) => {
            let mut thread_ids: Vec<&str> = Vec::new();
            for row in visible {
                let source = str_field(row, "sourceThreadId").unwrap_or_default();
                if !thread_ids.contains(&source) {
                    thread_ids.push(source);
                }
            }
            Some(
                query(
                    connection,
                    ATTACHMENT_OWNERS_SQL,
                    &[
                        ("thread_ids", ids_json(thread_ids)),
                        ("attachment_id", text(attachment_id)),
                    ],
                    |row| {
                        Ok(format!(
                            "{}:{}",
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?
                        ))
                    },
                )?
                .into_iter()
                .collect(),
            )
        }
    };
    let in_view: Vec<IndexRow<'_>> = visible
        .iter()
        .enumerate()
        .map(|(position, row)| IndexRow {
            position: to_i64(position),
            row,
        })
        .filter(|row| match &options.item_id {
            None => {
                options.view == Some(TimelineView::Activity)
                    || matches!(
                        str_field(row.item(), "type"),
                        Some("user_message" | "assistant_message" | "proposed_plan")
                    )
            }
            Some(wanted) => row.field("sourceItemId") == wanted,
        })
        .filter(|row| {
            attachment_owners.as_ref().is_none_or(|owners| {
                owners.contains(&format!(
                    "{}:{}",
                    row.field("sourceThreadId"),
                    row.field("sourceItemId")
                ))
            })
        })
        .collect();
    let after_position = options.after_position.unwrap_or(-1);
    let before = options.before_position.unwrap_or(Before::Infinite);
    let first_in_view = in_view.first().map(|row| row.position);
    let last_in_view = in_view.last().map(|row| row.position);
    let matching: Vec<IndexRow<'_>> = if options.item_id.is_none() {
        in_view
            .into_iter()
            .filter(|row| row.position > after_position && before.above(row.position))
            .collect()
    } else {
        in_view
    };
    let limit = usize::try_from(options.limit).unwrap_or(usize::MAX);
    let matching_count = matching.len();
    let page: Vec<IndexRow<'_>> = if options.before_position.is_none() {
        matching.into_iter().take(limit).collect()
    } else {
        matching
            .into_iter()
            .skip(matching_count.saturating_sub(limit))
            .collect()
    };
    let page_start = page
        .first()
        .map_or(after_position.saturating_add(1), |row| row.position);
    let has_more = match options.before_position {
        None => matching_count > page.len(),
        Some(before) => !before.above(last_in_view.unwrap_or(-1)),
    };
    let has_earlier = first_in_view.is_some_and(|first| first < page_start);
    Ok(Lookup::Found(Selected {
        page: page.into_iter().map(IndexRow::into_page_row).collect(),
        total_items: to_i64(visible.len()),
        has_more,
        has_earlier,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    // Recorded by `rust/fixtures/golden/thread_projection/timeline_page.mts`: the DDL of a
    // database built by the real migrations, the world's rows, and each step of Node's
    // `getTimelinePage(threadId, options)` as `{ options, result }`.
    const SCHEMA: &str = include_str!("../../../fixtures/golden/thread_projection/schema.sql");
    const TIMELINE: &str = include_str!("../../../fixtures/golden/thread_projection/timeline.sql");

    fn open() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(TIMELINE).unwrap();
        connection
    }

    fn steps(name: &str) -> Vec<Value> {
        let path = format!(
            "{}/../../fixtures/golden/thread_projection/timeline_{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        match serde_json::from_str::<Value>(&text).unwrap() {
            Value::Array(steps) => steps,
            other => panic!("{name}: not a list of steps: {other}"),
        }
    }

    fn options(value: &Value) -> TimelinePageOptions {
        let number = |key: &str| {
            value.get(key).map(|number| match number {
                Value::String(text) if text == "Infinity" => f64::INFINITY,
                other => other.as_f64().unwrap(),
            })
        };
        TimelinePageOptions {
            after_position: number("afterPosition"),
            before_position: number("beforePosition"),
            item_id: str_field(value, "itemId").map(str::to_owned),
            attachment_id: str_field(value, "attachmentId").map(str::to_owned),
            view: str_field(value, "view").map(|view| match view {
                "messages" => TimelineView::Messages,
                "activity" => TimelineView::Activity,
                other => panic!("view {other}"),
            }),
            limit: number("limit").unwrap(),
        }
    }

    fn node_output(read: TimelinePageRead) -> Value {
        match read {
            TimelinePageRead::Page(page) => page.into_json(),
            TimelinePageRead::ThreadNotFound(thread_id) => serde_json::json!({
                "error": "ProjectionStoreThreadNotFoundError",
                "threadId": thread_id,
            }),
            TimelinePageRead::ReadError(thread_id) => serde_json::json!({
                "error": "ProjectionStoreReadError",
                "threadId": thread_id,
            }),
            TimelinePageRead::Deferred => Value::String("hand back".into()),
        }
    }

    /// Replays every step of a golden on `thread_id` and compares the exact JSON text.
    fn check(connection: &Connection, name: &str, thread_id: &str) {
        for (index, step) in steps(name).iter().enumerate() {
            let read = get_timeline_page(connection, thread_id, &options(&step["options"]));
            let got = serde_json::to_string(&node_output(read.unwrap())).unwrap();
            let want = serde_json::to_string(&step["result"]).unwrap();
            assert_eq!(got, want, "{name} step {index}: {}", step["options"]);
        }
    }

    fn check_walks(connection: &Connection, case: &str, thread_id: &str) {
        for view in ["messages", "activity"] {
            for limit in [1, 3, 7] {
                for direction in ["forward", "backward"] {
                    check(
                        connection,
                        &format!("{case}_{direction}_{view}_{limit}"),
                        thread_id,
                    );
                }
            }
        }
    }

    #[test]
    fn timeline_page_walks_a_plain_thread_both_ways() {
        check_walks(&open(), "plain", "tl");
    }

    #[test]
    fn timeline_page_bounded_pages_of_a_plain_thread() {
        check(&open(), "plain_bounds", "tl");
    }

    #[test]
    fn timeline_page_item_lookups_in_a_plain_thread() {
        check(&open(), "plain_item", "tl");
    }

    #[test]
    fn timeline_page_attachment_lookups_in_a_plain_thread() {
        check(&open(), "plain_attachment", "tl");
    }

    #[test]
    fn timeline_page_walks_a_two_level_run_fork_both_ways() {
        check_walks(&open(), "fork", "tf2");
    }

    #[test]
    fn timeline_page_item_lookups_in_a_two_level_run_fork() {
        check(&open(), "fork_item", "tf2");
    }

    #[test]
    fn timeline_page_attachment_lookups_in_a_two_level_run_fork() {
        check(&open(), "fork_attachment", "tf2");
    }

    #[test]
    fn timeline_page_rejected_row_fails_only_pages_that_hold_it() {
        check(&open(), "broken", "tbroken");
    }

    #[test]
    fn timeline_page_missing_thread_and_missing_fork_source() {
        let connection = open();
        check(&connection, "missing", "nosuch-thread");
        check(&connection, "fork_source_missing", "tfmissing");
    }

    /// The whole activity page, whose rows the goldens compare with Node, holds every visible row.
    #[test]
    fn visible_index_lists_the_rows_of_the_whole_activity_page() {
        let connection = open();
        let options = TimelinePageOptions {
            view: Some(TimelineView::Activity),
            limit: 1_000_000.0,
            ..TimelinePageOptions::default()
        };
        for thread_id in ["tl", "tf2"] {
            let TimelinePageRead::Page(page) =
                get_timeline_page(&connection, thread_id, &options).unwrap()
            else {
                panic!("no page of {thread_id}");
            };
            let want: Vec<VisibleIndexRow> = page
                .items
                .iter()
                .map(|row| VisibleIndexRow {
                    source_thread_id: str_field(row, "sourceThreadId").unwrap().to_owned(),
                    source_item_id: str_field(row, "sourceItemId").unwrap().to_owned(),
                    item_type: str_field(&row["item"], "type").unwrap().to_owned(),
                    run_id: str_field(&row["item"], "runId").map(str::to_owned),
                })
                .collect();
            assert!(!want.is_empty(), "{thread_id}");
            assert_eq!(
                read_visible_index(&connection, thread_id).unwrap(),
                VisibleIndexRead::Rows(want),
                "{thread_id}"
            );
        }
    }

    #[test]
    fn visible_index_of_a_missing_thread_and_a_missing_fork_source() {
        let connection = open();
        assert_eq!(
            read_visible_index(&connection, "nosuch-thread").unwrap(),
            VisibleIndexRead::ThreadNotFound("nosuch-thread".to_owned())
        );
        assert!(matches!(
            read_visible_index(&connection, "tfmissing").unwrap(),
            VisibleIndexRead::ThreadNotFound(_)
        ));
    }

    #[test]
    fn timeline_page_hands_back_options_the_local_read_refuses() {
        let connection = open();
        for options in [
            TimelinePageOptions {
                limit: 1.5,
                ..TimelinePageOptions::default()
            },
            TimelinePageOptions {
                limit: -1.0,
                ..TimelinePageOptions::default()
            },
            TimelinePageOptions {
                limit: 2.0,
                after_position: Some(0.5),
                ..TimelinePageOptions::default()
            },
            TimelinePageOptions {
                limit: 2.0,
                before_position: Some(f64::NEG_INFINITY),
                ..TimelinePageOptions::default()
            },
            TimelinePageOptions {
                limit: f64::NAN,
                attachment_id: Some("att-tl-1".into()),
                ..TimelinePageOptions::default()
            },
        ] {
            assert_eq!(
                get_timeline_page(&connection, "tl", &options).unwrap(),
                TimelinePageRead::Deferred,
                "{options:?}"
            );
        }
    }

    #[test]
    fn timeline_page_reads_half_an_emoji_by_value() {
        let connection = open();
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_turn_items
                 SET payload_json = replace(payload_json, '\"answer\"', '\"\\ud800\"')
                 WHERE turn_item_id = 'item-tl-04'",
            )
            .unwrap();
        let options = TimelinePageOptions {
            limit: 2.0,
            ..TimelinePageOptions::default()
        };
        let read = get_timeline_page(&connection, "tl", &options).unwrap();
        let TimelinePageRead::Page(page) = read else {
            panic!("{read:?}");
        };
        assert!(Value::Array(page.items).to_string().contains('\u{fffd}'));
    }
}
