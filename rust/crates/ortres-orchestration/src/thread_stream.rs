#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ThreadStream.ts`.

use std::collections::HashMap;

use ortres_store::thread_projection_wire::{
    MAX_WIRE_CHECKPOINT_FILES, project_thread_projection_for_wire,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::thread_history_paging::BoundedProjectionResult;
use crate::thread_history_paging::compute_latest_local_turn_ordinal::build_bounded_thread_projection;

pub const THREAD_RESUME_MAX_REPLAY_EVENTS: usize = 128;

pub const THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES: usize = 1_048_576;

pub const THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES: usize = 1_048_576;

const CHECKPOINT_ITEM_FIELDS: &[&str] = &[
    "checkpointId",
    "scopeId",
    "files",
    "filesTotal",
    "filesOmitted",
];
const CHECKPOINT_FIELDS: &[&str] = &["status", "files", "filesTotal", "capturedAt"];
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub type ThreadSnapshotStreamItem = Value;

#[derive(Debug, Clone)]
pub struct BoundedSnapshotResponseFieldsInput {
    pub bounded: BoundedProjectionResult,
    pub compact_turn_items: bool,
    pub dedupe_bodies: bool,
    pub compact_ids: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BuildBoundedThreadStreamSnapshotInput {
    pub snapshot_sequence: i64,
    pub projection: Value,
    pub compact_turn_items: Option<bool>,
    pub dedupe_bodies: Option<bool>,
    pub compact_ids: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum ThreadResumePlan {
    Replay {
        #[serde(rename = "afterSequence")]
        after_sequence: i64,
        #[serde(rename = "throughSequence")]
        through_sequence: i64,
    },
    Snapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecideThreadResumeInput {
    pub after_sequence: i64,
    pub high_water: i64,
    pub replay_event_count: usize,
    pub replay_encoded_bytes: usize,
}

pub fn is_thread_replay_raw_payload_safe(raw_payload_bytes: usize) -> bool {
    raw_payload_bytes <= THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES
}

pub fn thread_replay_encoded_bytes(items: &[Value], limit: usize) -> usize {
    let mut total = 0usize;
    for item in items {
        total = total.saturating_add(json_encoded_bytes(item));
        if total > limit {
            break;
        }
    }
    total
}

pub fn bounded_snapshot_response_fields(input: BoundedSnapshotResponseFieldsInput) -> Value {
    let BoundedProjectionResult {
        projection: bounded_projection,
        history_cursor,
        has_more_history,
        latest_local_turn_ordinal,
    } = input.bounded;
    let capped = cap_projection_checkpoint_files_for_wire(&bounded_projection);
    let projection = if input.dedupe_bodies {
        dedupe_snapshot_bodies(&capped)
    } else {
        capped
    };
    let compact_projection = if input.compact_turn_items {
        omit_local_visible_turn_items(&projection)
    } else {
        None
    };
    let compacted = compact_projection.is_some();
    let projection = compact_projection.unwrap_or(projection);
    let mut output = Map::new();
    output.insert("projection".to_owned(), projection);
    output.insert(
        "historyCursor".to_owned(),
        history_cursor.map_or(Value::Null, Value::String),
    );
    output.insert("hasMoreHistory".to_owned(), Value::Bool(has_more_history));
    output.insert(
        "latestLocalTurnOrdinal".to_owned(),
        latest_local_turn_ordinal.map_or(Value::Null, Value::from),
    );
    if compacted {
        output.insert("turnItemsOmitLocalVisible".to_owned(), Value::Bool(true));
    }
    if input.compact_ids {
        output.insert("idTable".to_owned(), Value::Bool(true));
    }
    Value::Object(output)
}

pub fn build_bounded_thread_stream_snapshot(
    input: BuildBoundedThreadStreamSnapshotInput,
) -> ThreadSnapshotStreamItem {
    let projection = match project_thread_projection_for_wire(&input.projection) {
        Some(projection) => projection,
        None => input.projection,
    };
    bounded_thread_stream_snapshot_from_wire(BuildBoundedThreadStreamSnapshotInput {
        projection,
        ..input
    })
}

/// [`build_bounded_thread_stream_snapshot`] for a projection already in its wire form.
pub fn bounded_thread_stream_snapshot_from_wire(
    input: BuildBoundedThreadStreamSnapshotInput,
) -> ThreadSnapshotStreamItem {
    let bounded = build_bounded_thread_projection(&input.projection, input.snapshot_sequence, None);
    let fields = bounded_snapshot_response_fields(BoundedSnapshotResponseFieldsInput {
        bounded,
        compact_turn_items: input.compact_turn_items == Some(true),
        dedupe_bodies: input.dedupe_bodies == Some(true),
        compact_ids: input.compact_ids == Some(true),
    });
    let mut output = Map::new();
    output.insert("kind".to_owned(), Value::String("snapshot".to_owned()));
    output.insert(
        "snapshotSequence".to_owned(),
        Value::from(input.snapshot_sequence),
    );
    if let Value::Object(fields) = fields {
        for (key, value) in fields {
            output.insert(key, value);
        }
    }
    Value::Object(output)
}

pub fn decide_thread_resume(input: DecideThreadResumeInput) -> ThreadResumePlan {
    if input.after_sequence > input.high_water
        || input.replay_event_count > THREAD_RESUME_MAX_REPLAY_EVENTS
        || input.replay_encoded_bytes > THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES
    {
        return ThreadResumePlan::Snapshot;
    }
    ThreadResumePlan::Replay {
        after_sequence: input.after_sequence,
        through_sequence: input.high_water,
    }
}

fn json_encoded_bytes(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
}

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

fn is_safe_integer(value: i64) -> bool {
    (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value)
}

fn cap_checkpoint_files(value: &Value, fields: &[&str]) -> Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let Some(files) = object.get("files").and_then(Value::as_array) else {
        return value.clone();
    };
    if files.len() <= MAX_WIRE_CHECKPOINT_FILES || object.contains_key("filesTotal") {
        return value.clone();
    }
    let mut additions: i64 = 0;
    let mut deletions: i64 = 0;
    for file in files {
        let Some(file_additions) = file.get("additions").and_then(Value::as_i64) else {
            return value.clone();
        };
        let Some(file_deletions) = file.get("deletions").and_then(Value::as_i64) else {
            return value.clone();
        };
        let Some(next_additions) = additions.checked_add(file_additions) else {
            return value.clone();
        };
        let Some(next_deletions) = deletions.checked_add(file_deletions) else {
            return value.clone();
        };
        additions = next_additions;
        deletions = next_deletions;
    }
    if !is_safe_integer(additions) || !is_safe_integer(deletions) {
        return value.clone();
    }
    let mut object = object.clone();
    object.insert(
        "files".to_owned(),
        Value::Array(files[..MAX_WIRE_CHECKPOINT_FILES].to_vec()),
    );
    let mut totals = Map::new();
    totals.insert("count".to_owned(), Value::from(files.len()));
    totals.insert("additions".to_owned(), Value::from(additions));
    totals.insert("deletions".to_owned(), Value::from(deletions));
    set_field(&mut object, "filesTotal", Value::Object(totals), fields);
    Value::Object(object)
}

fn cap_checkpoint_item_files(item: &Value) -> Value {
    if item.get("type").and_then(Value::as_str) == Some("checkpoint") {
        cap_checkpoint_files(item, CHECKPOINT_ITEM_FIELDS)
    } else {
        item.clone()
    }
}

fn cap_projection_checkpoint_files_for_wire(projection: &Value) -> Value {
    let Some(root) = projection.as_object() else {
        return projection.clone();
    };
    let Some(checkpoints) = root.get("checkpoints").and_then(Value::as_array) else {
        return projection.clone();
    };
    let Some(turn_items) = root.get("turnItems").and_then(Value::as_array) else {
        return projection.clone();
    };
    let Some(visible_turn_items) = root.get("visibleTurnItems").and_then(Value::as_array) else {
        return projection.clone();
    };
    let capped_checkpoints = checkpoints
        .iter()
        .map(|checkpoint| cap_checkpoint_files(checkpoint, CHECKPOINT_FIELDS))
        .collect::<Vec<_>>();
    let capped_turn_items = turn_items
        .iter()
        .map(cap_checkpoint_item_files)
        .collect::<Vec<_>>();
    let capped_visible_turn_items = visible_turn_items
        .iter()
        .map(|row| {
            let Some(item) = row.get("item") else {
                return row.clone();
            };
            let capped_item = cap_checkpoint_item_files(item);
            if capped_item == *item {
                row.clone()
            } else {
                let mut object = row.as_object().cloned().unwrap_or_default();
                object.insert("item".to_owned(), capped_item);
                Value::Object(object)
            }
        })
        .collect::<Vec<_>>();
    if capped_checkpoints.as_slice() == checkpoints.as_slice()
        && capped_turn_items.as_slice() == turn_items.as_slice()
        && capped_visible_turn_items.as_slice() == visible_turn_items.as_slice()
    {
        return projection.clone();
    }
    let mut root = root.clone();
    root.insert("checkpoints".to_owned(), Value::Array(capped_checkpoints));
    root.insert("turnItems".to_owned(), Value::Array(capped_turn_items));
    root.insert(
        "visibleTurnItems".to_owned(),
        Value::Array(capped_visible_turn_items),
    );
    Value::Object(root)
}

struct SnapshotBodySource<'a> {
    messages: HashMap<&'a str, &'a str>,
    checkpoints: HashMap<&'a str, &'a [Value]>,
    subagents: HashMap<&'a str, &'a Value>,
}

impl<'a> SnapshotBodySource<'a> {
    fn new(projection: &'a Value) -> Self {
        let mut messages = HashMap::new();
        if let Some(records) = projection.get("messages").and_then(Value::as_array) {
            for message in records {
                if let (Some(id), Some(text)) = (
                    message.get("id").and_then(Value::as_str),
                    message.get("text").and_then(Value::as_str),
                ) {
                    messages.insert(id, text);
                }
            }
        }
        let mut checkpoints = HashMap::new();
        if let Some(records) = projection.get("checkpoints").and_then(Value::as_array) {
            for checkpoint in records {
                if let (Some(id), Some(files)) = (
                    checkpoint.get("id").and_then(Value::as_str),
                    checkpoint.get("files").and_then(Value::as_array),
                ) {
                    checkpoints.insert(id, files.as_slice());
                }
            }
        }
        let mut subagents = HashMap::new();
        if let Some(records) = projection.get("subagents").and_then(Value::as_array) {
            for subagent in records {
                if let Some(id) = subagent.get("id").and_then(Value::as_str) {
                    subagents.insert(id, subagent);
                }
            }
        }
        Self {
            messages,
            checkpoints,
            subagents,
        }
    }

    fn message_text(&self, id: Option<&str>) -> Option<&'a str> {
        id.and_then(|id| self.messages.get(id).copied())
    }

    fn checkpoint_files(&self, id: Option<&str>) -> Option<&'a [Value]> {
        id.and_then(|id| self.checkpoints.get(id).copied())
    }

    fn subagent(&self, id: Option<&str>) -> Option<&'a Value> {
        id.and_then(|id| self.subagents.get(id).copied())
    }
}

fn dedupe_subagent_bodies(value: &Value, previous: Option<&Value>) -> Value {
    let prompt = value
        .get("prompt")
        .and_then(Value::as_str)
        .is_some_and(|prompt| {
            !prompt.is_empty()
                && previous
                    .and_then(|previous| previous.get("prompt"))
                    .and_then(Value::as_str)
                    == Some(prompt)
        });
    let result = value.get("result").is_some_and(|result| {
        !result.is_null() && previous.and_then(|previous| previous.get("result")) == Some(result)
    });
    if !prompt && !result {
        return value.clone();
    }
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut object = object.clone();
    if prompt {
        object.insert("prompt".to_owned(), Value::String(String::new()));
        object.insert("promptOmitted".to_owned(), Value::Bool(true));
    }
    if result {
        object.insert("result".to_owned(), Value::Null);
        object.insert("resultOmitted".to_owned(), Value::Bool(true));
    }
    Value::Object(object)
}

fn dedupe_turn_item_bodies(item: &Value, source: &SnapshotBodySource<'_>) -> Value {
    match item.get("type").and_then(Value::as_str) {
        Some("user_message" | "assistant_message") => {
            let Some(text) = item.get("text").and_then(Value::as_str) else {
                return item.clone();
            };
            let message_id = item.get("messageId").and_then(Value::as_str);
            if text.is_empty() || source.message_text(message_id) != Some(text) {
                return item.clone();
            }
            let Some(object) = item.as_object() else {
                return item.clone();
            };
            let mut object = object.clone();
            object.insert("text".to_owned(), Value::String(String::new()));
            object.insert("textOmitted".to_owned(), Value::Bool(true));
            Value::Object(object)
        }
        Some("checkpoint") => {
            let Some(files) = item.get("files").and_then(Value::as_array) else {
                return item.clone();
            };
            let checkpoint_id = item.get("checkpointId").and_then(Value::as_str);
            let Some(record_files) = source.checkpoint_files(checkpoint_id) else {
                return item.clone();
            };
            if files.is_empty() || files.as_slice() != record_files {
                return item.clone();
            }
            let Some(object) = item.as_object() else {
                return item.clone();
            };
            let mut object = object.clone();
            object.insert("files".to_owned(), Value::Array(Vec::new()));
            object.insert("filesOmitted".to_owned(), Value::Bool(true));
            Value::Object(object)
        }
        Some("subagent") => {
            let subagent_id = item.get("subagentId").and_then(Value::as_str);
            dedupe_subagent_bodies(item, source.subagent(subagent_id))
        }
        _ => item.clone(),
    }
}

fn is_local_timeline_row(thread_id: Option<&str>, row: &Value) -> bool {
    row.get("visibility").and_then(Value::as_str) == Some("local")
        || thread_id.is_some_and(|thread_id| {
            row.get("sourceThreadId").and_then(Value::as_str) == Some(thread_id)
        })
}

fn map_local_turn_items<F>(projection: &Value, map: F) -> Value
where
    F: Fn(&Value) -> Value,
{
    let Some(root) = projection.as_object() else {
        return projection.clone();
    };
    let Some(visible_turn_items) = root.get("visibleTurnItems").and_then(Value::as_array) else {
        return projection.clone();
    };
    let Some(turn_items) = root.get("turnItems").and_then(Value::as_array) else {
        return projection.clone();
    };
    let thread_id = root
        .get("thread")
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str);
    let mut changed = false;
    let mut mapped_visible_turn_items = Vec::with_capacity(visible_turn_items.len());
    for row in visible_turn_items {
        if !is_local_timeline_row(thread_id, row) {
            mapped_visible_turn_items.push(row.clone());
            continue;
        }
        let Some(item) = row.get("item") else {
            mapped_visible_turn_items.push(row.clone());
            continue;
        };
        let mapped = map(item);
        if mapped == *item {
            mapped_visible_turn_items.push(row.clone());
        } else {
            let mut object = row.as_object().cloned().unwrap_or_default();
            object.insert("item".to_owned(), mapped);
            mapped_visible_turn_items.push(Value::Object(object));
            changed = true;
        }
    }
    let mut mapped_turn_items = Vec::with_capacity(turn_items.len());
    for item in turn_items {
        let mapped = map(item);
        if mapped != *item {
            changed = true;
        }
        mapped_turn_items.push(mapped);
    }
    if !changed {
        return projection.clone();
    }
    let mut root = root.clone();
    root.insert(
        "visibleTurnItems".to_owned(),
        Value::Array(mapped_visible_turn_items),
    );
    root.insert("turnItems".to_owned(), Value::Array(mapped_turn_items));
    Value::Object(root)
}

pub(crate) fn dedupe_snapshot_bodies(projection: &Value) -> Value {
    let source = SnapshotBodySource::new(projection);
    map_local_turn_items(projection, |item| dedupe_turn_item_bodies(item, &source))
}

fn omit_local_visible_turn_items(projection: &Value) -> Option<Value> {
    let root = projection.as_object()?;
    let visible_turn_items = root.get("visibleTurnItems")?.as_array()?;
    let turn_items = root.get("turnItems")?.as_array()?;
    let thread_id = root
        .get("thread")
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str);
    let mut omitted = 0usize;
    for row in visible_turn_items {
        if !is_local_timeline_row(thread_id, row) {
            continue;
        }
        let item = row.get("item")?;
        if turn_items.get(omitted) != Some(item) {
            return None;
        }
        omitted += 1;
    }
    if omitted == 0 {
        return None;
    }
    let mut output = root.clone();
    output.insert(
        "turnItems".to_owned(),
        Value::Array(turn_items[omitted..].to_vec()),
    );
    Some(Value::Object(output))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const NOW: &str = "2026-09-08T00:00:00.000Z";
    const THREAD_ID: &str = "thread-stream-test";
    const LARGE_PROJECTABLE_OUTPUT_BYTES: usize = 10 * 1_048_576;
    const LARGE_PROJECTABLE_RAW_PAYLOAD_BYTES: usize = 10_486_214;
    const MAX_PROJECTED_DYNAMIC_REPLAY_BYTES: usize = 2_048;

    fn timeline_projection(item_count: usize) -> Value {
        let visible_turn_items = (0..item_count)
            .map(|index| {
                let id = format!("item-{index}");
                let item = json!({
                    "id": id,
                    "type": "command_execution",
                    "threadId": THREAD_ID,
                    "runId": null,
                    "nodeId": null,
                    "providerThreadId": null,
                    "providerTurnId": null,
                    "nativeItemRef": null,
                    "parentItemId": null,
                    "ordinal": index + 1,
                    "status": "completed",
                    "title": format!("Command {index}"),
                    "input": format!("command-{index}"),
                    "output": format!("output-{index}"),
                    "exitCode": 0,
                    "startedAt": NOW,
                    "completedAt": NOW,
                    "updatedAt": NOW,
                });
                json!({
                    "position": index,
                    "visibility": "local",
                    "sourceThreadId": THREAD_ID,
                    "sourceItemId": id,
                    "item": item,
                })
            })
            .collect::<Vec<_>>();
        let turn_items = visible_turn_items
            .iter()
            .map(|row| row["item"].clone())
            .collect::<Vec<_>>();
        json!({
            "thread": {
                "id": THREAD_ID,
                "projectId": "project-stream-test",
                "title": "Thread stream test",
                "providerInstanceId": "codex",
                "modelSelection": null,
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "branch": null,
                "worktreePath": null,
                "activeProviderThreadId": null,
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": THREAD_ID,
                },
                "forkedFrom": null,
                "createdBy": "user",
                "creationSource": "web",
                "createdAt": NOW,
                "updatedAt": NOW,
                "archivedAt": null,
                "settledOverride": null,
                "settledAt": null,
                "deletedAt": null,
            },
            "runs": [],
            "attempts": [],
            "nodes": [],
            "subagents": [],
            "providerSessions": [],
            "providerThreads": [],
            "providerTurns": [],
            "runtimeRequests": [],
            "messages": [],
            "plans": [],
            "turnItems": turn_items,
            "checkpointScopes": [],
            "checkpoints": [],
            "contextHandoffs": [],
            "contextTransfers": [],
            "visibleTurnItems": visible_turn_items,
            "updatedAt": NOW,
        })
    }

    #[test]
    fn replays_when_the_event_count_is_within_the_bound() {
        assert_eq!(
            decide_thread_resume(DecideThreadResumeInput {
                after_sequence: 10,
                high_water: 20_000,
                replay_event_count: THREAD_RESUME_MAX_REPLAY_EVENTS,
                replay_encoded_bytes: THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES,
            }),
            ThreadResumePlan::Replay {
                after_sequence: 10,
                through_sequence: 20_000,
            }
        );
    }

    #[test]
    fn falls_back_to_a_snapshot_when_encoded_replay_bytes_exceed_the_bound() {
        assert_eq!(
            decide_thread_resume(DecideThreadResumeInput {
                after_sequence: 10,
                high_water: 11,
                replay_event_count: 1,
                replay_encoded_bytes: THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES + 1,
            }),
            ThreadResumePlan::Snapshot
        );
    }

    #[test]
    fn falls_back_to_a_snapshot_when_the_client_cursor_is_ahead_of_the_store() {
        assert_eq!(
            decide_thread_resume(DecideThreadResumeInput {
                after_sequence: 50,
                high_water: 40,
                replay_event_count: 0,
                replay_encoded_bytes: 0,
            }),
            ThreadResumePlan::Snapshot
        );
    }

    #[test]
    fn builds_socket_fallback_snapshots_with_a_bounded_timeline_and_history_cursor() {
        let mut projection = timeline_projection(80);
        let side_chat_handoff = json!({
            "id": "side-chat-handoff",
            "transferId": "side-chat-transfer",
            "threadId": THREAD_ID,
            "targetRunId": "side-chat-run",
            "fromProviderThreadIds": [],
            "toProviderThreadId": "side-chat-provider-thread",
            "coveredRunOrdinals": { "from": 1, "to": 1 },
            "strategy": "manual_context",
            "status": "ready",
            "summaryMessageId": null,
            "summaryText": "x".repeat(8_000),
            "delivery": { "nativeThreadId": "native", "status": "inline", "itemIds": [] },
            "createdByProviderInstanceId": null,
            "createdAt": NOW,
            "updatedAt": NOW,
        });
        projection["contextHandoffs"] = json!([side_chat_handoff]);
        let snapshot =
            build_bounded_thread_stream_snapshot(BuildBoundedThreadStreamSnapshotInput {
                snapshot_sequence: 44,
                projection,
                ..Default::default()
            });

        assert_eq!(
            snapshot["projection"]["contextHandoffs"]
                .as_array()
                .expect("context handoffs")
                .iter()
                .map(|handoff| handoff["summaryText"].clone())
                .collect::<Vec<_>>(),
            vec![json!("")]
        );
        assert_eq!(snapshot["kind"], json!("snapshot"));
        assert_eq!(snapshot["snapshotSequence"], json!(44));
        assert_eq!(
            snapshot["projection"]["visibleTurnItems"]
                .as_array()
                .map(Vec::len),
            Some(75)
        );
        assert_eq!(
            snapshot["projection"]["turnItems"].as_array().map(Vec::len),
            Some(75)
        );
        assert!(snapshot["historyCursor"].is_string());
        assert_eq!(snapshot["hasMoreHistory"], json!(true));
        assert_eq!(snapshot["latestLocalTurnOrdinal"], json!(80));
    }

    #[test]
    fn rejects_a_10_mib_raw_replay_even_when_its_projected_form_fits_the_wire_budget() {
        let item = json!({
            "id": "large-dynamic-tool",
            "type": "dynamic_tool",
            "threadId": THREAD_ID,
            "runId": null,
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 1,
            "status": "completed",
            "title": "Large result",
            "toolName": "mcp__test__large_result",
            "input": { "query": "small" },
            "output": { "text": "x".repeat(LARGE_PROJECTABLE_OUTPUT_BYTES) },
            "startedAt": NOW,
            "completedAt": NOW,
            "updatedAt": NOW,
        });
        let event = json!({
            "id": "large-dynamic-tool-event",
            "type": "turn-item.updated",
            "threadId": THREAD_ID,
            "occurredAt": NOW,
            "payload": item,
        });
        let raw_replay = vec![json!({
            "kind": "event",
            "sequence": 10,
            "event": event,
        })];
        let mut projection = timeline_projection(0);
        projection["turnItems"] = json!([item]);
        projection["visibleTurnItems"] = json!([{
            "position": 0,
            "visibility": "local",
            "sourceThreadId": THREAD_ID,
            "sourceItemId": "large-dynamic-tool",
            "item": item,
        }]);
        let projected_projection =
            project_thread_projection_for_wire(&projection).expect("projection projects for wire");
        let projected_item = projected_projection["turnItems"][0].clone();
        let projected_event = json!({
            "id": "large-dynamic-tool-event",
            "type": "turn-item.updated",
            "threadId": THREAD_ID,
            "occurredAt": NOW,
            "payload": projected_item,
        });
        let projected_replay = vec![json!({
            "kind": "event",
            "sequence": 10,
            "event": projected_event,
        })];

        let raw_payload_bytes = json_encoded_bytes(&event["payload"]);
        assert_eq!(raw_payload_bytes, LARGE_PROJECTABLE_RAW_PAYLOAD_BYTES);
        assert!(raw_payload_bytes > THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES);
        assert!(!is_thread_replay_raw_payload_safe(raw_payload_bytes));
        assert!(
            thread_replay_encoded_bytes(&raw_replay, THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES)
                > THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES
        );
        let projected_bytes =
            thread_replay_encoded_bytes(&projected_replay, THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES);
        assert!(projected_bytes <= MAX_PROJECTED_DYNAMIC_REPLAY_BYTES);
        assert_eq!(
            decide_thread_resume(DecideThreadResumeInput {
                after_sequence: 9,
                high_water: 10,
                replay_event_count: projected_replay.len(),
                replay_encoded_bytes: projected_bytes,
            }),
            ThreadResumePlan::Replay {
                after_sequence: 9,
                through_sequence: 10,
            }
        );
    }

    const FORK_PARENT: &str = "thread-stream-parent";

    fn fork_projection() -> Value {
        let base = timeline_projection(6);
        let base_visible = base["visibleTurnItems"]
            .as_array()
            .expect("base visible turn items");
        let local = base_visible[3..]
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let mut row = row.clone();
                row["position"] = json!(index);
                row
            })
            .collect::<Vec<_>>();
        let inherited = base_visible[..3]
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let id = format!("parent-{index}");
                let mut item = row["item"].clone();
                item["id"] = json!(id);
                item["threadId"] = json!(FORK_PARENT);
                json!({
                    "position": index,
                    "visibility": "inherited",
                    "sourceThreadId": FORK_PARENT,
                    "sourceItemId": row["item"]["id"],
                    "item": item,
                })
            })
            .collect::<Vec<_>>();
        let mut request = base["turnItems"][0].clone();
        request["id"] = json!("interrupt-request");
        request["type"] = json!("run_interrupt_request");
        request["ordinal"] = json!(0);
        request["message"] = json!("Stop");
        let turn_items = std::iter::once(request)
            .chain(local.iter().map(|row| row["item"].clone()))
            .collect::<Vec<_>>();
        let visible_turn_items = inherited
            .into_iter()
            .chain(local)
            .enumerate()
            .map(|(position, mut row)| {
                row["position"] = json!(position);
                row
            })
            .collect::<Vec<_>>();
        let mut projection = base;
        projection["turnItems"] = json!(turn_items);
        projection["visibleTurnItems"] = json!(visible_turn_items);
        projection
    }

    fn with_model_selection(mut projection: Value) -> Value {
        projection["thread"]["modelSelection"] = json!({ "instanceId": "codex", "model": "gpt-5" });
        projection
    }

    fn restore_local_visible_turn_items(projection: &Value) -> Value {
        let Some(root) = projection.as_object() else {
            return projection.clone();
        };
        let Some(visible_turn_items) = root.get("visibleTurnItems").and_then(Value::as_array)
        else {
            return projection.clone();
        };
        let Some(turn_items) = root.get("turnItems").and_then(Value::as_array) else {
            return projection.clone();
        };
        let thread_id = root
            .get("thread")
            .and_then(|thread| thread.get("id"))
            .and_then(Value::as_str);
        let local = visible_turn_items
            .iter()
            .filter(|row| is_local_timeline_row(thread_id, row))
            .filter_map(|row| row.get("item").cloned())
            .collect::<Vec<_>>();
        if local.is_empty() {
            return projection.clone();
        }
        let mut restored = local;
        restored.extend(turn_items.iter().cloned());
        let mut root = root.clone();
        root.insert("turnItems".to_owned(), Value::Array(restored));
        Value::Object(root)
    }

    fn restore_subagent_bodies(value: &Value, previous: Option<&Value>) -> Value {
        let Some(previous) = previous else {
            return value.clone();
        };
        let prompt_omitted = value.get("promptOmitted") == Some(&Value::Bool(true));
        let previous_prompt_omitted = previous.get("promptOmitted") == Some(&Value::Bool(true));
        let prompt = prompt_omitted && !previous_prompt_omitted;
        let result_omitted = value.get("resultOmitted") == Some(&Value::Bool(true));
        let previous_result_omitted = previous.get("resultOmitted") == Some(&Value::Bool(true));
        let result = result_omitted && !previous_result_omitted;
        if !prompt && !result {
            return value.clone();
        }
        let Some(object) = value.as_object() else {
            return value.clone();
        };
        let mut rest = object.clone();
        rest.shift_remove("promptOmitted");
        rest.shift_remove("resultOmitted");
        if prompt {
            rest.insert(
                "prompt".to_owned(),
                previous.get("prompt").cloned().unwrap_or(Value::Null),
            );
        } else if prompt_omitted {
            rest.insert("promptOmitted".to_owned(), Value::Bool(true));
        }
        if result {
            rest.insert(
                "result".to_owned(),
                previous.get("result").cloned().unwrap_or(Value::Null),
            );
        } else if result_omitted {
            rest.insert("resultOmitted".to_owned(), Value::Bool(true));
        }
        Value::Object(rest)
    }

    fn restore_turn_item_bodies(item: &Value, source: &SnapshotBodySource<'_>) -> Value {
        match item.get("type").and_then(Value::as_str) {
            Some("user_message" | "assistant_message") => {
                let text = if item.get("textOmitted") == Some(&Value::Bool(true)) {
                    source.message_text(item.get("messageId").and_then(Value::as_str))
                } else {
                    None
                };
                let Some(text) = text else {
                    return item.clone();
                };
                let Some(object) = item.as_object() else {
                    return item.clone();
                };
                let mut rest = object.clone();
                rest.shift_remove("textOmitted");
                rest.insert("text".to_owned(), Value::String(text.to_owned()));
                Value::Object(rest)
            }
            Some("checkpoint") => {
                let files = if item.get("filesOmitted") == Some(&Value::Bool(true)) {
                    source.checkpoint_files(item.get("checkpointId").and_then(Value::as_str))
                } else {
                    None
                };
                let Some(files) = files else {
                    return item.clone();
                };
                let Some(object) = item.as_object() else {
                    return item.clone();
                };
                let mut rest = object.clone();
                rest.shift_remove("filesOmitted");
                rest.insert("files".to_owned(), Value::Array(files.to_vec()));
                Value::Object(rest)
            }
            Some("subagent") => {
                if item.get("promptOmitted") == Some(&Value::Bool(true))
                    || item.get("resultOmitted") == Some(&Value::Bool(true))
                {
                    restore_subagent_bodies(
                        item,
                        source.subagent(item.get("subagentId").and_then(Value::as_str)),
                    )
                } else {
                    item.clone()
                }
            }
            _ => item.clone(),
        }
    }

    fn restore_snapshot_bodies(projection: &Value) -> Value {
        let source = SnapshotBodySource::new(projection);
        map_local_turn_items(projection, |item| restore_turn_item_bodies(item, &source))
    }

    fn bounded_snapshot_projection(snapshot: &Value) -> Value {
        let projection = snapshot.get("projection").expect("snapshot projection");
        let restored = if snapshot
            .get("turnItemsOmitLocalVisible")
            .and_then(Value::as_bool)
            == Some(true)
        {
            restore_local_visible_turn_items(projection)
        } else {
            projection.clone()
        };
        restore_snapshot_bodies(&restored)
    }

    fn assert_restores_exact_opted_out_snapshot(projection: Value) {
        let projection = with_model_selection(projection);
        let full = build_bounded_thread_stream_snapshot(BuildBoundedThreadStreamSnapshotInput {
            snapshot_sequence: 44,
            projection: projection.clone(),
            ..Default::default()
        });
        let compact = build_bounded_thread_stream_snapshot(BuildBoundedThreadStreamSnapshotInput {
            snapshot_sequence: 44,
            projection,
            compact_turn_items: Some(true),
            ..Default::default()
        });

        assert_eq!(full.get("turnItemsOmitLocalVisible"), None);
        assert_eq!(
            compact.get("turnItemsOmitLocalVisible"),
            Some(&Value::Bool(true))
        );
        assert!(
            compact["projection"]["turnItems"]
                .as_array()
                .expect("compact turn items")
                .len()
                < full["projection"]["turnItems"]
                    .as_array()
                    .expect("full turn items")
                    .len()
        );
        let mut compact_fields = compact.as_object().expect("compact snapshot").clone();
        compact_fields.shift_remove("turnItemsOmitLocalVisible");
        compact_fields.insert("projection".to_owned(), full["projection"].clone());
        assert_eq!(Value::Object(compact_fields), full);

        let decoded_full = serde_json::from_slice::<Value>(
            &serde_json::to_vec(&full).expect("encode full snapshot"),
        )
        .expect("decode full snapshot");
        let decoded_compact = serde_json::from_slice::<Value>(
            &serde_json::to_vec(&compact).expect("encode compact snapshot"),
        )
        .expect("decode compact snapshot");
        assert_eq!(decoded_full["kind"], json!("snapshot"));
        assert_eq!(decoded_compact["kind"], json!("snapshot"));
        assert_eq!(
            bounded_snapshot_projection(&decoded_compact),
            decoded_full["projection"]
        );
    }

    #[test]
    fn restores_the_exact_opted_out_snapshot_for_linear_threads() {
        assert_restores_exact_opted_out_snapshot(timeline_projection(80));
    }

    #[test]
    fn restores_the_exact_opted_out_snapshot_for_fork_threads_with_a_retained_interrupt_request() {
        assert_restores_exact_opted_out_snapshot(fork_projection());
    }
}
