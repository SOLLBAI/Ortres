//! What `orchestration.getThreadProjection` sends: `projectThreadProjectionForWire` of a thread
//! projection (`apps/server/src/orchestration-v2/WireProjection.ts`), bounded by
//! `buildBoundedThreadProjection` (`apps/server/src/orchestration-v2/threadHistoryPaging.ts`).
//!
//! Both take and return the encoded `OrchestrationV2ThreadProjection`, whose keys are in schema
//! order, so a key Node adds goes where its schema puts it. The byte budgets count
//! `JSON.stringify` of Node's decoded values: the same as the encoded JSON except for keys whose
//! value is `undefined`, which the encoding writes as `null` and the count skips. A fractional or
//! unsafe number in what the budgets count hands back.

mod detail;

use std::collections::{HashMap, HashSet};

use ortres_provider::tool_output::command_indicates_failure;
use ortres_shared::js_json;
use serde_json::{Map, Value};

pub use detail::project_turn_item_for_detail;

use crate::payload_scalars::js_trim;
use crate::thread_projection_window::is_thread_history_user_turn;
use crate::tool_output_attachments::{answered_message, compact_dynamic_tool_output_json};

/// `MAX_WIRE_CHECKPOINT_FILES`.
pub const MAX_WIRE_CHECKPOINT_FILES: usize = 200;
/// `MAX_DETAIL_STRING_BYTES`.
pub const MAX_DETAIL_STRING_BYTES: usize = 32_768;
/// `MAX_DYNAMIC_VALUE_BYTES`.
pub const MAX_DYNAMIC_VALUE_BYTES: usize = 16_384;
/// `MAX_ON_DEMAND_BYTES`.
pub const MAX_ON_DEMAND_BYTES: usize = 256 * 1024;
/// `TRUNCATION_MARKER`.
pub const TRUNCATION_MARKER: &str = "\n… output truncated for transport";
/// `TEAM_SESSION_THREAD_TAG` (`packages/contracts/src/teamWorkspace.ts`).
pub const TEAM_SESSION_THREAD_TAG: &str = "agents-team-session";
/// `THREAD_HISTORY_MAX_RAW_TURNS`.
const THREAD_HISTORY_MAX_RAW_TURNS: usize = 150;

// Schema field order of the members whose keys the wire projection adds.
const COMMAND_EXECUTION_FIELDS: &[&str] = &[
    "input",
    "output",
    "outputOmitted",
    "outputIndicatesFailure",
    "exitCode",
    "monitor",
    "completionWake",
];
const DYNAMIC_TOOL_FIELDS: &[&str] = &[
    "toolName",
    "viewedImagePath",
    "input",
    "output",
    "outputOmitted",
];
const FILE_CHANGE_FIELDS: &[&str] = &[
    "fileName",
    "additions",
    "deletions",
    "diffStr",
    "oldStr",
    "newStr",
    "changes",
];
const SUBAGENT_FIELDS: &[&str] = &[
    "subagentId",
    "origin",
    "driver",
    "providerInstanceId",
    "childThreadId",
    "remoteChild",
    "prompt",
    "progress",
    "result",
    "promptOmitted",
    "resultOmitted",
];
pub(crate) const CHECKPOINT_ITEM_FIELDS: &[&str] = &[
    "checkpointId",
    "scopeId",
    "files",
    "filesTotal",
    "filesOmitted",
];
pub(crate) const CHECKPOINT_FIELDS: &[&str] = &["status", "files", "filesTotal", "capturedAt"];
const CONTEXT_HANDOFF_FIELDS: &[&str] = &[
    "summaryMessageId",
    "summaryText",
    "history",
    "delivery",
    "detailInTurnItem",
    "createdByProviderInstanceId",
    "createdAt",
    "updatedAt",
];
const PLAN_FIELDS: &[&str] = &[
    "status",
    "detailInTurnItem",
    "kind",
    "markdown",
    "steps",
    "explanation",
];

/// A projected value and the bytes its `undefined` keys add to its encoded JSON.
pub(crate) struct Projected {
    pub(crate) value: Value,
    pub(crate) undefined_bytes: usize,
    /// The value has U+FFFD where Node's text has half an emoji.
    pub(crate) by_value: bool,
}

/// The wire projection, with the `undefined` bytes of each turn item by `threadId:id`.
struct Wire {
    projection: Value,
    undefined_bytes: HashMap<String, usize>,
}

/// `projectThreadProjectionForWire(projection)`, encoded; `None` hands back.
pub fn project_thread_projection_for_wire(projection: &Value) -> Option<Value> {
    project_wire(projection, false).map(|wire| wire.projection)
}

/// [`project_thread_projection_for_wire`] for an answer that need not have Node's bytes: half an
/// emoji is U+FFFD. `None` for a projection that is not in the schema's form.
pub fn project_thread_projection_for_wire_by_value(projection: &Value) -> Option<Value> {
    project_wire(projection, true).map(|wire| wire.projection)
}

/// `buildBoundedThreadProjection({ projection: projectThreadProjectionForWire(projection),
/// snapshotSequence }).projection`, encoded, as the `orchestration.getThreadProjection` handler
/// sends it. The snapshot sequence only feeds the history cursor, which the handler drops.
/// `None` hands back.
pub fn bounded_thread_projection_for_wire(projection: &Value) -> Option<Value> {
    let items = projection.get("turnItems")?.as_array()?.iter();
    let rows = projection.get("visibleTurnItems")?.as_array()?.iter();
    // Also the inputs of rows that the budgets leave out.
    let has_js_input = |item: &Value| {
        str_of(item, "type") != Some("dynamic_tool")
            || item.get("input").is_none_or(has_only_js_numbers)
    };
    if !items
        .chain(rows.filter_map(|row| row.get("item")))
        .all(has_js_input)
    {
        return None;
    }
    build_bounded_thread_projection(project_wire(projection, false)?)
}

fn project_wire(projection: &Value, by_value: bool) -> Option<Wire> {
    let mut root = projection.as_object()?.clone();
    let checkpoints = array_field(&root, "checkpoints")?
        .iter()
        .map(|checkpoint| cap_checkpoint_files(checkpoint, CHECKPOINT_FIELDS))
        .collect::<Option<Vec<_>>>()?;
    let handoffs = array_field(&root, "contextHandoffs")?
        .iter()
        .map(project_context_handoff)
        .collect::<Option<Vec<_>>>()?;
    let mut projected: HashMap<String, Projected> = HashMap::new();
    let mut project = |item: &Value| -> Option<Value> {
        let key = format!(
            "{}:{}",
            item.get("threadId")?.as_str()?,
            item.get("id")?.as_str()?
        );
        if let Some(existing) = projected.get(&key) {
            return Some(existing.value.clone());
        }
        let item = project_turn_item(item).filter(|item| by_value || !item.by_value)?;
        let value = item.value.clone();
        projected.insert(key, item);
        Some(value)
    };
    let turn_items = array_field(&root, "turnItems")?
        .iter()
        .map(&mut project)
        .collect::<Option<Vec<_>>>()?;
    let rows = array_field(&root, "visibleTurnItems")?
        .iter()
        .map(|row| {
            let mut row = row.as_object()?.clone();
            let item = project(row.get("item")?)?;
            row.insert("item".to_owned(), item);
            Some(Value::Object(row))
        })
        .collect::<Option<Vec<_>>>()?;
    root.insert("checkpoints".to_owned(), Value::Array(checkpoints));
    root.insert("contextHandoffs".to_owned(), Value::Array(handoffs));
    root.insert("turnItems".to_owned(), Value::Array(turn_items));
    root.insert("visibleTurnItems".to_owned(), Value::Array(rows));
    Some(Wire {
        projection: Value::Object(root),
        undefined_bytes: projected
            .into_iter()
            .filter(|(_, item)| item.undefined_bytes > 0)
            .map(|(key, item)| (key, item.undefined_bytes))
            .collect(),
    })
}

fn array_field<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Vec<Value>> {
    object.get(key)?.as_array()
}

/// Sets `key`, in place when present, else before the first later field of `fields`.
fn set_field(object: &mut Map<String, Value>, key: &str, value: Value, fields: &[&str]) {
    if let Some(slot) = object.get_mut(key) {
        *slot = value;
        return;
    }
    let rank = |name: &str| fields.iter().position(|field| *field == name);
    let own = rank(key);
    let index = own.and_then(|own| {
        object
            .keys()
            .position(|name| rank(name).is_some_and(|other| other > own))
    });
    let Some(index) = index else {
        object.insert(key.to_owned(), value);
        return;
    };
    let entries = std::mem::take(object).into_iter().collect::<Vec<_>>();
    for (position, (name, existing)) in entries.into_iter().enumerate() {
        if position == index {
            object.insert(key.to_owned(), value.clone());
        }
        object.insert(name, existing);
    }
}

/// The bytes `,"key":null` adds to an object that has other keys.
fn undefined_key_bytes(key: &str) -> usize {
    key.len() + ",\"\":null".len()
}

/// `projectTurnItemForWire(item)`.
pub(crate) fn project_turn_item(item: &Value) -> Option<Projected> {
    let mut object = item.as_object()?.clone();
    let mut undefined_bytes = 0;
    let mut by_value = false;
    match object.get("type").and_then(Value::as_str) {
        Some("checkpoint") => {
            return Some(Projected {
                value: cap_checkpoint_files(item, CHECKPOINT_ITEM_FIELDS)?,
                undefined_bytes,
                by_value,
            });
        }
        Some("handoff") => {
            object.shift_remove("summary");
        }
        Some("command_execution") => {
            let exit_code = match object.get("exitCode") {
                None => None,
                Some(code) => Some(code.as_i64()?),
            };
            let flagged = match object.get("outputIndicatesFailure") {
                None => None,
                Some(flag) => Some(flag.as_bool()?),
            };
            let output = optional_string(&object, "output")?.map(str::to_owned);
            let failed = command_indicates_failure(exit_code, flagged, output.as_deref());
            object.shift_remove("output");
            if failed {
                let value = Value::Bool(true);
                set_field(
                    &mut object,
                    "outputIndicatesFailure",
                    value,
                    COMMAND_EXECUTION_FIELDS,
                );
            }
            if output.is_some_and(|output| !js_trim(&output).is_empty()) {
                let value = Value::Bool(true);
                set_field(
                    &mut object,
                    "outputOmitted",
                    value,
                    COMMAND_EXECUTION_FIELDS,
                );
            }
        }
        Some("file_change") => {
            let diff = optional_string(&object, "diffStr")?.map(str::to_owned);
            let failed = object.get("status").and_then(Value::as_str) == Some("failed");
            object.shift_remove("diffStr");
            object.shift_remove("oldStr");
            object.shift_remove("newStr");
            if let Some(diff) = diff
                && failed
                && !js_trim(&diff).is_empty()
            {
                let value = Value::String(truncate_detail(&diff, MAX_DETAIL_STRING_BYTES));
                set_field(&mut object, "diffStr", value, FILE_CHANGE_FIELDS);
            }
        }
        Some("subagent") => {
            let prompt = optional_string(&object, "prompt")?.map_or_else(String::new, |text| {
                truncate_detail(text, MAX_DETAIL_STRING_BYTES)
            });
            let progress = match optional_string(&object, "progress")? {
                Some(text) => Value::String(truncate_detail(text, MAX_DETAIL_STRING_BYTES)),
                None => {
                    undefined_bytes += undefined_key_bytes("progress");
                    Value::Null
                }
            };
            let result = match object.get("result") {
                None | Some(Value::Null) => Value::Null,
                Some(Value::String(text)) => {
                    Value::String(truncate_detail(text, MAX_DETAIL_STRING_BYTES))
                }
                Some(_) => return None,
            };
            set_field(
                &mut object,
                "prompt",
                Value::String(prompt),
                SUBAGENT_FIELDS,
            );
            set_field(&mut object, "progress", progress, SUBAGENT_FIELDS);
            set_field(&mut object, "result", result, SUBAGENT_FIELDS);
        }
        Some("dynamic_tool") => {
            let raw = object.shift_remove("output");
            let output = compact_dynamic_tool_output_json(raw.as_ref());
            let tool_name = object.get("toolName").and_then(Value::as_str).unwrap_or("");
            let adds_cards = is_team_coordination_tool(tool_name)
                && tool_name.to_ascii_lowercase().ends_with("team_queue_add");
            // The decode always keeps `input`; `undefined` would encode as `null`.
            let input = object.get("input")?;
            let input = if is_team_coordination_tool(tool_name) {
                bound_dynamic_value(input)?
            } else {
                summarize_dynamic_value(input)?
            };
            set_field(&mut object, "input", input, DYNAMIC_TOOL_FIELDS);
            // The team runtime reads the numbers of the new cards from this answer.
            let message = adds_cards
                .then(|| answered_message(raw.as_ref()))
                .flatten()
                .map(|message| ("message".to_owned(), Value::String(message)));
            by_value = output.as_ref().is_some_and(|output| output.by_value);
            let mut output = output.map(|output| output.output).unwrap_or_default();
            output.extend(message);
            if !output.is_empty() {
                set_field(
                    &mut object,
                    "output",
                    Value::Object(output),
                    DYNAMIC_TOOL_FIELDS,
                );
            }
            if has_dynamic_value(raw.as_ref()) {
                let value = Value::Bool(true);
                set_field(&mut object, "outputOmitted", value, DYNAMIC_TOOL_FIELDS);
            }
        }
        _ => {}
    }
    Some(Projected {
        value: Value::Object(object),
        undefined_bytes,
        by_value,
    })
}

/// A string field: `Some(None)` when absent, `None` (hand back) when not a string.
fn optional_string<'a>(object: &'a Map<String, Value>, key: &str) -> Option<Option<&'a str>> {
    match object.get(key) {
        None => Some(None),
        Some(Value::String(text)) => Some(Some(text)),
        Some(_) => None,
    }
}

/// `capCheckpointFiles`: a checkpoint (or checkpoint item) over 200 files keeps the first 200 and
/// totals of all of them.
pub(crate) fn cap_checkpoint_files(value: &Value, fields: &[&str]) -> Option<Value> {
    let mut object = value.as_object()?.clone();
    let files = object.get("files")?.as_array()?;
    if files.len() <= MAX_WIRE_CHECKPOINT_FILES || object.contains_key("filesTotal") {
        return Some(value.clone());
    }
    let mut additions: i64 = 0;
    let mut deletions: i64 = 0;
    for file in files {
        additions = additions.checked_add(file.get("additions")?.as_i64()?)?;
        deletions = deletions.checked_add(file.get("deletions")?.as_i64()?)?;
    }
    if !is_safe_integer(additions) || !is_safe_integer(deletions) {
        return None;
    }
    let count = files.len();
    let capped = files[..MAX_WIRE_CHECKPOINT_FILES].to_vec();
    object.insert("files".to_owned(), Value::Array(capped));
    let mut totals = Map::new();
    totals.insert("count".to_owned(), Value::from(count));
    totals.insert("additions".to_owned(), Value::from(additions));
    totals.insert("deletions".to_owned(), Value::from(deletions));
    set_field(&mut object, "filesTotal", Value::Object(totals), fields);
    Some(Value::Object(object))
}

/// `projectContextHandoffForWire`: no history or delivery, and an empty summary.
pub(crate) fn project_context_handoff(handoff: &Value) -> Option<Value> {
    let mut object = handoff.as_object()?.clone();
    object.shift_remove("history");
    object.shift_remove("delivery");
    let empty = Value::String(String::new());
    set_field(&mut object, "summaryText", empty, CONTEXT_HANDOFF_FIELDS);
    Some(Value::Object(object))
}

/// `TEAM_COORDINATION_TOOL.test(name)`:
/// `/(?:^|\.|__|_)team_(?:queue_(?:add|edit|remove|send|move)|rule_(?:add|update|remove)|handoff|`
/// `send|cancel|task_(?:return|status))$/i`.
fn is_team_coordination_tool(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "team_queue_add",
        "team_queue_edit",
        "team_queue_remove",
        "team_queue_send",
        "team_queue_move",
        "team_rule_add",
        "team_rule_update",
        "team_rule_remove",
        "team_handoff",
        "team_send",
        "team_cancel",
        "team_task_return",
        "team_task_status",
    ]
    .iter()
    .any(|suffix| {
        lower.strip_suffix(suffix).is_some_and(|before| {
            before.is_empty() || before.ends_with('.') || before.ends_with('_')
        })
    })
}

/// `hasDynamicValue(value)`.
fn has_dynamic_value(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !js_trim(text).is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(object)) => !object.is_empty(),
        Some(_) => true,
    }
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// `boundFileChangeForStorage(item)`: bounds stored diffs to the client wire limit, so SQLite and
/// the heap keep no data a client never sees.
pub fn bound_file_change_for_storage(mut item: Value) -> Value {
    if item["type"] == "file_change" {
        for key in ["diffStr", "oldStr", "newStr"] {
            if let Some(Value::String(text)) = item.get_mut(key) {
                *text = truncate_detail(text, MAX_DETAIL_STRING_BYTES);
            }
        }
    }
    item
}

/// `truncateDetail(value, maxBytes)`: text over `maxBytes` UTF-8 bytes keeps a prefix that fits
/// with the marker. Node cuts the UTF-16 prefix and its UTF-8 bytes, so a split character becomes
/// U+FFFD, and one U+FFFD at the end of the prefix is dropped.
fn truncate_detail(value: &str, max_bytes: usize) -> String {
    if utf16_len(value) <= max_bytes && value.len() <= max_bytes {
        return value.to_owned();
    }
    let budget = max_bytes - TRUNCATION_MARKER.len();
    let mut bytes = Vec::with_capacity(budget + 4);
    let mut units = 0;
    for character in value.chars() {
        if bytes.len() >= budget {
            break;
        }
        let width = character.len_utf16();
        if units + width > budget {
            if units < budget {
                // `slice` kept only the high surrogate, which UTF-8 encodes as U+FFFD.
                bytes.extend_from_slice("\u{FFFD}".as_bytes());
            }
            break;
        }
        units += width;
        let mut buffer = [0; 4];
        bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
    }
    bytes.truncate(budget);
    let prefix = String::from_utf8_lossy(&bytes);
    let prefix = prefix.strip_suffix('\u{FFFD}').unwrap_or(&prefix);
    format!("{prefix}{TRUNCATION_MARKER}")
}

/// `/\s/u` on one UTF-16 unit.
fn is_js_space_unit(unit: u16) -> bool {
    matches!(
        unit,
        0x09..=0x0d
            | 0x20
            | 0xa0
            | 0x1680
            | 0x2000..=0x200a
            | 0x2028
            | 0x2029
            | 0x202f
            | 0x205f
            | 0x3000
            | 0xfeff
    )
}

/// `summarizeDynamicValue(value)`: a value over 16 KiB of JSON becomes the first line of its text,
/// cut to 160 UTF-16 units, as `{ summary, truncated: true }`.
fn summarize_dynamic_value(value: &Value) -> Option<Value> {
    let serialized = match value {
        Value::String(text) if utf16_len(text) > MAX_DYNAMIC_VALUE_BYTES => text.clone(),
        _ => {
            let json = js_json::stringify(value).ok()?;
            if json.len() <= MAX_DYNAMIC_VALUE_BYTES {
                return Some(value.clone());
            }
            match value {
                Value::String(text) => text.clone(),
                _ => json,
            }
        }
    };
    let units = serialized.encode_utf16().collect::<Vec<_>>();
    let start = units.iter().position(|unit| !is_js_space_unit(*unit));
    let mut first_line: Vec<u16> = match start {
        None => "Large tool output".encode_utf16().collect(),
        Some(_) => Vec::new(),
    };
    let mut pending_space = false;
    for &unit in &units[start.unwrap_or(units.len())..] {
        if unit == u16::from(b'\n') {
            break;
        }
        if is_js_space_unit(unit) {
            pending_space = true;
            continue;
        }
        if pending_space {
            first_line.push(u16::from(b' '));
        }
        first_line.push(unit);
        pending_space = false;
        if first_line.len() > 160 {
            break;
        }
    }
    let summary = if first_line.len() <= 160 {
        String::from_utf16(&first_line).ok()?
    } else {
        let end = if (0xd800..=0xdbff).contains(&first_line[158]) {
            158
        } else {
            159
        };
        let head = String::from_utf16(&first_line[..end]).ok()?;
        format!("{}…", head.trim_end_matches(is_js_space))
    };
    let mut object = Map::new();
    object.insert("summary".to_owned(), Value::String(summary));
    object.insert("truncated".to_owned(), Value::Bool(true));
    Some(Value::Object(object))
}

fn is_js_space(character: char) -> bool {
    u16::try_from(u32::from(character)).is_ok_and(is_js_space_unit)
}

/// `boundDynamicValue(value)`: a team tool's input whole up to 256 KiB, else its text truncated.
fn bound_dynamic_value(value: &Value) -> Option<Value> {
    if let Value::String(text) = value {
        return Some(Value::String(truncate_detail(text, MAX_ON_DEMAND_BYTES)));
    }
    let json = js_json::stringify(value).ok()?;
    Some(if json.len() <= MAX_ON_DEMAND_BYTES {
        value.clone()
    } else {
        Value::String(truncate_detail(&json, MAX_ON_DEMAND_BYTES))
    })
}

fn is_safe_integer(value: i64) -> bool {
    value.unsigned_abs() < (1 << 53)
}

fn has_only_js_numbers(value: &Value) -> bool {
    match value {
        Value::Number(number) => number
            .as_i64()
            .map(is_safe_integer)
            .or_else(|| number.as_u64().map(|_| false))
            .unwrap_or(false),
        Value::Array(items) => items.iter().all(has_only_js_numbers),
        Value::Object(object) => object.values().all(has_only_js_numbers),
        _ => true,
    }
}

/// `Buffer.byteLength(JSON.stringify(value))`, for values whose numbers it writes as serde does:
/// safe integers.
fn js_bytes(value: &Value) -> Option<usize> {
    if !has_only_js_numbers(value) {
        return None;
    }
    serde_json::to_string(value).ok().map(|json| json.len())
}

struct PagePolicy {
    max_user_turns: usize,
    max_items: usize,
    max_turn_items: usize,
    max_encoded_bytes: i64,
}

/// `THREAD_HISTORY_PAGE_POLICY`.
const THREAD_HISTORY_PAGE_POLICY: PagePolicy = PagePolicy {
    max_user_turns: 10,
    max_items: 75,
    max_turn_items: 500,
    max_encoded_bytes: 1_048_576,
};

/// `TEAM_SESSION_HISTORY_PAGE_POLICY`.
const TEAM_SESSION_HISTORY_PAGE_POLICY: PagePolicy = PagePolicy {
    max_user_turns: 10,
    max_items: 75,
    max_turn_items: 75,
    max_encoded_bytes: 256 * 1_024,
};

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `String(value)` of an id field: a string, or `"null"` for `null`.
fn id_string(value: &Value, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Null) => Some("null".to_owned()),
        _ => None,
    }
}

/// `isRetainedDependency(item, pendingRequestIds)`.
fn is_retained_dependency(item: &Value, pending_request_ids: &HashSet<String>) -> bool {
    match str_of(item, "type") {
        Some("run_interrupt_request") => true,
        Some("user_input_request" | "approval_request") => {
            str_of(item, "requestId").is_some_and(|id| pending_request_ids.contains(id))
        }
        _ => false,
    }
}

/// `isThreadHistoryTurnStart(item)`.
fn is_thread_history_turn_start(item: &Value) -> bool {
    str_of(item, "type") == Some("user_message")
        && matches!(
            str_of(item, "inputIntent"),
            Some("turn_start" | "queued_turn")
        )
}

/// `threadHistoryTurnStarts(items)`.
fn thread_history_turn_starts(rows: &[Value]) -> Option<Vec<bool>> {
    let mut started_runs = HashSet::new();
    rows.iter()
        .map(|row| {
            let item = row.get("item")?;
            let kind = str_of(item, "type")?;
            if kind != "user_message" && kind != "notification" {
                return Some(false);
            }
            let run_id = str_of(item, "runId");
            let first_input = run_id.is_some_and(|run_id| !started_runs.contains(run_id));
            if let Some(run_id) = run_id {
                started_runs.insert(run_id.to_owned());
            }
            Some(if kind == "notification" {
                first_input
            } else {
                is_thread_history_turn_start(item)
            })
        })
        .collect()
}

/// `selectRecentTimelineWindow` with a row cost: the newest rows within the policy, with
/// positions renumbered.
fn select_recent_timeline_window(
    rows: &[Value],
    policy: &PagePolicy,
    max_encoded_bytes: i64,
    row_cost: impl Fn(&Value) -> Option<i64>,
) -> Option<Vec<Value>> {
    if rows.is_empty() {
        return Some(Vec::new());
    }
    let turn_starts = thread_history_turn_starts(rows)?;
    let user_turn = |row: &Value| row.get("item").is_some_and(is_thread_history_user_turn);
    let turn_limit = rows.iter().any(user_turn).then_some(policy.max_user_turns);
    let max_items = match turn_limit {
        None => policy.max_items,
        Some(_) => policy.max_turn_items,
    };
    let mut selected: Vec<&Value> = Vec::new();
    let mut encoded_bytes: i64 = 0;
    let mut user_turns = 0;
    let mut raw_turns = 0;
    for index in (0..rows.len()).rev() {
        let row = &rows[index];
        if !selected.is_empty()
            && (selected.len() >= max_items
                || turn_limit.is_some_and(|limit| {
                    user_turns >= limit || raw_turns >= THREAD_HISTORY_MAX_RAW_TURNS
                }))
        {
            break;
        }
        let row_bytes = row_cost(row)?;
        if !selected.is_empty() && encoded_bytes + row_bytes > max_encoded_bytes {
            break;
        }
        selected.push(row);
        encoded_bytes += row_bytes;
        if user_turn(row) {
            user_turns += 1;
        }
        if turn_starts[index] {
            raw_turns += 1;
        }
    }
    if user_turns == 0 {
        selected.truncate(policy.max_items);
    }
    selected.reverse();
    selected
        .into_iter()
        .enumerate()
        .map(|(position, row)| {
            let mut row = row.as_object()?.clone();
            if row.get("position").and_then(Value::as_u64) != Some(position as u64) {
                row.insert("position".to_owned(), Value::from(position));
            }
            Some(Value::Object(row))
        })
        .collect()
}

/// `buildBoundedThreadProjection({ projection, snapshotSequence }).projection`.
fn build_bounded_thread_projection(wire: Wire) -> Option<Value> {
    let Wire {
        projection,
        undefined_bytes,
    } = wire;
    let root = projection.as_object()?;
    let thread = root.get("thread")?;
    let thread_id = str_of(thread, "id")?;
    let team = thread
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| {
            tags.iter()
                .any(|tag| tag.as_str() == Some(TEAM_SESSION_THREAD_TAG))
        });
    let policy = if team {
        &TEAM_SESSION_HISTORY_PAGE_POLICY
    } else {
        &THREAD_HISTORY_PAGE_POLICY
    };
    // `bytesOfJson` of a decoded item, which leaves out its `undefined` keys.
    let item_bytes = |item: &Value| -> Option<i64> {
        let key = format!("{}:{}", str_of(item, "threadId")?, str_of(item, "id")?);
        let undefined = undefined_bytes.get(&key).copied().unwrap_or(0);
        i64::try_from(js_bytes(item)?.checked_sub(undefined)?).ok()
    };
    let runs = array_field(root, "runs")?;
    let mut run_ordinals: HashMap<&str, i64> = HashMap::new();
    for run in runs {
        run_ordinals.insert(str_of(run, "id")?, run.get("ordinal")?.as_i64()?);
    }
    let plans = array_field(root, "plans")?;
    let mut latest_todo_list: Option<&str> = None;
    let mut latest_todo_list_ordinal = -1;
    for plan in plans {
        let ordinal = str_of(plan, "runId").and_then(|run_id| run_ordinals.get(run_id));
        if str_of(plan, "kind") == Some("todo_list")
            && str_of(plan, "status") != Some("superseded")
            && let Some(&ordinal) = ordinal
            && ordinal >= latest_todo_list_ordinal
        {
            latest_todo_list = Some(str_of(plan, "id")?);
            latest_todo_list_ordinal = ordinal;
        }
    }
    let is_latest_todo_list =
        |plan: &Value| latest_todo_list.is_some() && str_of(plan, "id") == latest_todo_list;
    let control_plans = plans
        .iter()
        .filter(|plan| str_of(plan, "status") == Some("active") || is_latest_todo_list(plan))
        .cloned()
        .collect::<Vec<_>>();
    let handoffs = array_field(root, "contextHandoffs")?;
    let open_handoff =
        |handoff: &Value| matches!(str_of(handoff, "status"), Some("pending" | "ready"));
    let control_handoffs = handoffs
        .iter()
        .filter(|handoff| open_handoff(handoff))
        .cloned()
        .collect::<Vec<_>>();

    let mut pending_request_ids = HashSet::new();
    for request in array_field(root, "runtimeRequests")? {
        if str_of(request, "status") == Some("pending") {
            pending_request_ids.insert(str_of(request, "id")?.to_owned());
        }
    }
    let turn_items = array_field(root, "turnItems")?;
    let mut dependency_reserve: i64 = 0;
    for item in turn_items {
        if is_retained_dependency(item, &pending_request_ids) {
            dependency_reserve += item_bytes(item)?;
        }
    }
    let mut control = root.clone();
    control.insert("plans".to_owned(), Value::Array(control_plans));
    control.insert("contextHandoffs".to_owned(), Value::Array(control_handoffs));
    for key in ["messages", "turnItems", "visibleTurnItems"] {
        control.insert(key.to_owned(), Value::Array(Vec::new()));
    }
    let control_bytes = i64::try_from(js_bytes(&Value::Object(control))?).ok()?;
    // Control state cannot be paged, so the window keeps half the budget; dependency cards take
    // their reserve from that half.
    let max_bytes = policy.max_encoded_bytes;
    let window_budget = (max_bytes / 2 - dependency_reserve)
        .max(0)
        .max(max_bytes - dependency_reserve - control_bytes - 1_024);

    let is_local = |row: &Value| {
        str_of(row, "visibility") == Some("local")
            || str_of(row, "sourceThreadId") == Some(thread_id)
    };
    let rows = array_field(root, "visibleTurnItems")?;
    let visible = select_recent_timeline_window(rows, policy, window_budget, |row| {
        let item = row.get("item")?;
        let key = format!("{}:{}", str_of(item, "threadId")?, str_of(item, "id")?);
        let undefined = undefined_bytes.get(&key).copied().unwrap_or(0);
        let row_bytes = i64::try_from(js_bytes(row)?.checked_sub(undefined)?).ok()?;
        Some(if is_local(row) {
            row_bytes + item_bytes(item)?
        } else {
            row_bytes
        })
    })?;

    // The window's local items, then the dependency cards it lacks, by item id.
    let mut visible_local_ids = HashSet::new();
    let mut kept: Vec<(String, Value)> = Vec::new();
    let mut keep = |item: &Value| -> Option<()> {
        let id = str_of(item, "id")?;
        match kept.iter_mut().find(|(kept_id, _)| kept_id == id) {
            Some((_, slot)) => *slot = item.clone(),
            None => kept.push((id.to_owned(), item.clone())),
        }
        Some(())
    };
    for row in visible.iter().filter(|row| is_local(row)) {
        visible_local_ids.insert(str_of(row, "sourceItemId")?.to_owned());
        keep(row.get("item")?)?;
    }
    for item in turn_items {
        if is_retained_dependency(item, &pending_request_ids)
            && !visible_local_ids.contains(str_of(item, "id")?)
        {
            keep(item)?;
        }
    }
    let bounded_items = kept.into_iter().map(|(_, item)| item).collect::<Vec<_>>();

    let mut visible_plan_ids = HashSet::new();
    let mut visible_handoff_ids = HashSet::new();
    for item in &bounded_items {
        match str_of(item, "type") {
            Some("proposed_plan" | "todo_list") => {
                visible_plan_ids.insert(id_string(item, "planId")?);
            }
            Some("handoff") => {
                visible_handoff_ids.insert(id_string(item, "contextHandoffId")?);
            }
            _ => {}
        }
    }
    let mut bounded_plans = Vec::new();
    for plan in plans {
        let whole = str_of(plan, "status") == Some("active") || is_latest_todo_list(plan);
        if !whole && !visible_plan_ids.contains(str_of(plan, "id")?) {
            continue;
        }
        if whole {
            bounded_plans.push(plan.clone());
            continue;
        }
        let mut object = plan.as_object()?.clone();
        if str_of(plan, "kind") == Some("proposed_plan") {
            let empty = Value::String(String::new());
            set_field(&mut object, "markdown", empty, PLAN_FIELDS);
        } else {
            // `explanation: undefined`, which the encoding writes as `null`.
            set_field(&mut object, "explanation", Value::Null, PLAN_FIELDS);
        }
        set_field(
            &mut object,
            "detailInTurnItem",
            Value::Bool(true),
            PLAN_FIELDS,
        );
        bounded_plans.push(Value::Object(object));
    }
    let mut bounded_handoffs = Vec::new();
    for handoff in handoffs {
        if open_handoff(handoff) {
            bounded_handoffs.push(handoff.clone());
            continue;
        }
        if !visible_handoff_ids.contains(str_of(handoff, "id")?) {
            continue;
        }
        let mut object = handoff.as_object()?.clone();
        let empty = Value::String(String::new());
        set_field(&mut object, "summaryText", empty, CONTEXT_HANDOFF_FIELDS);
        let detail = Value::Bool(true);
        set_field(
            &mut object,
            "detailInTurnItem",
            detail,
            CONTEXT_HANDOFF_FIELDS,
        );
        bounded_handoffs.push(Value::Object(object));
    }
    let messages = messages_for_bounded_projection(root, &bounded_items)?;

    let mut bounded = root.clone();
    bounded.insert("plans".to_owned(), Value::Array(bounded_plans));
    bounded.insert("contextHandoffs".to_owned(), Value::Array(bounded_handoffs));
    bounded.insert("messages".to_owned(), Value::Array(messages));
    bounded.insert("turnItems".to_owned(), Value::Array(bounded_items));
    bounded.insert("visibleTurnItems".to_owned(), Value::Array(visible));
    Some(Value::Object(bounded))
}

/// `messagesForBoundedProjection(projection, turnItems)`: the window's messages, those of the
/// latest and live runs, delegated completions and workflow scripts.
fn messages_for_bounded_projection(
    root: &Map<String, Value>,
    turn_items: &[Value],
) -> Option<Vec<Value>> {
    let mut retained_message_ids = HashSet::new();
    for item in turn_items {
        if item.get("messageId").is_some() {
            retained_message_ids.insert(id_string(item, "messageId")?);
        }
    }
    let runs = array_field(root, "runs")?;
    let mut latest_run: Option<(&Value, i64)> = None;
    for run in runs {
        let ordinal = run.get("ordinal")?.as_i64()?;
        if latest_run.is_none_or(|(_, latest)| ordinal > latest) {
            latest_run = Some((run, ordinal));
        }
    }
    let latest_run_id = latest_run.and_then(|(run, _)| str_of(run, "id"));
    let mut retained_run_ids = HashSet::new();
    for run in runs {
        let live = matches!(
            str_of(run, "status"),
            Some("preparing" | "starting" | "running" | "waiting" | "queued")
        );
        if live || (latest_run_id.is_some() && str_of(run, "id") == latest_run_id) {
            retained_run_ids.insert(str_of(run, "id")?.to_owned());
            retained_message_ids.insert(id_string(run, "userMessageId")?);
        }
    }
    let mut messages = Vec::new();
    for message in array_field(root, "messages")? {
        let keep = retained_message_ids.contains(str_of(message, "id")?)
            || str_of(message, "runId").is_some_and(|run_id| retained_run_ids.contains(run_id))
            || message.get("delegatedCompletion").is_some()
            || message.get("workflowScript") == Some(&Value::Bool(true));
        if keep {
            messages.push(message.clone());
        }
    }
    Some(messages)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::thread_projection::{ThreadProjectionRead, read_thread_projection};
    use crate::thread_projection_window::{
        SnapshotWindowOptions, THREAD_HISTORY_SNAPSHOT_ROW_LIMIT, ThreadSnapshotWindowRead,
        get_thread_snapshot_window,
    };
    use pretty_assertions::assert_eq;
    use rusqlite::Connection;
    use serde_json::json;

    // Recorded by `rust/fixtures/golden/thread_projection/generate.mts`: `wire_<thread>.json` is
    // `projectThreadProjectionForWire(getThreadProjection(thread))`, and `rpc_<thread>.json` what
    // `orchestration.getThreadProjection` sends for the thread, both encoded.
    const SCHEMA: &str = include_str!("../../../fixtures/golden/thread_projection/schema.sql");
    const WORLD: &str = include_str!("../../../fixtures/golden/thread_projection/world.sql");
    const FORKS: &str = include_str!("../../../fixtures/golden/thread_projection/forks.sql");
    const WORK: &str = include_str!("../../../fixtures/golden/thread_projection/work.sql");
    const WIRE: &str = include_str!("../../../fixtures/golden/thread_projection/wire.sql");

    fn open(world: &str) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(world).unwrap();
        connection
    }

    fn golden(name: &str) -> Value {
        let path = format!(
            "{}/../../fixtures/golden/thread_projection/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn text(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    /// `wire_<thread>`: the wire projection, or the store error of the unwindowed read.
    fn check_wire(connection: &Connection, thread_id: &str) {
        let expected = golden(&format!("wire_{thread_id}"));
        let actual = match read_thread_projection(connection, thread_id).unwrap() {
            ThreadProjectionRead::Projection(projection) => {
                project_thread_projection_for_wire(&projection).expect("projects")
            }
            ThreadProjectionRead::ThreadNotFound(id) => {
                json!({"error": "ProjectionStoreThreadNotFoundError", "threadId": id})
            }
            ThreadProjectionRead::ReadError(id) => {
                json!({"error": "ProjectionStoreReadError", "threadId": id})
            }
            ThreadProjectionRead::Deferred => panic!("hands back {thread_id}"),
        };
        assert_eq!(text(&actual), text(&expected), "wire_{thread_id}");
    }

    /// `rpc_<thread>`: the bounded wire projection of the 77-row snapshot window, or the store
    /// error the RPC error wraps.
    fn check_rpc(connection: &Connection, thread_id: &str) {
        let expected = golden(&format!("rpc_{thread_id}"));
        let options = SnapshotWindowOptions {
            row_limit: THREAD_HISTORY_SNAPSHOT_ROW_LIMIT,
            ..SnapshotWindowOptions::default()
        };
        let read = get_thread_snapshot_window(connection, thread_id, &options).unwrap();
        match read {
            ThreadSnapshotWindowRead::Snapshot(snapshot) => {
                let actual = bounded_thread_projection_for_wire(&snapshot.projection)
                    .unwrap_or_else(|| panic!("hands back {thread_id}"));
                assert_eq!(text(&actual), text(&expected), "rpc_{thread_id}");
            }
            ThreadSnapshotWindowRead::ThreadNotFound(id) => {
                let store = &expected["error"]["cause"]["cause"];
                assert_eq!(store["name"], "ProjectionStoreThreadNotFoundError");
                let message = format!("No orchestration projection exists for thread {id}.");
                assert_eq!(store["message"], json!(message), "rpc_{thread_id}");
            }
            ThreadSnapshotWindowRead::ReadError(_) => {
                let store = &expected["error"]["cause"]["cause"];
                assert_eq!(store["name"], "ProjectionStoreReadError", "rpc_{thread_id}");
            }
            ThreadSnapshotWindowRead::Deferred => panic!("hands back {thread_id}"),
        }
    }

    fn check_both(connection: &Connection, thread_ids: &[&str]) {
        for thread_id in thread_ids {
            check_wire(connection, thread_id);
            check_rpc(connection, thread_id);
        }
    }

    #[test]
    fn thread_projection_wire_local_world() {
        let connection = open(WORLD);
        check_both(
            &connection,
            &[
                "plain", "side", "rolled", "pending", "nodefork", "ptfork", "broken", "missing",
            ],
        );
    }

    #[test]
    fn thread_projection_wire_forks() {
        let connection = open(FORKS);
        check_both(
            &connection,
            &[
                "f1", "f2", "fbefore", "fafter", "fdeleted", "fnorun", "fmissing", "fbadsrc", "c1",
                "self", "fturns", "fquiet", "gone",
            ],
        );
    }

    #[test]
    fn thread_projection_wire_deferred_work() {
        let connection = open(WORK);
        check_both(&connection, &["turns"]);
        check_rpc(&connection, "work");
        check_rpc(&connection, "inline");
    }

    #[test]
    fn thread_projection_wire_trims_large_rows() {
        // Long command output, large dynamic tool values, failed diffs, long subagent bodies,
        // checkpoints over 200 files, plans and handoffs outside the window.
        let connection = open(WIRE);
        check_both(&connection, &["wire", "team"]);
        // A team session's byte budget drops whole older turns.
        check_rpc(&connection, "heavy");
    }

    #[test]
    fn thread_projection_wire_truncates_like_node() {
        assert_eq!(truncate_detail("short", 64), "short");
        let marker = TRUNCATION_MARKER.len();
        let cut = truncate_detail(&"é".repeat(40), marker + 5);
        assert_eq!(cut, format!("éé{TRUNCATION_MARKER}"));
        assert_eq!(cut.len(), marker + 4);
        // A surrogate pair split by the UTF-16 prefix is dropped.
        let emoji = format!("ab😀{}", "c".repeat(64));
        assert_eq!(
            truncate_detail(&emoji, marker + 3),
            format!("ab{TRUNCATION_MARKER}")
        );
        // Truncated text truncates to itself.
        let long = "x".repeat(MAX_DETAIL_STRING_BYTES * 2);
        let once = truncate_detail(&long, MAX_DETAIL_STRING_BYTES);
        assert_eq!(once.len(), MAX_DETAIL_STRING_BYTES);
        assert_eq!(truncate_detail(&once, MAX_DETAIL_STRING_BYTES), once);
    }

    #[test]
    fn thread_projection_wire_summarizes_dynamic_values() {
        assert_eq!(
            summarize_dynamic_value(&json!({"a": 1})),
            Some(json!({"a": 1}))
        );
        let blank = Value::String(" \n ".repeat(6_000));
        assert_eq!(
            summarize_dynamic_value(&blank),
            Some(json!({"summary": "Large tool output", "truncated": true}))
        );
        let spaced = Value::String(format!("  a \t b\nnext{}", "x".repeat(20_000)));
        assert_eq!(
            summarize_dynamic_value(&spaced),
            Some(json!({"summary": "a b", "truncated": true}))
        );
        let huge = json!([1e21, "x".repeat(20_000)]);
        let summary = summarize_dynamic_value(&huge).unwrap();
        assert!(summary["summary"].as_str().unwrap().starts_with("[1e+21,"));
    }

    #[test]
    fn thread_projection_wire_hands_back_an_answer_with_a_number_it_does_not_count() {
        let mut projection = json!({
            "checkpoints": [],
            "contextHandoffs": [],
            "turnItems": [{"id": "item", "threadId": "t", "type": "dynamic_tool",
                "toolName": null, "input": {"id": 1e21}}],
            "visibleTurnItems": [],
        });
        assert!(project_thread_projection_for_wire(&projection).is_some());
        assert_eq!(bounded_thread_projection_for_wire(&projection), None);
        let items = projection["turnItems"].take();
        projection["turnItems"] = json!([]);
        projection["visibleTurnItems"] = json!([{"item": items[0]}]);
        assert_eq!(bounded_thread_projection_for_wire(&projection), None);
    }

    #[test]
    fn thread_projection_wire_matches_team_tools() {
        for name in [
            "team_cancel",
            "t3-code.team_queue_add",
            "mcp__t3-code__TEAM_HANDOFF",
            "t3-code_team_queue_send",
            "t3-code_team_queue_move",
            "mcp__t3-code__team_send",
            "t3-code_team_task_return",
            "t3-code_team_task_status",
            "t3-code_team_rule_add",
            "t3-code.team_rule_update",
            "mcp__t3-code__team_rule_remove",
        ] {
            assert!(is_team_coordination_tool(name), "{name}");
        }
        for name in [
            "myteam_cancel",
            "team_queue_add2",
            "team_queue",
            "team_rule_read",
            "",
        ] {
            assert!(!is_team_coordination_tool(name), "{name}");
        }
    }

    #[test]
    fn thread_projection_wire_keeps_the_numbers_of_new_team_cards() {
        let sent = |tool: &str, output: Value| {
            let item =
                json!({"type": "dynamic_tool", "toolName": tool, "input": {}, "output": output});
            project_turn_item(&item).unwrap().value["output"].clone()
        };
        let answer = json!({"message": "Cards #7 to #8. \"a\" is card #7, \"b\" is card #8."});
        let add = "t3-code-b417a7784763b529_team_queue_add";
        assert_eq!(sent(add, json!(answer.to_string())), answer);
        let text = json!({"content": [{"type": "text", "text": answer.to_string()}]});
        assert_eq!(sent(add, text), answer);
        assert_eq!(sent("t3-code_team_send", answer.clone()), Value::Null);
        let failed = json!({"_tag": "OrchestratorMcpFailure", "message": "Card #7 is taken."});
        assert_eq!(sent(add, failed)["message"], Value::Null);
        let long = json!({"message": format!("Card #7. {}", "x".repeat(5_000))});
        assert_eq!(sent(add, long)["message"].as_str().unwrap().len(), 200);
    }

    #[test]
    fn thread_projection_wire_places_added_keys_in_schema_order() {
        let mut object = json!({"type": "command_execution", "input": "ls", "exitCode": 1})
            .as_object()
            .unwrap()
            .clone();
        set_field(
            &mut object,
            "outputOmitted",
            Value::Bool(true),
            COMMAND_EXECUTION_FIELDS,
        );
        set_field(
            &mut object,
            "monitor",
            Value::Bool(true),
            COMMAND_EXECUTION_FIELDS,
        );
        assert_eq!(
            text(&Value::Object(object)),
            r#"{"type":"command_execution","input":"ls","outputOmitted":true,"exitCode":1,"monitor":true}"#
        );
    }
}
