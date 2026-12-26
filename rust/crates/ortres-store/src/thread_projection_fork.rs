//! Run-fork inheritance for the thread projection: `buildVisibleTurnItems` and what it calls in
//! `ProjectionStore.ts`: `visibleTurnItemsThroughRun`, `forkInheritedRunOrdinals`,
//! `isTurnItemAtOrBeforeRun`, `createInheritedTurnItemVisibility`,
//! `inheritedVisibleTurnItemsFromLocalItems`, `makeForkMarkerTurnItem` and
//! `renumberVisibleTurnItems`, plus the `inheritedRowCount` form a window uses when it only
//! counts the source's rows. `thread_projection::read_projection` and
//! `thread_projection_window` read the source thread (with the `seenThreadIds` guard) and call in
//! here.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::payload_scalars::iso_millis;
use crate::thread_projection::{
    CanonicalProjection, ReadProjection, TurnItemVisibility, active_local_turn_items,
    is_null_or_missing, number_field, projected_turn_item, str_field,
};

/// A projected turn item before `renumberVisibleTurnItems` gives it a position.
struct Row {
    visibility: &'static str,
    source_thread_id: Value,
    source_item_id: Value,
    item: Value,
}

fn field(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

/// `buildVisibleTurnItems({ projection, sourceProjection })` for a run fork whose source was
/// read. `None` hands the read back: a date or field the codecs should have guaranteed is not
/// there or does not parse.
pub(crate) fn build_visible_turn_items(
    projection: &CanonicalProjection,
    source: &ReadProjection,
    source_thread_id: &str,
    source_run_id: &str,
) -> Option<Vec<Value>> {
    let fork_created_at = str_field(&projection.thread, "createdAt")?;
    let mut rows = visible_turn_items_through_run(source, source_run_id, fork_created_at)?;
    let marker = make_fork_marker_turn_item(&projection.thread, source_thread_id, source_run_id)?;
    rows.push(Row {
        visibility: "synthetic",
        source_thread_id: Value::String(source_thread_id.to_owned()),
        source_item_id: field(&marker, "id"),
        item: marker,
    });
    for row in active_local_turn_items(projection) {
        rows.push(Row {
            visibility: "local",
            source_thread_id: field(&row, "sourceThreadId"),
            source_item_id: field(&row, "sourceItemId"),
            item: field(&row, "item"),
        });
    }
    Some(renumber_visible_turn_items(rows, 0))
}

/// `buildVisibleTurnItems({ projection, sourceProjection: null, inheritedRowCount })`: a window
/// that only counted the source's rows numbers the marker and the local rows after them.
pub(crate) fn build_visible_turn_items_after_inherited(
    projection: &CanonicalProjection,
    source_thread_id: &str,
    source_run_id: &str,
    inherited_row_count: usize,
) -> Option<Vec<Value>> {
    let marker = make_fork_marker_turn_item(&projection.thread, source_thread_id, source_run_id)?;
    let mut rows = vec![Row {
        visibility: "synthetic",
        source_thread_id: Value::String(source_thread_id.to_owned()),
        source_item_id: field(&marker, "id"),
        item: marker,
    }];
    for row in active_local_turn_items(projection) {
        rows.push(Row {
            visibility: "local",
            source_thread_id: field(&row, "sourceThreadId"),
            source_item_id: field(&row, "sourceItemId"),
            item: field(&row, "item"),
        });
    }
    Some(renumber_visible_turn_items(rows, inherited_row_count))
}

/// `renumberVisibleTurnItems(rows, offset)`: positions from `offset`.
fn renumber_visible_turn_items(rows: Vec<Row>, offset: usize) -> Vec<Value> {
    rows.into_iter()
        .enumerate()
        .map(|(position, row)| {
            projected_turn_item(
                position + offset,
                row.visibility,
                row.source_thread_id,
                row.source_item_id,
                row.item,
            )
        })
        .collect()
}

/// `makeForkMarkerTurnItem`: the synthetic `fork` item `turn-item:fork:<threadId>`, as Node
/// encodes it. A fork item's `providerThreadId` is an optional key, and the marker has none.
pub(crate) fn make_fork_marker_turn_item(
    target_thread: &Value,
    source_thread_id: &str,
    source_run_id: &str,
) -> Option<Value> {
    let thread_id = str_field(target_thread, "id")?;
    let created_at = field(target_thread, "createdAt");
    Some(json!({
        "id": format!("turn-item:fork:{thread_id}"),
        "threadId": thread_id,
        "runId": null,
        "nodeId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 0,
        "status": "completed",
        "title": "Forked from conversation",
        "startedAt": null,
        "completedAt": created_at,
        "updatedAt": created_at,
        "type": "fork",
        "source": { "type": "run", "threadId": source_thread_id, "runId": source_run_id },
        "targetThreadId": thread_id,
    }))
}

/// `runRolledBackAt` and `isRolledBackBeforeFork`: a run rolled back before the fork was made.
fn is_rolled_back_before_fork(run: &Value, fork_created_at: i64) -> Option<bool> {
    if str_field(run, "status") != Some("rolled_back") || is_null_or_missing(run, "completedAt") {
        return Some(false);
    }
    let rolled_back_at = iso_millis(str_field(run, "completedAt")?)?;
    Some(rolled_back_at < fork_created_at)
}

/// `forkInheritedRunOrdinals(runs, forkCreatedAt)`: run id to ordinal, without the runs rolled
/// back before the fork.
pub(crate) fn fork_inherited_run_ordinals(
    runs: &[Value],
    fork_created_at: i64,
) -> Option<HashMap<&str, f64>> {
    let mut ordinals = HashMap::new();
    for run in runs {
        if is_rolled_back_before_fork(run, fork_created_at)? {
            continue;
        }
        // `new Map(entries)`: a later entry with the same id wins.
        ordinals.insert(str_field(run, "id")?, number_field(run, "ordinal")?);
    }
    Some(ordinals)
}

/// `createInheritedTurnItemVisibility(source)`: rolled-back runs stop hiding their rows (the run
/// ordinals cut the history instead), except that one with a cancelled attempt counts as
/// cancelled, so input it never delivered stays hidden.
pub(crate) fn create_inherited_turn_item_visibility(
    source_runs: &[Value],
    source_attempts: &[Value],
    source_items: &[Value],
) -> TurnItemVisibility {
    let cancelled_run_ids: HashSet<&str> = source_attempts
        .iter()
        .filter(|attempt| str_field(attempt, "status") == Some("cancelled"))
        .filter_map(|attempt| str_field(attempt, "runId"))
        .collect();
    let runs: Vec<Value> = source_runs
        .iter()
        .filter_map(|run| {
            if str_field(run, "status") != Some("rolled_back") {
                return Some(run.clone());
            }
            let id = str_field(run, "id")?;
            cancelled_run_ids.contains(id).then(|| {
                let mut cancelled = run.clone();
                if let Some(object) = cancelled.as_object_mut() {
                    object.insert("status".into(), Value::String("cancelled".into()));
                }
                cancelled
            })
        })
        .collect();
    TurnItemVisibility::new(&runs, source_attempts, source_items)
}

/// `isTurnItemAtOrBeforeRun`: runless items only come with a v1 import's history.
pub(crate) fn is_turn_item_at_or_before_run(
    history_origin: Option<&str>,
    item: &Value,
    run_ordinal_by_id: &HashMap<&str, f64>,
    source_run_ordinal: f64,
) -> bool {
    match str_field(item, "runId") {
        None => history_origin == Some("v1_import"),
        Some(run_id) => run_ordinal_by_id
            .get(run_id)
            .is_some_and(|ordinal| *ordinal <= source_run_ordinal),
    }
}

/// `visibleTurnItemsThroughRun({ sourceProjection, sourceRunId, forkCreatedAt })`.
fn visible_turn_items_through_run(
    source: &ReadProjection,
    source_run_id: &str,
    fork_created_at: &str,
) -> Option<Vec<Row>> {
    let projection = &source.projection;
    let Some(source_run) = projection
        .runs
        .iter()
        .find(|run| str_field(run, "id") == Some(source_run_id))
    else {
        return Some(Vec::new());
    };
    let source_run_ordinal = number_field(source_run, "ordinal")?;
    let fork_created_at = iso_millis(fork_created_at)?;
    let run_ordinal_by_id = fork_inherited_run_ordinals(&projection.runs, fork_created_at)?;
    let visibility = create_inherited_turn_item_visibility(
        &projection.runs,
        &projection.attempts,
        &projection.turn_items,
    );
    let source_thread_id = str_field(&projection.thread, "id");

    // The source's own inherited rows and markers; its local rows come from its items below.
    let mut rows: Vec<Row> = source
        .visible
        .iter()
        .filter(|row| {
            let item = row.get("item").unwrap_or(&Value::Null);
            str_field(item, "threadId") != source_thread_id
                || str_field(item, "type") == Some("fork")
        })
        .map(|row| Row {
            visibility: "inherited",
            source_thread_id: field(row, "sourceThreadId"),
            source_item_id: field(row, "sourceItemId"),
            item: field(row, "item"),
        })
        .collect();

    // `inheritedVisibleTurnItemsFromLocalItems`.
    let history_origin = str_field(&projection.thread, "historyOrigin");
    rows.extend(
        projection
            .turn_items
            .iter()
            .filter(|item| {
                visibility.is_visible(item)
                    && is_turn_item_at_or_before_run(
                        history_origin,
                        item,
                        &run_ordinal_by_id,
                        source_run_ordinal,
                    )
            })
            .map(|item| Row {
                visibility: "inherited",
                source_thread_id: field(item, "threadId"),
                source_item_id: field(item, "id"),
                item: item.clone(),
            }),
    );
    Some(rows)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::thread_projection::{ThreadProjectionRead, read_thread_projection};
    use pretty_assertions::assert_eq;
    use rusqlite::Connection;

    // Recorded by `rust/fixtures/golden/thread_projection/generate.mts` (the `forks` world).
    const SCHEMA: &str = include_str!("../../../fixtures/golden/thread_projection/schema.sql");
    const FORKS: &str = include_str!("../../../fixtures/golden/thread_projection/forks.sql");

    fn open() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(FORKS).unwrap();
        connection
    }

    fn golden(name: &str) -> String {
        let path = format!(
            "{}/../../fixtures/golden/thread_projection/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::to_string(&serde_json::from_str::<Value>(&text).unwrap()).unwrap()
    }

    fn node_output(read: ThreadProjectionRead) -> String {
        let value = match read {
            ThreadProjectionRead::Projection(value) => value,
            ThreadProjectionRead::ThreadNotFound(thread_id) => json!({
                "error": "ProjectionStoreThreadNotFoundError",
                "threadId": thread_id,
            }),
            ThreadProjectionRead::ReadError(thread_id) => json!({
                "error": "ProjectionStoreReadError",
                "threadId": thread_id,
            }),
            ThreadProjectionRead::HandBack => return "hand back".to_owned(),
        };
        serde_json::to_string(&value).unwrap()
    }

    fn check(case: &str, thread_id: &str) {
        let connection = open();
        let read = read_thread_projection(&connection, thread_id).unwrap();
        assert_eq!(node_output(read), golden(case), "{case}");
    }

    #[test]
    fn thread_projection_run_fork() {
        check("run_fork", "f1");
    }

    #[test]
    fn thread_projection_run_fork_two_levels_deep() {
        check("run_fork_two_levels", "f2");
    }

    #[test]
    fn thread_projection_fork_run_rolled_back_before_the_fork() {
        check("fork_run_rolled_back_before_fork", "fbefore");
    }

    #[test]
    fn thread_projection_fork_run_rolled_back_after_the_fork() {
        check("fork_run_rolled_back_after_fork", "fafter");
    }

    #[test]
    fn thread_projection_fork_of_a_deleted_source() {
        check("fork_of_deleted_source", "fdeleted");
    }

    #[test]
    fn thread_projection_fork_run_missing_from_the_source() {
        check("fork_run_missing", "fnorun");
    }

    #[test]
    fn thread_projection_fork_source_missing_or_rejected() {
        check("fork_source_missing", "fmissing");
        check("fork_source_rejected", "fbadsrc");
    }

    #[test]
    fn thread_projection_fork_cycle_guard() {
        check("fork_cycle_c1", "c1");
        check("fork_cycle_c2", "c2");
        check("fork_of_itself", "self");
    }

    #[test]
    fn thread_projection_fork_hands_back_what_the_source_hands_back() {
        let connection = open();
        // Text serde_json cannot parse, which is no proof that Node cannot.
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_turn_items
                 SET payload_json = replace(payload_json, '\"hello\"', '')
                 WHERE turn_item_id = 'item-src-1'",
            )
            .unwrap();
        assert_eq!(
            read_thread_projection(&connection, "f2").unwrap(),
            ThreadProjectionRead::HandBack
        );
    }

    #[test]
    fn thread_projection_local_errors_come_before_the_source() {
        let connection = open();
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_runs
                 SET payload_json = json_set(payload_json, '$.status', 'nope')
                 WHERE run_id = 'run-f1a'",
            )
            .unwrap();
        // f2 reads its source f1 after itself: f1's error carries f1's id.
        assert_eq!(
            read_thread_projection(&connection, "f2").unwrap(),
            ThreadProjectionRead::ReadError("f1".into())
        );
        assert_eq!(
            read_thread_projection(&connection, "f1").unwrap(),
            ThreadProjectionRead::ReadError("f1".into())
        );
    }
}
