//! Port of `packages/shared/src/orchestrationV2DedupedBodies.ts`.
//!
//! For clients that opt in, the server blanks a turn item's body that its record already carries
//! (message text, checkpoint files, a subagent's prompt and result) and marks the field. The client
//! copies the value back from the record. Only a body equal to the record's is blanked, so the
//! restore is exact.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value};

/// `OrchestrationV2ProjectedTurnItem`: the row's own fields beside its `item`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedTurnItem {
    pub fields: Map<String, Value>,
    pub item: Arc<Value>,
}

/// `OrchestrationV2ThreadProjection`. An item that `visible_turn_items` and `turn_items` share is
/// one `Arc`, as it is one object in TypeScript. `fields` holds everything else.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadProjection {
    pub fields: Map<String, Value>,
    pub turn_items: Vec<Arc<Value>>,
    pub visible_turn_items: Vec<ProjectedTurnItem>,
}

impl ThreadProjection {
    /// Reads the decoded JSON of a projection, whose items are not shared yet. `None` when it has
    /// no item lists.
    pub fn from_json(projection: Value) -> Option<Self> {
        let Value::Object(mut fields) = projection else {
            return None;
        };
        let Some(Value::Array(turn_items)) = fields.shift_remove("turnItems") else {
            return None;
        };
        let Some(Value::Array(rows)) = fields.shift_remove("visibleTurnItems") else {
            return None;
        };
        let row = |row: Value| {
            let Value::Object(mut fields) = row else {
                return None;
            };
            let item = Arc::new(fields.shift_remove("item")?);
            Some(ProjectedTurnItem { fields, item })
        };
        Some(Self {
            fields,
            turn_items: turn_items.into_iter().map(Arc::new).collect(),
            visible_turn_items: rows.into_iter().map(row).collect::<Option<_>>()?,
        })
    }

    pub fn to_json(&self) -> Value {
        let mut projection = self.fields.clone();
        let turn_items = self.turn_items.iter().map(|item| (**item).clone());
        projection.insert("turnItems".to_owned(), turn_items.collect());
        let rows = self.visible_turn_items.iter().map(|row| {
            let mut fields = row.fields.clone();
            fields.insert("item".to_owned(), (*row.item).clone());
            Value::Object(fields)
        });
        projection.insert("visibleTurnItems".to_owned(), rows.collect());
        Value::Object(projection)
    }

    fn records(&self, list: &str) -> impl Iterator<Item = &Value> {
        self.fields
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    }

    /// Whether the row belongs to this thread rather than to one it was forked from.
    pub(crate) fn is_local(&self, row: &ProjectedTurnItem) -> bool {
        let thread_id = self
            .fields
            .get("thread")
            .and_then(|thread| thread.get("id"));
        str_field_of(&row.fields, "visibility") == Some("local")
            || thread_id.is_some_and(|id| row.fields.get("sourceThreadId") == Some(id))
    }
}

fn str_field_of<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    fields.get(key).and_then(Value::as_str)
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn marked(value: &Value, marker: &str) -> bool {
    value.get(marker) == Some(&Value::Bool(true))
}

/// `DedupedBodySource`.
pub trait DedupedBodySource {
    fn message_text(&self, id: &str) -> Option<&str>;
    fn checkpoint_files(&self, id: &str) -> Option<&Value>;
    fn subagent(&self, id: &str) -> Option<&Value>;
}

fn blank(value: &Value, fields: &[(&str, Value, &str)]) -> Arc<Value> {
    let mut value = value.clone();
    if let Some(record) = value.as_object_mut() {
        for (field, empty, marker) in fields {
            record.insert((*field).to_owned(), empty.clone());
            record.insert((*marker).to_owned(), Value::Bool(true));
        }
    }
    Arc::new(value)
}

fn copy_back(value: &Value, fields: &[(&str, &Value, &str)]) -> Arc<Value> {
    let mut value = value.clone();
    if let Some(record) = value.as_object_mut() {
        for (field, body, marker) in fields {
            record.shift_remove(*marker);
            record.insert((*field).to_owned(), (*body).clone());
        }
    }
    Arc::new(value)
}

/// `dedupeSubagentBodies`, for subagent items and for a repeated `subagent.updated`, whose
/// `previous` was sent earlier.
pub fn dedupe_subagent_bodies(value: &Arc<Value>, previous: Option<&Value>) -> Arc<Value> {
    let same = |field: &str| {
        previous.is_some_and(|previous| str_field(previous, field) == str_field(value, field))
    };
    let mut fields = Vec::new();
    if str_field(value, "prompt").is_some_and(|prompt| !prompt.is_empty()) && same("prompt") {
        fields.push(("prompt", Value::String(String::new()), "promptOmitted"));
    }
    if str_field(value, "result").is_some() && same("result") {
        fields.push(("result", Value::Null, "resultOmitted"));
    }
    if fields.is_empty() {
        return Arc::clone(value);
    }
    blank(value, &fields)
}

/// `restoreSubagentBodies`. A marked body whose record is missing, or whose record field is itself
/// still marked, stays blank and marked; the server only blanks bodies it sent, so either means a
/// server bug.
pub fn restore_subagent_bodies(value: &Arc<Value>, previous: Option<&Value>) -> Arc<Value> {
    let Some(previous) = previous else {
        return Arc::clone(value);
    };
    let fields: Vec<_> = [("prompt", "promptOmitted"), ("result", "resultOmitted")]
        .into_iter()
        .filter(|(_, marker)| marked(value, marker) && !marked(previous, marker))
        .map(|(field, marker)| (field, previous.get(field).unwrap_or(&Value::Null), marker))
        .collect();
    if fields.is_empty() {
        return Arc::clone(value);
    }
    copy_back(value, &fields)
}

/// `dedupeTurnItemBodies`. The item it was given when nothing is blanked.
pub fn dedupe_turn_item_bodies(item: &Arc<Value>, source: &impl DedupedBodySource) -> Arc<Value> {
    match str_field(item, "type") {
        Some("user_message" | "assistant_message") => {
            let text = str_field(item, "text").filter(|text| !text.is_empty());
            let record = str_field(item, "messageId").and_then(|id| source.message_text(id));
            if text.is_some() && text == record {
                let empty = Value::String(String::new());
                return blank(item, &[("text", empty, "textOmitted")]);
            }
        }
        Some("checkpoint") => {
            let files = item
                .get("files")
                .filter(|files| files.as_array().is_some_and(|files| !files.is_empty()));
            let record = str_field(item, "checkpointId").and_then(|id| source.checkpoint_files(id));
            if files.is_some() && files == record {
                return blank(item, &[("files", Value::Array(Vec::new()), "filesOmitted")]);
            }
        }
        Some("subagent") => {
            let record = str_field(item, "subagentId").and_then(|id| source.subagent(id));
            return dedupe_subagent_bodies(item, record);
        }
        _ => {}
    }
    Arc::clone(item)
}

/// `restoreTurnItemBodies`. The item it was given when nothing is restored.
pub fn restore_turn_item_bodies(item: &Arc<Value>, source: &impl DedupedBodySource) -> Arc<Value> {
    match str_field(item, "type") {
        Some("user_message" | "assistant_message") if marked(item, "textOmitted") => {
            let record = str_field(item, "messageId").and_then(|id| source.message_text(id));
            if let Some(text) = record {
                let text = Value::String(text.to_owned());
                return copy_back(item, &[("text", &text, "textOmitted")]);
            }
        }
        Some("checkpoint") if marked(item, "filesOmitted") => {
            let record = str_field(item, "checkpointId").and_then(|id| source.checkpoint_files(id));
            if let Some(files) = record {
                return copy_back(item, &[("files", files, "filesOmitted")]);
            }
        }
        Some("subagent") if marked(item, "promptOmitted") || marked(item, "resultOmitted") => {
            let record = str_field(item, "subagentId").and_then(|id| source.subagent(id));
            return restore_subagent_bodies(item, record);
        }
        _ => {}
    }
    Arc::clone(item)
}

type RecordIndex<'a> = OnceCell<HashMap<&'a str, &'a Value>>;

/// `snapshotBodySource`. Builds each index on first lookup, so a snapshot without marked items
/// builds none.
struct SnapshotBodySource<'a> {
    projection: &'a ThreadProjection,
    messages: RecordIndex<'a>,
    checkpoints: RecordIndex<'a>,
    subagents: RecordIndex<'a>,
}

impl<'a> SnapshotBodySource<'a> {
    fn new(projection: &'a ThreadProjection) -> Self {
        Self {
            projection,
            messages: OnceCell::new(),
            checkpoints: OnceCell::new(),
            subagents: OnceCell::new(),
        }
    }

    fn record(&self, index: &RecordIndex<'a>, list: &str, id: &str) -> Option<&'a Value> {
        let index = index.get_or_init(|| {
            self.projection
                .records(list)
                .filter_map(|record| Some((str_field(record, "id")?, record)))
                .collect()
        });
        index.get(id).copied()
    }
}

impl DedupedBodySource for SnapshotBodySource<'_> {
    fn message_text(&self, id: &str) -> Option<&str> {
        str_field(self.record(&self.messages, "messages", id)?, "text")
    }

    fn checkpoint_files(&self, id: &str) -> Option<&Value> {
        self.record(&self.checkpoints, "checkpoints", id)?
            .get("files")
    }

    fn subagent(&self, id: &str) -> Option<&Value> {
        self.record(&self.subagents, "subagents", id)
    }
}

/// `mapLocalTurnItems`. Inherited rows belong to another thread, whose records this projection
/// lacks. Maps each item once, so an item shared by both lists stays one `Arc`. `None` when no item
/// changed.
fn map_local_turn_items(
    projection: &ThreadProjection,
    map: impl Fn(&Arc<Value>) -> Arc<Value>,
) -> Option<ThreadProjection> {
    let mut mapped: HashMap<*const Value, Arc<Value>> = HashMap::new();
    let mut changed = false;
    let mut once = |item: &Arc<Value>| {
        let next = mapped.entry(Arc::as_ptr(item)).or_insert_with(|| map(item));
        changed |= !Arc::ptr_eq(next, item);
        Arc::clone(next)
    };
    let visible_turn_items = projection
        .visible_turn_items
        .iter()
        .map(|row| ProjectedTurnItem {
            fields: row.fields.clone(),
            item: if projection.is_local(row) {
                once(&row.item)
            } else {
                Arc::clone(&row.item)
            },
        })
        .collect();
    let turn_items = projection.turn_items.iter().map(&mut once).collect();
    changed.then(|| ThreadProjection {
        fields: projection.fields.clone(),
        turn_items,
        visible_turn_items,
    })
}

/// `dedupeSnapshotBodies`.
pub fn dedupe_snapshot_bodies(projection: ThreadProjection) -> ThreadProjection {
    let deduped = {
        let source = SnapshotBodySource::new(&projection);
        map_local_turn_items(&projection, |item| dedupe_turn_item_bodies(item, &source))
    };
    deduped.unwrap_or(projection)
}

/// `restoreSnapshotBodies`. Call on every decoded snapshot before reducers or caches see it.
pub fn restore_snapshot_bodies(projection: ThreadProjection) -> ThreadProjection {
    let restored = {
        let source = SnapshotBodySource::new(&projection);
        map_local_turn_items(&projection, |item| restore_turn_item_bodies(item, &source))
    };
    restored.unwrap_or(projection)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::orchestration_v2_bounded_snapshot::{
        bounded_snapshot_projection, omit_local_visible_turn_items,
    };

    const THREAD: &str = "thread:bodies";
    const PARENT: &str = "thread:bodies-parent";
    const AT: &str = "2026-10-01T00:00:00.000Z";

    fn item(id: &str, fields: Value, thread_id: &str) -> Arc<Value> {
        let mut item = json!({
            "id": id, "threadId": thread_id, "runId": null, "nodeId": null,
            "providerThreadId": null, "providerTurnId": null, "nativeItemRef": null,
            "parentItemId": null, "ordinal": 1, "status": "completed", "title": null,
            "startedAt": AT, "completedAt": AT, "updatedAt": AT,
        });
        let Value::Object(fields) = fields else {
            panic!("item fields");
        };
        item.as_object_mut().unwrap().extend(fields);
        Arc::new(item)
    }

    fn message(id: &str, role: &str, text: &str) -> Value {
        let user = role == "user";
        json!({
            "id": id, "threadId": THREAD, "runId": null, "nodeId": null, "role": role,
            "text": text, "attachments": [], "streaming": false,
            "createdBy": if user { "user" } else { "agent" },
            "creationSource": if user { "web" } else { "provider" },
            "createdAt": AT, "updatedAt": AT,
        })
    }

    fn files() -> Value {
        json!([{ "path": "src/a.ts", "kind": "modified", "additions": 3, "deletions": 1 }])
    }

    fn user_message(id: &str, message_id: &str, text: &str) -> Arc<Value> {
        let fields = json!({
            "type": "user_message", "messageId": message_id, "inputIntent": "turn_start",
            "text": text, "attachments": [], "createdBy": "user", "creationSource": "web",
        });
        item(id, fields, THREAD)
    }

    fn assistant_message(id: &str, message_id: &str, text: &str, thread_id: &str) -> Arc<Value> {
        let fields = json!({
            "type": "assistant_message", "messageId": message_id, "text": text, "streaming": false,
        });
        item(id, fields, thread_id)
    }

    fn checkpoint(id: &str, checkpoint_id: &str, files: Value) -> Arc<Value> {
        let fields = json!({
            "type": "checkpoint", "checkpointId": checkpoint_id, "scopeId": "scope", "files": files,
        });
        item(id, fields, THREAD)
    }

    fn row(
        position: usize,
        visibility: &str,
        thread_id: &str,
        item: &Arc<Value>,
    ) -> ProjectedTurnItem {
        let Value::Object(fields) = json!({
            "position": position, "visibility": visibility, "sourceThreadId": thread_id,
            "sourceItemId": item["id"],
        }) else {
            panic!("row fields");
        };
        ProjectedTurnItem {
            fields,
            item: Arc::clone(item),
        }
    }

    fn projection() -> ThreadProjection {
        let local = vec![
            user_message("user", "m-user", "hello"),
            assistant_message("assistant", "m-assistant", "hi there", THREAD),
            assistant_message("stale", "m-stale", "older text", THREAD),
            user_message("empty", "m-empty", ""),
            checkpoint("checkpoint", "c-1", files()),
            checkpoint("orphan-checkpoint", "c-missing", files()),
            checkpoint("no-files", "c-empty", json!([])),
            item(
                "task",
                json!({
                    "type": "subagent", "subagentId": "node:task", "origin": "app_owned",
                    "driver": "codex", "providerInstanceId": "codex", "childThreadId": null,
                    "prompt": "do the task", "result": "partial result",
                }),
                THREAD,
            ),
        ];
        // A fork's inherited row may name a message id this thread also has; its record lives
        // elsewhere.
        let inherited = assistant_message("inherited", "m-assistant", "hi there", PARENT);
        let Value::Object(fields) = json!({
            "thread": { "id": THREAD },
            "messages": [
                message("m-user", "user", "hello"),
                message("m-assistant", "assistant", "hi there"),
                message("m-stale", "assistant", "newer text"),
                message("m-empty", "user", ""),
            ],
            "checkpoints": [{ "id": "c-1", "files": files() }, { "id": "c-empty", "files": [] }],
            "subagents": [
                { "id": "node:task", "prompt": "do the task", "result": "final result" },
            ],
        }) else {
            panic!("projection fields");
        };
        let mut visible_turn_items = vec![row(0, "inherited", PARENT, &inherited)];
        for (index, item) in local.iter().enumerate() {
            visible_turn_items.push(row(index + 1, "local", THREAD, item));
        }
        ThreadProjection {
            fields,
            turn_items: local,
            visible_turn_items,
        }
    }

    fn markers(projection: &ThreadProjection) -> Value {
        let mut found = Map::new();
        for row in &projection.visible_turn_items {
            let marked: Vec<&str> = [
                "textOmitted",
                "filesOmitted",
                "promptOmitted",
                "resultOmitted",
            ]
            .into_iter()
            .filter(|marker| row.item.get(marker).is_some())
            .collect();
            if !marked.is_empty() {
                found.insert(row.item["id"].as_str().unwrap().to_owned(), json!(marked));
            }
        }
        Value::Object(found)
    }

    #[test]
    fn blanks_only_bodies_equal_to_a_record_and_restores_them_exactly() {
        let deduped = dedupe_snapshot_bodies(projection());
        assert_eq!(
            markers(&deduped),
            json!({
                "user": ["textOmitted"],
                "assistant": ["textOmitted"],
                "checkpoint": ["filesOmitted"],
                "task": ["promptOmitted"],
            })
        );
        assert_eq!(restore_snapshot_bodies(deduped), projection());

        // `toBe`: nothing marked, so every item is the one that went in.
        let unmarked = projection();
        let restored = restore_snapshot_bodies(unmarked.clone());
        assert_eq!(restored, unmarked);
        for (after, before) in restored.turn_items.iter().zip(&unmarked.turn_items) {
            assert!(Arc::ptr_eq(after, before));
        }
    }

    #[test]
    fn keeps_items_shared_with_turn_items_as_one_object_so_the_compact_snapshot_still_applies() {
        let compact = omit_local_visible_turn_items(&dedupe_snapshot_bodies(projection())).unwrap();
        assert_eq!(compact.turn_items, Vec::<Arc<Value>>::new());
        assert_eq!(bounded_snapshot_projection(compact, true), projection());
    }

    #[test]
    fn does_not_restore_a_field_from_a_subagent_record_whose_field_is_itself_still_marked() {
        let marked = Arc::new(json!({
            "prompt": "", "result": null, "promptOmitted": true, "resultOmitted": true,
        }));
        let previous = json!({ "prompt": "", "result": "done", "promptOmitted": true });
        assert_eq!(
            *restore_subagent_bodies(&marked, Some(&previous)),
            json!({ "prompt": "", "result": "done", "promptOmitted": true })
        );
        assert!(Arc::ptr_eq(
            &restore_subagent_bodies(&marked, None),
            &marked
        ));
    }

    #[test]
    fn a_repeated_subagent_update_blanks_what_the_previous_one_sent() {
        let update = Arc::new(json!({ "prompt": "do", "result": "done" }));
        assert_eq!(
            *dedupe_subagent_bodies(&update, Some(&json!({ "prompt": "do", "result": null }))),
            json!({ "prompt": "", "promptOmitted": true, "result": "done" })
        );
        let running = Arc::new(json!({ "prompt": "", "result": null }));
        assert!(Arc::ptr_eq(
            &dedupe_subagent_bodies(&running, Some(&running)),
            &running
        ));
    }

    #[test]
    fn reads_and_writes_the_decoded_json() {
        let json = projection().to_json();
        assert_eq!(
            ThreadProjection::from_json(json.clone()).unwrap(),
            projection()
        );
        assert_eq!(json["visibleTurnItems"][1]["item"]["text"], "hello");
        assert_eq!(
            ThreadProjection::from_json(json!({ "turnItems": [] })),
            None
        );
    }
}
