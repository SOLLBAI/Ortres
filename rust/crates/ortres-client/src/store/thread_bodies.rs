//! `shared/src/orchestrationV2DedupedBodies.ts`: the server blanks a body its record already
//! carries and marks the field; this copies it back. A marked body whose record is missing
//! stays blank and marked.

use super::row::Row;
use super::thread_projection::{ThreadProjection, is_local};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// `restoreSubagentBodies`
pub(super) fn restore_subagent(value: Row, previous: Option<&Row>) -> Row {
    let Some(previous) = previous else {
        return value;
    };
    let fields: Vec<(&str, &str)> = [("prompt", "promptOmitted"), ("result", "resultOmitted")]
        .into_iter()
        .filter(|(_, marker)| value.flag(marker) && !previous.flag(marker))
        .collect();
    if fields.is_empty() {
        return value;
    }
    value.with(|record| {
        for (field, marker) in fields {
            copy_back(record, field, marker, previous.get(field));
        }
    })
}

fn copy_back(record: &mut Value, field: &str, marker: &str, body: Option<&Value>) {
    if let Some(fields) = record.as_object_mut() {
        fields.shift_remove(marker);
        fields.insert(field.to_owned(), body.cloned().unwrap_or_default());
    }
}

/// `restoreTurnItemBodies`. `record` finds a record by the name of its list and its id.
pub(super) fn restore_turn_item<'a>(
    item: Row,
    record: impl Fn(Records, &str) -> Option<&'a Row>,
) -> Row {
    let (field, marker, records, key) = match item.str("type") {
        Some("user_message" | "assistant_message") => {
            ("text", "textOmitted", Records::Messages, "messageId")
        }
        Some("checkpoint") => (
            "files",
            "filesOmitted",
            Records::Checkpoints,
            "checkpointId",
        ),
        Some("subagent") if item.flag("promptOmitted") || item.flag("resultOmitted") => {
            let source = item
                .str("subagentId")
                .and_then(|id| record(Records::Subagents, id));
            return restore_subagent(item, source);
        }
        _ => return item,
    };
    if !item.flag(marker) {
        return item;
    }
    let source = item.str(key).and_then(|id| record(records, id));
    match source.and_then(|source| source.get(field)) {
        Some(body) => item.with(|item| copy_back(item, field, marker, Some(body))),
        None => item,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Records {
    Messages,
    Checkpoints,
    Subagents,
}

/// `latestBodies`: an update repeats a record the stream just sent, so this searches newest
/// first.
pub(super) fn latest_body<'a>(
    projection: &'a ThreadProjection,
    records: Records,
    id: &str,
) -> Option<&'a Row> {
    let rows = match records {
        Records::Messages => &projection.messages,
        Records::Checkpoints => &projection.checkpoints,
        Records::Subagents => &projection.subagents,
    };
    rows.iter().rfind(|row| row.id() == id)
}

/// `restoreSnapshotBodies`. Inherited rows belong to another thread, whose records this one
/// lacks.
pub(super) fn restore_snapshot_bodies(mut projection: ThreadProjection) -> ThreadProjection {
    let index: HashMap<(Records, &str), &Row> = [
        (Records::Messages, &projection.messages),
        (Records::Checkpoints, &projection.checkpoints),
        (Records::Subagents, &projection.subagents),
    ]
    .into_iter()
    .flat_map(|(records, rows)| rows.iter().map(move |row| ((records, row.id()), row)))
    .collect();
    let restore = |item: &Row| {
        restore_turn_item(item.clone(), |records, id| {
            index.get(&(records, id)).copied()
        })
    };
    let turn_items: Vec<Row> = projection.turn_items.iter().map(restore).collect();
    let restored: HashMap<&str, &Row> = turn_items.iter().map(|item| (item.id(), item)).collect();
    let visible = projection
        .visible_turn_items
        .iter()
        .map(|row| {
            let mut row = row.clone();
            if is_local(&projection.thread, &row) {
                // Shares the copy `turn_items` holds, so a body is kept once.
                row.item = match restored.get(&*row.source_item_id) {
                    Some(item) => (*item).clone(),
                    None => restore(&row.item),
                };
            }
            row
        })
        .collect();
    projection.visible_turn_items = Arc::new(visible);
    projection.turn_items = Arc::new(turn_items);
    projection
}
