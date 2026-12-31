//! A recorded thread, for pictures and tests.

use std::sync::Arc;

use gpui_kit::*;
use ortres_client::store::{
    Row, RowVisibility, ThreadProjection, ThreadState, ThreadStatus, VisibleRow,
};
use serde_json::{Value, json};

use super::rows::RowKind;
use super::view::TimelineView;

/// 2026-03-10T09:21:20Z
pub const NOW: i64 = 1_773_134_480_000;

fn table(value: &Value) -> Arc<Vec<Row>> {
    let rows = value.as_array().into_iter().flatten();
    Arc::new(rows.cloned().map(Row::from).collect())
}

fn visible(item: Value) -> VisibleRow {
    let item = Row::from(item);
    VisibleRow {
        visibility: RowVisibility::Local,
        source_thread_id: "thread-1".into(),
        source_item_id: item.id().into(),
        item,
    }
}

/// A thread that is up to date, from its parts under the names the server has for them.
pub fn state(recorded: &Value) -> ThreadState {
    let items = recorded["items"].as_array().into_iter().flatten();
    let part = |name: &str| table(&recorded[name]);
    ThreadState {
        projection: Some(ThreadProjection {
            thread: Row::from(recorded["thread"].clone()),
            runs: part("runs"),
            attempts: part("attempts"),
            nodes: part("nodes"),
            subagents: part("subagents"),
            provider_sessions: part("providerSessions"),
            provider_threads: part("providerThreads"),
            provider_turns: part("providerTurns"),
            runtime_requests: part("runtimeRequests"),
            messages: part("messages"),
            plans: part("plans"),
            turn_items: part("turnItems"),
            checkpoint_scopes: part("checkpointScopes"),
            checkpoints: part("checkpoints"),
            context_handoffs: part("contextHandoffs"),
            context_transfers: part("contextTransfers"),
            visible_turn_items: Arc::new(items.cloned().map(visible).collect()),
            updated_at: "".into(),
        }),
        status: ThreadStatus::Live,
        ..ThreadState::default()
    }
}

/// A thread of `items` alone.
pub fn thread(items: Vec<Value>) -> ThreadState {
    state(&json!({"thread": {"id": "thread-1"}, "items": items}))
}

pub fn conversation() -> ThreadState {
    let recorded = serde_json::from_str(include_str!("recorded.json"));
    state(&recorded.unwrap_or_default())
}

/// Opens every fold, group and step.
pub fn open_everything(view: &mut TimelineView, cx: &mut Context<TimelineView>) {
    // A step shows once its group is open, and that once its turn is.
    for _ in 0..3 {
        let closed: Vec<String> = view
            .rows
            .items
            .iter()
            .filter_map(|row| match &row.kind {
                RowKind::Fold { fold, .. } => (!fold.expanded).then(|| fold.key.to_string()),
                RowKind::Group(group) => (!group.expanded).then(|| group.key.clone()),
                RowKind::Step(step) => {
                    (step.expands && step.body.is_none()).then(|| step.key.clone())
                }
                _ => None,
            })
            .collect();
        for key in closed {
            view.toggle(&key, cx);
        }
    }
}

#[cfg(test)]
pub fn rows(items: Vec<Value>) -> Vec<super::rows::TimelineRow> {
    let mut rows = super::rows::Rows::default();
    if let Some(projection) = &thread(items).projection {
        let visibility = ortres_client::timeline::ToolCallVisibility::ShowAll;
        rows.sync(projection, visibility, None, &super::words::I18n);
    }
    rows.items
}
