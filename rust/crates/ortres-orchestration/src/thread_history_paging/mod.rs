#![allow(dead_code)]

//! Thread history paging shared types and helpers ported from
//! `apps/server/src/orchestration-v2/threadHistoryPaging.ts` (lines 1–317).

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};

pub mod compute_latest_local_turn_ordinal;
pub mod thread_history_turn_starts;

pub const THREAD_HISTORY_PAGE_POLICY: ThreadHistoryPagePolicy = ThreadHistoryPagePolicy {
    max_user_turns: Some(10),
    max_items: 75,
    max_turn_items: Some(500),
    max_encoded_bytes: 1_048_576,
};

pub const TEAM_SESSION_HISTORY_PAGE_POLICY: ThreadHistoryPagePolicy = ThreadHistoryPagePolicy {
    max_user_turns: THREAD_HISTORY_PAGE_POLICY.max_user_turns,
    max_items: THREAD_HISTORY_PAGE_POLICY.max_items,
    max_turn_items: Some(THREAD_HISTORY_PAGE_POLICY.max_items),
    max_encoded_bytes: 256 * 1_024,
};

pub const THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT: usize = 150;

pub const OLDER_THREAD_USER_TURN_LIMIT: usize = 20;

pub fn is_conversation_history_item(item: &Value) -> bool {
    !matches!(
        item.get("type").and_then(Value::as_str),
        Some("command_execution" | "reasoning" | "file_change" | "dynamic_tool")
    )
}

pub const THREAD_HISTORY_MAX_RAW_TURNS: usize = 150;

pub const THREAD_HISTORY_SNAPSHOT_ROW_LIMIT: usize = THREAD_HISTORY_PAGE_POLICY.max_items + 2;

pub const THREAD_HISTORY_TURN_SNAPSHOT_ROW_LIMIT: usize = 502;

const THREAD_HISTORY_CURSOR_MAX_LENGTH: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadHistoryPagePolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_user_turns: Option<usize>,
    pub max_items: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turn_items: Option<usize>,
    pub max_encoded_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadHistoryCursorPayload {
    pub v: i64,
    pub seq: i64,
    pub st: String,
    pub si: String,
    pub p: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inclusive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRow {
    pub position: usize,
    pub visibility: String,
    pub source_thread_id: String,
    pub source_item_id: String,
    pub item: Value,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadHistoryPrefix {
    pub has_user_turn: bool,
    pub started_runs: HashSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectTimelinePageResult<Row> {
    pub items: Vec<Row>,
    pub next_cursor: Option<String>,
    pub has_more_history: bool,
    pub oldest_scanned: Option<Row>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoundedProjectionResult {
    pub projection: Value,
    pub history_cursor: Option<String>,
    pub has_more_history: bool,
    pub latest_local_turn_ordinal: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidThreadHistoryCursorError;

impl fmt::Display for InvalidThreadHistoryCursorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Invalid thread history cursor.")
    }
}

impl std::error::Error for InvalidThreadHistoryCursorError {}

fn js_number_to_string(number: &Number) -> String {
    let Some(value) = number.as_f64() else {
        return number.to_string();
    };
    if !value.is_finite() {
        return number.to_string();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let negative = value.is_sign_negative();
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent_text) = match scientific.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, exponent),
        None => (scientific.as_str(), "0"),
    };
    let digits: String = mantissa
        .chars()
        .filter(|character| *character != '.')
        .collect();
    let Ok(exponent) = exponent_text.parse::<i32>() else {
        return number.to_string();
    };
    let digit_count = digits.len() as i32;
    let n = exponent + 1;
    let mut output = String::new();
    if negative {
        output.push('-');
    }
    if digit_count <= n && n <= 21 {
        output.push_str(&digits);
        for _ in 0..(n - digit_count) {
            output.push('0');
        }
    } else if 0 < n && n <= 21 {
        let split = n as usize;
        if let Some(integer_part) = digits.get(..split) {
            output.push_str(integer_part);
            output.push('.');
            if let Some(fractional_part) = digits.get(split..) {
                output.push_str(fractional_part);
            }
        }
    } else if -6 < n && n <= 0 {
        output.push_str("0.");
        for _ in 0..(-n) {
            output.push('0');
        }
        output.push_str(&digits);
    } else {
        let Some(first) = digits.chars().next() else {
            return number.to_string();
        };
        output.push(first);
        if digits.len() > 1 {
            output.push('.');
            if let Some(rest) = digits.get(1..) {
                output.push_str(rest);
            }
        }
        output.push('e');
        let exponent = n - 1;
        if exponent >= 0 {
            output.push('+');
        }
        output.push_str(&exponent.to_string());
    }
    output
}

fn write_js_json(value: &Value, output: &mut String) {
    match value {
        Value::Null => output.push_str("null"),
        Value::Bool(true) => output.push_str("true"),
        Value::Bool(false) => output.push_str("false"),
        Value::Number(number) => output.push_str(&js_number_to_string(number)),
        Value::String(text) => {
            if let Ok(quoted) = serde_json::to_string(text) {
                output.push_str(&quoted);
            }
        }
        Value::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                write_js_json(item, output);
            }
            output.push(']');
        }
        Value::Object(object) => {
            output.push('{');
            for (index, (key, item)) in object.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                if let Ok(quoted) = serde_json::to_string(key) {
                    output.push_str(&quoted);
                }
                output.push(':');
                write_js_json(item, output);
            }
            output.push('}');
        }
    }
}

pub(crate) fn bytes_of_json(value: &Value) -> usize {
    let mut output = String::new();
    write_js_json(value, &mut output);
    output.len()
}

pub fn projected_row_encoded_bytes(row: &HistoryRow) -> usize {
    serde_json::to_value(row).map_or(0, |value| bytes_of_json(&value))
}

pub fn projected_row_bounded_snapshot_encoded_bytes(row: &Value, thread_id: &str) -> usize {
    let row_bytes = bytes_of_json(row);
    let local = row.get("visibility").and_then(Value::as_str) == Some("local");
    let same_thread = row.get("sourceThreadId").and_then(Value::as_str) == Some(thread_id);
    if local || same_thread {
        return row_bytes + row.get("item").map_or(0, bytes_of_json);
    }
    row_bytes
}

fn renumber_positions(items: &[HistoryRow]) -> Vec<HistoryRow> {
    items
        .iter()
        .enumerate()
        .map(|(position, row)| {
            if row.position == position {
                row.clone()
            } else {
                let mut next = row.clone();
                next.position = position;
                next
            }
        })
        .collect()
}

fn base64url_char(value: u8) -> char {
    match value {
        0..=25 => char::from(b'A' + value),
        26..=51 => char::from(b'a' + value - 26),
        52..=61 => char::from(b'0' + value - 52),
        62 => '-',
        _ => '_',
    }
}

fn base64url_encode(bytes: &[u8]) -> String {
    let mut encoded = String::new();
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(base64url_char(first >> 2));
        encoded.push(base64url_char(((first & 0x03) << 4) | (second >> 4)));
        if chunk.len() > 1 {
            encoded.push(base64url_char(((second & 0x0f) << 2) | (third >> 6)));
        }
        if chunk.len() > 2 {
            encoded.push(base64url_char(third & 0x3f));
        }
    }
    encoded
}

fn base64url_decode(input: &str) -> Vec<u8> {
    let mut decoded = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'-' | b'+' => Some(62),
            b'_' | b'/' => Some(63),
            _ => None,
        };
        let Some(value) = value else {
            continue;
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    decoded
}

fn encode_cursor_payload(payload: &ThreadHistoryCursorPayload) -> String {
    let json = match serde_json::to_string(payload) {
        Ok(json) => json,
        Err(_) => return String::new(),
    };
    base64url_encode(json.as_bytes())
}

pub fn encode_thread_history_cursor(
    snapshot_sequence: i64,
    source_thread_id: &str,
    source_item_id: &str,
    position: i64,
    inclusive: bool,
) -> String {
    encode_cursor_payload(&ThreadHistoryCursorPayload {
        v: 1,
        seq: snapshot_sequence,
        st: source_thread_id.to_string(),
        si: source_item_id.to_string(),
        p: position,
        inclusive: inclusive.then_some(true),
    })
}

fn non_negative_integer(value: &Value) -> Option<i64> {
    if let Some(value) = value.as_i64() {
        return (value >= 0).then_some(value);
    }
    if let Some(value) = value.as_u64() {
        return i64::try_from(value).ok();
    }
    let value = value.as_f64()?;
    (value.is_finite() && value.fract() == 0.0 && value >= 0.0 && value <= i64::MAX as f64)
        .then_some(value as i64)
}

pub fn decode_thread_history_cursor(
    cursor: &str,
) -> Result<ThreadHistoryCursorPayload, InvalidThreadHistoryCursorError> {
    if cursor.is_empty() || cursor.encode_utf16().count() > THREAD_HISTORY_CURSOR_MAX_LENGTH {
        return Err(InvalidThreadHistoryCursorError);
    }
    let bytes = base64url_decode(cursor);
    let json = String::from_utf8_lossy(&bytes);
    let Ok(parsed) = serde_json::from_str::<Value>(&json) else {
        return Err(InvalidThreadHistoryCursorError);
    };
    let Some(object) = parsed.as_object() else {
        return Err(InvalidThreadHistoryCursorError);
    };
    let valid_v = object
        .get("v")
        .and_then(Value::as_f64)
        .is_some_and(|value| value == 1.0);
    let Some(seq) = object.get("seq").and_then(non_negative_integer) else {
        return Err(InvalidThreadHistoryCursorError);
    };
    let Some(st) = object
        .get("st")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return Err(InvalidThreadHistoryCursorError);
    };
    let Some(si) = object
        .get("si")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return Err(InvalidThreadHistoryCursorError);
    };
    let Some(p) = object.get("p").and_then(non_negative_integer) else {
        return Err(InvalidThreadHistoryCursorError);
    };
    let inclusive = match object.get("inclusive") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(InvalidThreadHistoryCursorError),
    };
    if !valid_v {
        return Err(InvalidThreadHistoryCursorError);
    }
    Ok(ThreadHistoryCursorPayload {
        v: 1,
        seq,
        st: st.to_string(),
        si: si.to_string(),
        p,
        inclusive,
    })
}

fn is_thread_history_turn_start(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("user_message")
        && matches!(
            item.get("inputIntent").and_then(Value::as_str),
            Some("turn_start" | "queued_turn")
        )
}

pub const DEFERRED_WORK_ITEM_TYPES: [&str; 6] = [
    "command_execution",
    "reasoning",
    "file_change",
    "file_search",
    "web_search",
    "dynamic_tool",
];

fn is_deferrable_work_item(item: &Value) -> bool {
    item.get("status").and_then(Value::as_str) == Some("completed")
        && item.get("persistentOutput") != Some(&Value::Bool(true))
        && item
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|item_type| DEFERRED_WORK_ITEM_TYPES.contains(&item_type))
}

pub fn is_foldable_work_item(item: &Value) -> bool {
    item.get("runId").is_some_and(|run_id| !run_id.is_null())
        && (item.get("runStatus").and_then(Value::as_str) == Some("completed")
            || item.get("attemptStatus").and_then(Value::as_str) == Some("superseded"))
        && is_deferrable_work_item(item)
}

fn item_ordinal_or_position(row: &HistoryRow) -> i64 {
    row.item
        .get("ordinal")
        .filter(|value| !value.is_null())
        .and_then(|value| {
            value.as_i64().or_else(|| {
                value
                    .as_u64()
                    .and_then(|ordinal| i64::try_from(ordinal).ok())
            })
        })
        .unwrap_or(row.position as i64)
}

pub fn defer_work_history_rows(items: &[HistoryRow]) -> Vec<HistoryRow> {
    let blocked: HashSet<String> = items
        .iter()
        .filter_map(|row| {
            let item = &row.item;
            let run_id = item.get("runId").filter(|value| !value.is_null())?;
            let run_id = run_id.as_str()?;
            let item_type = item.get("type").and_then(Value::as_str);
            let is_blocked = matches!(
                item_type,
                Some("run_interrupt_request" | "run_interrupt_result")
            ) || (item_type == Some("error")
                && item.get("status").and_then(Value::as_str) == Some("failed")
                && item.get("parentItemId").is_none_or(Value::is_null));
            is_blocked.then(|| run_id.to_string())
        })
        .collect();
    let mut segments: HashMap<String, i64> = HashMap::new();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, row) in items.iter().enumerate() {
        let Some(run_id) = row
            .item
            .get("runId")
            .filter(|value| !value.is_null())
            .and_then(Value::as_str)
        else {
            continue;
        };
        if row.item.get("type").and_then(Value::as_str) == Some("user_message") {
            *segments.entry(run_id.to_string()).or_insert(0) += 1;
        }
        if blocked.contains(run_id) || !is_foldable_work_item(&row.item) {
            continue;
        }
        let segment = segments.get(run_id).copied().unwrap_or(0);
        let attempt_id = row
            .item
            .get("attemptId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let key = format!(
            "{}:{}:{}:{}",
            row.source_thread_id, run_id, segment, attempt_id
        );
        groups.entry(key).or_default().push(index);
    }
    let mut omitted: HashSet<usize> = HashSet::new();
    let mut anchors: HashMap<usize, HistoryRow> = HashMap::new();
    for group in groups.values() {
        if group.len() <= THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT {
            continue;
        }
        let first_index = group[0];
        let last_index = group[group.len() - 1];
        for index in &group[1..] {
            omitted.insert(*index);
        }
        let first = &items[first_index];
        let last = &items[last_index];
        let last_ordinal = item_ordinal_or_position(last);
        let deferred_work = json!({
            "cursor": encode_thread_history_cursor(
                0,
                &last.source_thread_id,
                &last.source_item_id,
                last_ordinal,
                true,
            ),
            "itemCount": group.len(),
            "lastOrdinal": last_ordinal,
        });
        let mut anchor = first.clone();
        if let Some(item) = anchor.item.as_object_mut() {
            item.insert("deferredWork".to_string(), deferred_work);
        } else {
            let mut item = Map::new();
            item.insert("deferredWork".to_string(), deferred_work);
            anchor.item = Value::Object(item);
        }
        anchors.insert(first_index, anchor);
    }
    items
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            if omitted.contains(&index) {
                None
            } else {
                Some(anchors.get(&index).cloned().unwrap_or_else(|| row.clone()))
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const NOW: &str = "2026-06-20T00:00:00.000Z";
    const THREAD: &str = "thread-1";
    const RUN: &str = "run-interrupt-1";

    fn make_row(index: usize) -> HistoryRow {
        HistoryRow {
            position: index,
            visibility: "local".to_string(),
            source_thread_id: THREAD.to_string(),
            source_item_id: format!("item-{index}"),
            item: json!({
                "id": format!("item-{index}"),
                "type": "command_execution",
                "threadId": THREAD,
                "runId": null,
                "nodeId": null,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": index + 1,
                "status": "completed",
                "title": format!("Command {index}"),
                "input": format!("cmd-{index}"),
                "output": format!("output-{index}"),
                "exitCode": 0,
                "startedAt": NOW,
                "completedAt": NOW,
                "updatedAt": NOW,
            }),
            extra: Map::new(),
        }
    }

    fn with_work_fields(row: &HistoryRow) -> HistoryRow {
        let mut next = row.clone();
        let item = next.item.as_object_mut().expect("item object");
        item.insert("runId".to_string(), json!(RUN));
        item.insert("runStatus".to_string(), json!("completed"));
        next
    }

    #[test]
    fn defers_completed_work_above_150_items_and_keeps_conversation_and_persistent_rows() {
        let work: Vec<HistoryRow> = (0..151)
            .map(|index| with_work_fields(&make_row(index)))
            .collect();

        assert_eq!(defer_work_history_rows(&work[..150]).len(), 150);

        let deferred_rows = defer_work_history_rows(&work);
        let deferred_work = deferred_rows[0]
            .item
            .get("deferredWork")
            .expect("deferredWork");
        assert_eq!(
            deferred_work.get("itemCount").and_then(Value::as_u64),
            Some(151)
        );
        let cursor = deferred_work
            .get("cursor")
            .and_then(Value::as_str)
            .expect("cursor");
        assert_eq!(decode_thread_history_cursor(cursor).expect("decode").p, 151);

        let superseded: Vec<HistoryRow> = work
            .iter()
            .map(|row| {
                let mut next = row.clone();
                let item = next.item.as_object_mut().expect("item object");
                item.insert("runStatus".to_string(), json!("running"));
                item.insert("attemptId".to_string(), json!("old"));
                item.insert("attemptStatus".to_string(), json!("superseded"));
                next
            })
            .collect();
        let active: Vec<HistoryRow> = work
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let mut next = row.clone();
                next.source_item_id = format!("active-{index}");
                next.position += work.len();
                let item = next.item.as_object_mut().expect("item object");
                item.insert("runStatus".to_string(), json!("running"));
                item.insert("attemptId".to_string(), json!("active"));
                item.insert("attemptStatus".to_string(), json!("running"));
                next
            })
            .collect();
        let attempts = defer_work_history_rows(
            &superseded
                .iter()
                .chain(active.iter())
                .cloned()
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            attempts[0]
                .item
                .get("deferredWork")
                .and_then(|work| work.get("itemCount"))
                .and_then(Value::as_u64),
            Some(151)
        );
        assert_eq!(&attempts[1..], active.as_slice());

        let mut compaction = work[0].clone();
        compaction.source_item_id = "compaction".to_string();
        compaction
            .item
            .as_object_mut()
            .expect("item object")
            .insert("type".to_string(), json!("compaction"));
        let mut persistent = work[0].clone();
        persistent.source_item_id = "render".to_string();
        {
            let item = persistent.item.as_object_mut().expect("item object");
            item.insert("type".to_string(), json!("dynamic_tool"));
            item.insert("persistentOutput".to_string(), json!(true));
        }
        let mut deferred_input: Vec<HistoryRow> = work[..30].to_vec();
        deferred_input.push(compaction.clone());
        deferred_input.push(persistent);
        deferred_input.extend_from_slice(&work[30..]);
        let deferred_rows = defer_work_history_rows(&deferred_input);
        assert_eq!(
            deferred_rows
                .iter()
                .map(|row| row.source_item_id.as_str())
                .collect::<Vec<_>>(),
            vec!["item-0", "compaction", "render"]
        );
        assert_eq!(
            deferred_rows[0]
                .item
                .get("deferredWork")
                .and_then(|work| work.get("itemCount"))
                .and_then(Value::as_u64),
            Some(151)
        );

        for run_status in ["running", "failed", "interrupted", "cancelled"] {
            let rows: Vec<HistoryRow> = work
                .iter()
                .map(|row| {
                    let mut next = row.clone();
                    next.item
                        .as_object_mut()
                        .expect("item object")
                        .insert("runStatus".to_string(), json!(run_status));
                    next
                })
                .collect();
            assert_eq!(defer_work_history_rows(&rows).len(), 151);
        }

        let mut interrupted = compaction.clone();
        interrupted
            .item
            .as_object_mut()
            .expect("item object")
            .insert("type".to_string(), json!("run_interrupt_result"));
        let mut with_interrupted = work.clone();
        with_interrupted.push(interrupted);
        assert_eq!(defer_work_history_rows(&with_interrupted).len(), 152);

        let mut failed = compaction;
        {
            let item = failed.item.as_object_mut().expect("item object");
            item.insert("type".to_string(), json!("error"));
            item.insert("status".to_string(), json!("failed"));
            item.insert("nodeId".to_string(), json!("root-node"));
            item.insert("parentItemId".to_string(), Value::Null);
        }
        let mut with_failed = work;
        with_failed.push(failed);
        assert_eq!(defer_work_history_rows(&with_failed).len(), 152);
    }

    #[test]
    fn encodes_and_decodes_thread_history_cursor_round_trip() {
        let decoded = decode_thread_history_cursor(&encode_thread_history_cursor(
            7, "thread-1", "item-9", 42, true,
        ))
        .expect("decode cursor");
        assert_eq!(
            decoded,
            ThreadHistoryCursorPayload {
                v: 1,
                seq: 7,
                st: "thread-1".to_string(),
                si: "item-9".to_string(),
                p: 42,
                inclusive: Some(true),
            }
        );
        let decoded = decode_thread_history_cursor(&encode_thread_history_cursor(
            7, "thread-1", "item-9", 42, false,
        ))
        .expect("decode cursor");
        assert_eq!(decoded.inclusive, None);
    }

    #[test]
    fn encodes_and_decodes_cursor_payload_round_trip() {
        for inclusive in [None, Some(false), Some(true)] {
            let payload = ThreadHistoryCursorPayload {
                v: 1,
                seq: 2,
                st: "thread-1".to_string(),
                si: "item-1".to_string(),
                p: 3,
                inclusive,
            };
            let encoded = encode_cursor_payload(&payload);
            assert_eq!(
                decode_thread_history_cursor(&encoded).expect("decode payload"),
                payload
            );
        }
    }

    #[test]
    fn enforces_the_cursor_maximum_length() {
        let mut payload = ThreadHistoryCursorPayload {
            v: 1,
            seq: 3,
            st: String::new(),
            si: "s".to_string(),
            p: 2,
            inclusive: None,
        };
        let base_length = serde_json::to_string(&payload).expect("serialize").len();
        payload.st = "a".repeat(3_072 - base_length);
        assert_eq!(
            serde_json::to_string(&payload).expect("serialize").len(),
            3_072
        );
        let encoded = encode_cursor_payload(&payload);
        assert_eq!(encoded.len(), THREAD_HISTORY_CURSOR_MAX_LENGTH);
        assert_eq!(
            decode_thread_history_cursor(&encoded).expect("decode max cursor"),
            payload
        );

        let mut too_long = payload;
        too_long.st.push('a');
        let encoded = encode_cursor_payload(&too_long);
        assert!(encoded.len() > THREAD_HISTORY_CURSOR_MAX_LENGTH);
        assert_eq!(
            decode_thread_history_cursor(&encoded),
            Err(InvalidThreadHistoryCursorError)
        );
        assert_eq!(
            decode_thread_history_cursor(&"A".repeat(THREAD_HISTORY_CURSOR_MAX_LENGTH + 1)),
            Err(InvalidThreadHistoryCursorError)
        );
    }

    #[test]
    fn rejects_invalid_cursors() {
        assert_eq!(
            decode_thread_history_cursor(""),
            Err(InvalidThreadHistoryCursorError)
        );
        assert_eq!(
            decode_thread_history_cursor("!!!!"),
            Err(InvalidThreadHistoryCursorError)
        );
        assert_eq!(
            decode_thread_history_cursor(&base64url_encode(b"{not json")),
            Err(InvalidThreadHistoryCursorError)
        );

        for value in [
            json!({"v": 1, "seq": 0, "st": "t", "si": "s"}),
            json!({"v": 1, "seq": 0, "st": "", "si": "s", "p": 0}),
            json!({"v": 1, "seq": 0, "st": "t", "si": "", "p": 0}),
            json!({"v": 2, "seq": 0, "st": "t", "si": "s", "p": 0}),
            json!({"v": 1, "seq": -1, "st": "t", "si": "s", "p": 0}),
            json!({"v": 1, "seq": 0, "st": "t", "si": "s", "p": -1}),
            json!({"v": 1, "seq": 0, "st": "t", "si": "s", "p": 0, "inclusive": "yes"}),
            json!([]),
        ] {
            let encoded =
                base64url_encode(serde_json::to_string(&value).expect("serialize").as_bytes());
            assert_eq!(
                decode_thread_history_cursor(&encoded),
                Err(InvalidThreadHistoryCursorError),
                "{value}"
            );
        }
    }

    #[test]
    fn history_row_preserves_extra_fields_in_encoded_byte_count() {
        let base_json = json!({
            "position": 1,
            "visibility": "local",
            "sourceThreadId": "thread-1",
            "sourceItemId": "item-1",
            "item": {"id": "item-1", "type": "command_execution"}
        });
        let extra_value = "x".repeat(200);
        let mut extended_json = base_json.clone();
        extended_json
            .as_object_mut()
            .expect("row object")
            .insert("extraField".to_string(), json!(extra_value));

        let plain = serde_json::from_value::<HistoryRow>(base_json.clone()).expect("plain row");
        let with_extra =
            serde_json::from_value::<HistoryRow>(extended_json.clone()).expect("extended row");

        assert_eq!(
            with_extra.extra.get("extraField").and_then(Value::as_str),
            Some(extra_value.as_str())
        );
        assert_eq!(
            serde_json::to_value(&with_extra)
                .expect("serialize row")
                .get("extraField")
                .and_then(Value::as_str),
            Some(extra_value.as_str())
        );
        assert_eq!(
            projected_row_encoded_bytes(&with_extra),
            bytes_of_json(&extended_json)
        );
        assert!(projected_row_encoded_bytes(&with_extra) > projected_row_encoded_bytes(&plain));
        assert!(
            projected_row_bounded_snapshot_encoded_bytes(&extended_json, "thread-1")
                > projected_row_bounded_snapshot_encoded_bytes(&base_json, "thread-1")
        );
    }
}
