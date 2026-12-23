//! Port of `packages/shared/src/orchestrationV2BoundedSnapshot.ts`.

use std::sync::Arc;

use crate::orchestration_v2_deduped_bodies::{
    ProjectedTurnItem, ThreadProjection, restore_snapshot_bodies,
};

/// `isLocalTimelineRow`.
fn is_local_timeline_row(projection: &ThreadProjection, row: &ProjectedTurnItem) -> bool {
    projection.is_local(row)
}

/// `omitLocalVisibleTurnItems`.
pub fn omit_local_visible_turn_items(projection: &ThreadProjection) -> Option<ThreadProjection> {
    let mut omitted = 0;
    for row in &projection.visible_turn_items {
        if !is_local_timeline_row(projection, row) {
            continue;
        }
        // Require object identity so row restoration reproduces the exact entry.
        if !Arc::ptr_eq(projection.turn_items.get(omitted)?, &row.item) {
            return None;
        }
        omitted += 1;
    }
    (omitted > 0).then(|| ThreadProjection {
        fields: projection.fields.clone(),
        turn_items: projection.turn_items[omitted..].to_vec(),
        visible_turn_items: projection.visible_turn_items.clone(),
    })
}

/// `restoreLocalVisibleTurnItems`. Restore marked snapshots before reducers or caches see them.
pub fn restore_local_visible_turn_items(mut projection: ThreadProjection) -> ThreadProjection {
    let mut turn_items: Vec<_> = projection
        .visible_turn_items
        .iter()
        .filter(|row| is_local_timeline_row(&projection, row))
        .map(|row| Arc::clone(&row.item))
        .collect();
    turn_items.append(&mut projection.turn_items);
    projection.turn_items = turn_items;
    projection
}

/// `boundedSnapshotProjection`. Undoes both opt-in compactions; bodies carry their own markers, so
/// they need no flag.
pub fn bounded_snapshot_projection(
    projection: ThreadProjection,
    turn_items_omit_local_visible: bool,
) -> ThreadProjection {
    restore_snapshot_bodies(if turn_items_omit_local_visible {
        restore_local_visible_turn_items(projection)
    } else {
        projection
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;

    const PARENT: &str = "thread:compact-parent";
    const CHILD: &str = "thread:compact-child";

    fn item(thread_id: &str, id: &str, ordinal: u32, kind: &str) -> Arc<Value> {
        let run_id = if kind == "command_execution" {
            Value::Null
        } else {
            json!("run:compact")
        };
        Arc::new(json!({
            "id": id, "type": kind, "threadId": thread_id, "runId": run_id, "nodeId": null,
            "providerThreadId": null, "providerTurnId": null, "nativeItemRef": null,
            "parentItemId": null, "ordinal": ordinal, "status": "completed", "title": id,
            "input": id, "exitCode": 0, "startedAt": null, "completedAt": null,
            "updatedAt": "2026-10-01T00:00:00.000Z",
        }))
    }

    fn command(thread_id: &str, id: &str, ordinal: u32) -> Arc<Value> {
        item(thread_id, id, ordinal, "command_execution")
    }

    fn projection(
        visible: &[(&str, &str, &Arc<Value>)],
        turn_items: &[&Arc<Value>],
    ) -> ThreadProjection {
        let Value::Object(fields) = json!({ "thread": { "id": CHILD } }) else {
            panic!("projection fields");
        };
        let row = |(position, (visibility, thread_id, item)): (
            usize,
            &(&str, &str, &Arc<Value>),
        )| {
            let Value::Object(fields) = json!({
                "visibility": visibility, "sourceThreadId": thread_id, "sourceItemId": item["id"],
                "position": position,
            }) else {
                panic!("row fields");
            };
            ProjectedTurnItem {
                fields,
                item: Arc::clone(item),
            }
        };
        ThreadProjection {
            fields,
            turn_items: turn_items.iter().map(|item| Arc::clone(item)).collect(),
            visible_turn_items: visible.iter().enumerate().map(row).collect(),
        }
    }

    #[test]
    fn round_trips_through_json_as_a_separately_decoded_client_would_see_it() {
        let inherited = [
            command(PARENT, "parent-1", 1),
            command(PARENT, "parent-2", 2),
        ];
        let marker = item(PARENT, "fork-marker", 3, "fork");
        let local = [
            command(CHILD, "child-1", 1),
            command(CHILD, "child-2", 2),
            command(CHILD, "child-3", 3),
        ];
        let retained = item(CHILD, "interrupt-request", 0, "run_interrupt_request");
        let full = projection(
            &[
                ("inherited", PARENT, &inherited[0]),
                ("inherited", PARENT, &inherited[1]),
                ("synthetic", PARENT, &marker),
                ("local", CHILD, &local[0]),
                ("local", CHILD, &local[1]),
                ("local", CHILD, &local[2]),
            ],
            &[&local[0], &local[1], &local[2], &retained],
        );
        let compact = omit_local_visible_turn_items(&full).unwrap();
        assert_eq!(compact.turn_items, [retained]);
        let text = compact.to_json().to_string();
        let wire = ThreadProjection::from_json(serde_json::from_str(&text).unwrap()).unwrap();
        assert_eq!(bounded_snapshot_projection(wire, true), full);
    }

    #[test]
    fn treats_rows_sourced_from_the_thread_itself_as_local() {
        let own = command(CHILD, "own", 1);
        let full = projection(&[("inherited", CHILD, &own)], &[&own]);
        let compact = omit_local_visible_turn_items(&full).unwrap();
        assert_eq!(compact.turn_items, Vec::<Arc<Value>>::new());
        assert_eq!(restore_local_visible_turn_items(compact), full);
    }

    #[test]
    fn refuses_shapes_it_cannot_restore_exactly() {
        let first = command(CHILD, "a", 1);
        let second = command(CHILD, "b", 2);
        let visible = [("local", CHILD, &first), ("local", CHILD, &second)];
        let copy = Arc::new((*first).clone());
        for turn_items in [vec![&second, &first], vec![&copy, &second], vec![&first]] {
            assert_eq!(
                omit_local_visible_turn_items(&projection(&visible, &turn_items)),
                None
            );
        }
    }

    #[test]
    fn without_local_rows_there_is_nothing_to_omit_or_restore() {
        let parent = command(PARENT, "parent-1", 1);
        let own = command(CHILD, "own", 1);
        let full = projection(&[("inherited", PARENT, &parent)], &[&own]);
        assert_eq!(omit_local_visible_turn_items(&full), None);
        assert_eq!(bounded_snapshot_projection(full.clone(), true), full);
    }

    #[test]
    fn restores_marked_bodies_with_and_without_the_flag() {
        let marked = Arc::new(json!({
            "id": "a", "type": "assistant_message", "messageId": "m", "text": "",
            "textOmitted": true,
        }));
        let mut compact = projection(&[("local", CHILD, &marked)], &[]);
        compact.fields.insert(
            "messages".to_owned(),
            json!([{ "id": "m", "text": "hi there" }]),
        );
        let expected = json!({
            "id": "a", "type": "assistant_message", "messageId": "m", "text": "hi there",
        });
        let restored = bounded_snapshot_projection(compact.clone(), true);
        assert_eq!(*restored.turn_items[0], expected);
        let restored = bounded_snapshot_projection(compact, false);
        assert_eq!(*restored.visible_turn_items[0].item, expected);
    }
}
