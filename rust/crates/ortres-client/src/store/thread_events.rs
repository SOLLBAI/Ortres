//! `state/orchestrationV2Projection.ts`: applies one thread event to a projection.

use super::row::{Row, upsert};
use super::thread_bodies::{latest_body, restore_subagent, restore_turn_item};
use super::thread_projection::{RowVisibility, Rows, ThreadProjection, VisibleRow};
use super::thread_window::{Window, active_visible, is_visible, should_drop_missing, trim};
use crate::locale_compare::locale_compare;
use serde_json::Value;
use std::sync::Arc;

pub(super) enum Applied {
    Unchanged,
    Changed(ThreadProjection),
    /// This client cannot apply the event, so it needs a fresh snapshot.
    NeedsSnapshot,
}

/// `applyOrchestrationV2ProjectionEvent`. An unknown event changes nothing.
pub(super) fn apply(projection: &ThreadProjection, event: &mut Value, window: Window) -> Applied {
    match reduce(projection, event, window) {
        Applied::Changed(mut next) if window.trim => {
            trim(&mut next);
            Applied::Changed(next)
        }
        other => other,
    }
}

fn find<'a>(rows: &'a Rows, id: &str) -> Option<&'a Row> {
    rows.iter().find(|row| row.id() == id)
}

fn has(row: &Row, key: &str) -> bool {
    row.get(key).is_some()
}

fn is_null(row: &Row, key: &str) -> bool {
    row.get(key).is_none_or(Value::is_null)
}

/// Copies a field the update leaves out from the record already held.
fn keep_field(row: Row, held: Option<&Row>, key: &str) -> Row {
    match held.and_then(|held| held.get(key)) {
        Some(value) if !has(&row, key) => row.with_field(key, value.clone()),
        _ => row,
    }
}

fn reduce(projection: &ThreadProjection, event: &mut Value, window: Window) -> Applied {
    let text = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
    if text("threadId") != projection.thread.id() {
        return Applied::Unchanged;
    }
    let kind = text("type").to_owned();
    let occurred_at: Arc<str> = Arc::from(text("occurredAt"));
    let payload = Row::from(
        event
            .get_mut("payload")
            .map(Value::take)
            .unwrap_or_default(),
    );
    let mut next = projection.clone();
    next.updated_at = occurred_at;
    match kind.as_str() {
        "thread.pull-request-link-updated" => {
            let Some(thread) = update_pull_request_link(&projection.thread, &payload) else {
                return Applied::NeedsSnapshot;
            };
            next.thread = thread;
        }
        "thread.created"
        | "thread.archived"
        | "thread.unarchived"
        | "thread.deleted"
        | "thread.settled"
        | "thread.unsettled"
        | "thread.snoozed"
        | "thread.unsnoozed"
        | "thread.auto-settle-set"
        | "thread.pinned"
        | "thread.unpinned"
        | "thread.pin-reordered"
        | "thread.active-reordered"
        | "thread.metadata-updated"
        | "thread.pull-request-synced"
        | "thread.issue-synced"
        | "thread.runtime-mode-updated"
        | "thread.interaction-mode-updated"
        | "thread.model-selection-updated"
        | "thread.provider-switched"
        | "thread.guest-share-updated" => next.thread = payload,
        // Reading and tagging a thread is not activity in it.
        "thread.visited" | "thread.tags-updated" | "thread.marked-unread" => {
            next.updated_at = Arc::clone(&projection.updated_at);
            next.thread = payload;
        }
        "thread.visit-recorded" => {
            next.updated_at = Arc::clone(&projection.updated_at);
            next.thread = projection.thread.with(|thread| {
                thread["lastVisitedAt"] = payload.get("lastVisitedAt").cloned().unwrap_or_default();
                if let Some(opens) = payload.get("opens") {
                    thread["opens"] = opens.clone();
                }
            });
        }
        "run.created" | "run.updated" => {
            let known = find(&projection.runs, payload.id());
            let started = known.and_then(|run| run.str("status")) == Some("queued")
                && payload.str("status") != Some("queued");
            let run_id = payload.id().to_owned();
            upsert(&mut next.runs, keep_field(payload, known, "output"));
            next.visible_turn_items = active_visible(&next);
            if started {
                restore_queued_user_items(&mut next, &run_id);
            }
        }
        "run.background-work-cancelled" => {
            set_run_field(&mut next, &payload, "restartCancelledBackgroundWork");
        }
        "run.output-submitted" => set_run_field(&mut next, &payload, "output"),
        "run-attempt.created" | "run-attempt.updated" => {
            upsert(&mut next.attempts, payload);
            next.visible_turn_items = active_visible(&next);
        }
        "node.updated" => upsert(&mut next.nodes, payload),
        "subagent.updated" => {
            let known = find(&projection.subagents, payload.id());
            upsert(&mut next.subagents, restore_subagent(payload, known));
        }
        "provider-session.attached" | "provider-session.updated" => {
            upsert(&mut next.provider_sessions, payload);
        }
        "provider-session.detached" => super::row::remove(
            &mut next.provider_sessions,
            payload.str("providerSessionId").unwrap_or_default(),
        ),
        "provider-thread.updated" => {
            let placeholder = payload.str("status") == Some("not_loaded")
                && ["firstRunOrdinal", "nativeThreadRef", "providerSessionId"]
                    .iter()
                    .all(|key| is_null(&payload, key));
            if payload.str("appThreadId") == Some(projection.thread.id()) && !placeholder {
                next.thread = projection
                    .thread
                    .with_field("activeProviderThreadId", payload.id().into());
            }
            upsert(&mut next.provider_threads, payload);
        }
        "provider-turn.updated" => {
            let known = find(&projection.provider_turns, payload.id());
            upsert(
                &mut next.provider_turns,
                keep_field(payload, known, "tokenUsage"),
            );
        }
        "runtime-request.updated" => upsert(&mut next.runtime_requests, payload),
        "message.updated" => upsert(&mut next.messages, payload),
        "plan.updated" => upsert(&mut next.plans, payload),
        "turn-item.updated" => return update_turn_item(projection, next, payload, window),
        "checkpoint-scope.created" => upsert(&mut next.checkpoint_scopes, payload),
        "checkpoint.captured" => upsert(&mut next.checkpoints, payload),
        "checkpoint.rollback-requested" => {}
        "context-handoff.updated" => upsert(&mut next.context_handoffs, payload),
        "context-transfer.created" | "context-transfer.updated" => {
            upsert(&mut next.context_transfers, payload);
        }
        _ => return Applied::Unchanged,
    }
    Applied::Changed(next)
}

/// `applyThreadPullRequestLinkUpdate` for a link held under the very same key. The TypeScript
/// also matches keys its hosting providers normalize, which this client cannot, so `None` asks
/// for a snapshot.
fn update_pull_request_link(thread: &Row, updated: &Row) -> Option<Row> {
    const KEY: [&str; 3] = ["host", "repository", "number"];
    let index = thread
        .get("pullRequests")?
        .as_array()?
        .iter()
        .position(|link| KEY.iter().all(|key| link.get(key) == updated.get(key)))?;
    Some(thread.with(|thread| thread["pullRequests"][index] = updated.value().clone()))
}

fn set_run_field(next: &mut ThreadProjection, payload: &Row, key: &str) {
    let run_id = payload.str("runId").unwrap_or_default();
    if let Some(run) = find(&next.runs, run_id) {
        let run = run.with_field(key, payload.get(key).cloned().unwrap_or_default());
        upsert(&mut next.runs, run);
    }
}

fn update_turn_item(
    projection: &ThreadProjection,
    mut next: ThreadProjection,
    payload: Row,
    window: Window,
) -> Applied {
    let mut item = restore_turn_item(payload, |records, id| latest_body(projection, records, id));
    let index = projection
        .turn_items
        .iter()
        .rposition(|held| held.id() == item.id());
    let previous = index.map(|index| &projection.turn_items[index]);
    if let Some(deferred) = previous.and_then(|previous| previous.get("deferredWork")) {
        item = item.with_field("deferredWork", deferred.clone());
    }
    if window.partial && index.is_none() && should_drop_missing(projection, &item, window) {
        return Applied::Unchanged;
    }
    let is_request = |row: &Row| row.str("type") == Some("run_interrupt_request");
    // Only an interrupt request changes whether other items show.
    let rechecks = is_request(&item) || previous.is_some_and(is_request);
    let turn_items = Arc::make_mut(&mut next.turn_items);
    match index {
        Some(index) => turn_items[index] = item.clone(),
        None => turn_items.push(item.clone()),
    }
    if rechecks {
        next.visible_turn_items = active_visible(&next);
    }
    if is_visible(&next, &item) {
        upsert_visible(&mut next, item, window);
    } else if next
        .visible_turn_items
        .iter()
        .any(|row| &*row.source_item_id == item.id())
    {
        Arc::make_mut(&mut next.visible_turn_items).retain(|row| &*row.source_item_id != item.id());
    }
    Applied::Changed(next)
}

/// `restoreQueuedUserItems`: a user item kept for a queued run shows once the run leaves the
/// queue, and its own update can arrive before or after the run's.
fn restore_queued_user_items(next: &mut ThreadProjection, run_id: &str) {
    let queued: Vec<Row> = next
        .turn_items
        .iter()
        .filter(|item| {
            item.str("runId") == Some(run_id)
                && item.str("type") == Some("user_message")
                && item.str("inputIntent") == Some("queued_turn")
                && is_visible(next, item)
        })
        .cloned()
        .collect();
    for item in queued {
        upsert_visible(next, item, Window::default());
    }
}

/// `upsertVisibleTurnItem`
fn upsert_visible(next: &mut ThreadProjection, item: Row, window: Window) {
    let index = next
        .visible_turn_items
        .iter()
        .rposition(|row| &*row.source_item_id == item.id());
    let row = VisibleRow::local(item);
    if let Some(index) = index {
        let held = &next.visible_turn_items[index];
        if held.visibility == row.visibility
            && held.source_thread_id == row.source_thread_id
            && held.item.ordinal() == row.item.ordinal()
        {
            if !held.item.is(&row.item) {
                Arc::make_mut(&mut next.visible_turn_items)[index] = row;
            }
            return;
        }
    } else if window.partial && should_drop_missing(next, &row.item, window) {
        return;
    }
    let rows = Arc::make_mut(&mut next.visible_turn_items);
    if let Some(index) = index {
        rows.remove(index);
    }
    let ordinal = row.item.ordinal();
    let insertion = rows
        .iter()
        .position(|candidate| {
            candidate.visibility == RowVisibility::Local
                && candidate
                    .item
                    .ordinal()
                    .cmp(&ordinal)
                    .then_with(|| locale_compare(candidate.item.id(), row.item.id()))
                    .is_gt()
        })
        .unwrap_or(rows.len());
    rows.insert(insertion, row);
}
