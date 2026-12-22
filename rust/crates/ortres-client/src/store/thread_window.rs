//! Which rows of a thread show, and the bounded window a live timeline keeps
//! (`orchestrationV2Projection.ts`'s partial timeline).

use super::row::Row;
use super::thread_projection::{RowVisibility, ThreadProjection, VisibleRow, is_local};
use ortres_shared::orchestration_v2_timeline::{
    TimelineRun, TimelineRunAttempt, TimelineTurnItem, create_orchestration_v2_turn_item_visibility,
};
use std::collections::HashSet;
use std::sync::Arc;

/// `PARTIAL_TIMELINE_LIVE_WINDOW_ITEMS`: older rows return through history paging.
pub(super) const LIVE_WINDOW_ROWS: usize = 150;

/// `ApplyOrchestrationV2ProjectionEventOptions`
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Window {
    /// Older history exists that is not loaded.
    pub partial: bool,
    pub latest_local_turn_ordinal: Option<i64>,
    /// Drop the oldest rows past [`LIVE_WINDOW_ROWS`]; off once the reader loaded older ones.
    pub trim: bool,
}

fn owned(row: &Row, key: &str) -> Option<String> {
    row.str(key).map(str::to_owned)
}

fn timeline_item(item: &Row) -> TimelineTurnItem {
    TimelineTurnItem {
        r#type: owned(item, "type").unwrap_or_default(),
        run_id: owned(item, "runId"),
        node_id: owned(item, "nodeId"),
        input_intent: owned(item, "inputIntent"),
    }
}

/// `createOrchestrationV2TurnItemVisibility` over the records of `projection`.
fn visibility(projection: &ThreadProjection) -> impl Fn(&Row) -> bool + use<> {
    let runs: Vec<TimelineRun> = projection
        .runs
        .iter()
        .map(|run| TimelineRun {
            id: run.id().to_owned(),
            status: owned(run, "status").unwrap_or_default(),
            started_at: owned(run, "startedAt"),
        })
        .collect();
    let attempts: Vec<TimelineRunAttempt> = projection
        .attempts
        .iter()
        .map(|attempt| TimelineRunAttempt {
            run_id: owned(attempt, "runId").unwrap_or_default(),
            root_node_id: owned(attempt, "rootNodeId").unwrap_or_default(),
            status: owned(attempt, "status").unwrap_or_default(),
        })
        .collect();
    // The rule reads no other item, and a timeline holds thousands.
    let requests: Vec<TimelineTurnItem> = projection
        .turn_items
        .iter()
        .filter(|item| item.str("type") == Some("run_interrupt_request"))
        .map(timeline_item)
        .collect();
    let visible = create_orchestration_v2_turn_item_visibility(&runs, &attempts, &requests);
    move |item| visible(&timeline_item(item))
}

/// `shouldShowLocalTurnItem`
pub(super) fn is_visible(projection: &ThreadProjection, item: &Row) -> bool {
    visibility(projection)(item)
}

/// `activeVisibleTurnItems`: the same list when nothing hides.
pub(super) fn active_visible(projection: &ThreadProjection) -> Arc<Vec<VisibleRow>> {
    let rows = &projection.visible_turn_items;
    let visible = visibility(projection);
    let keep: Vec<bool> = rows
        .iter()
        .map(|row| row.visibility != RowVisibility::Local || visible(&row.item))
        .collect();
    if keep.iter().all(|keep| *keep) {
        return Arc::clone(rows);
    }
    let kept = rows.iter().zip(keep).filter(|(_, keep)| *keep);
    Arc::new(kept.map(|(row, _)| row.clone()).collect())
}

/// `UNFINISHED_RUN_STATUSES`
fn is_unfinished(run: &Row) -> bool {
    matches!(
        run.str("status"),
        Some("preparing" | "queued" | "starting" | "running" | "waiting")
    )
}

/// `shouldDropMissingPartialTurnItem`: whether an item that is not held belongs to history that
/// is not loaded, rather than being new.
pub(super) fn should_drop_missing(
    projection: &ThreadProjection,
    item: &Row,
    window: Window,
) -> bool {
    let rows = &projection.visible_turn_items;
    if rows.iter().any(|row| &*row.source_item_id == item.id()) {
        return false;
    }
    let ordinal = item.ordinal();
    if let Some(run_id) = item.str("runId") {
        // A queued run keeps the ordinal it got when queued, so a steer sent later can raise
        // the watermark past it. Items of an unfinished run are new.
        let unfinished = projection
            .runs
            .iter()
            .any(|run| run.id() == run_id && is_unfinished(run));
        let follows_loaded = rows.iter().any(|row| {
            row.visibility == RowVisibility::Local
                && row.item.str("runId") == Some(run_id)
                && row.item.ordinal() <= ordinal
        });
        if unfinished || follows_loaded {
            return false;
        }
    }
    window
        .latest_local_turn_ordinal
        .is_some_and(|latest| ordinal <= latest)
        || rows
            .iter()
            .filter(|row| row.visibility == RowVisibility::Local)
            .map(|row| row.item.ordinal())
            .min()
            .is_some_and(|oldest| ordinal < oldest)
}

/// `isOrchestrationV2WorkActive`
fn is_active(item: &Row) -> bool {
    matches!(item.str("status"), Some("pending" | "running" | "waiting"))
}

/// `trimPartialTimeline`: drops the oldest rows and the items and messages only they used.
pub(super) fn trim(projection: &mut ThreadProjection) {
    let excess = projection
        .visible_turn_items
        .len()
        .saturating_sub(LIVE_WINDOW_ROWS);
    if excess > 0 {
        Arc::make_mut(&mut projection.visible_turn_items).drain(..excess);
    }
    let shown: HashSet<&str> = projection
        .visible_turn_items
        .iter()
        .filter(|row| is_local(&projection.thread, row))
        .map(|row| &*row.source_item_id)
        .collect();
    let pending: HashSet<&str> = projection
        .runtime_requests
        .iter()
        .filter(|request| request.str("status") == Some("pending"))
        .map(Row::id)
        .collect();
    let keep_item = |item: &Row| {
        shown.contains(item.id())
            || is_active(item)
            || match item.str("type") {
                Some("run_interrupt_request") => true,
                Some("user_input_request" | "approval_request") => item
                    .str("requestId")
                    .is_some_and(|request| pending.contains(request)),
                Some("user_message") => item.str("inputIntent") == Some("queued_turn"),
                _ => false,
            }
    };
    let turn_items = filtered(&projection.turn_items, keep_item);
    let mut kept_messages: HashSet<&str> = turn_items
        .iter()
        .filter_map(|item| item.str("messageId"))
        .collect();
    // The first of equal ordinals, as the TypeScript keeps.
    let latest = projection
        .runs
        .iter()
        .reduce(|latest, run| {
            if run.ordinal() > latest.ordinal() {
                run
            } else {
                latest
            }
        })
        .map(Row::id);
    let mut kept_runs = HashSet::new();
    for run in projection.runs.iter() {
        if latest == Some(run.id()) || is_unfinished(run) {
            kept_runs.insert(run.id());
            kept_messages.extend(run.str("userMessageId"));
        }
    }
    let messages = filtered(&projection.messages, |message| {
        kept_messages.contains(message.id())
            || message
                .str("runId")
                .is_some_and(|run| kept_runs.contains(run))
            || message.get("delegatedCompletion").is_some()
            || message.flag("workflowScript")
    });
    projection.turn_items = turn_items;
    projection.messages = messages;
}

/// The rows to keep, as the same list when that is all of them.
fn filtered(rows: &Arc<Vec<Row>>, keep: impl Fn(&Row) -> bool) -> Arc<Vec<Row>> {
    if rows.iter().all(&keep) {
        Arc::clone(rows)
    } else {
        Arc::new(rows.iter().filter(|row| keep(row)).cloned().collect())
    }
}
