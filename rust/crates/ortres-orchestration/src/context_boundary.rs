#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/contextBoundary.ts`.
//!
//! Runs and turn items are the projection's JSON rows, so callers get whole rows back.

use std::collections::HashSet;

use serde_json::Value;

use crate::restart_background_note::{RunStartState, cancelled_before_start};

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

fn ordinal(row: &Value) -> i64 {
    row.get("ordinal").and_then(Value::as_i64).unwrap_or(0)
}

fn is_fresh_context(run: &Value) -> bool {
    run.get("freshContext") == Some(&Value::Bool(true))
}

/// A fresh-session schedule run starts a side conversation; the thread's own one continues past it.
pub fn is_scheduled_fresh_run(run: &Value, turn_items: &[Value]) -> bool {
    if !is_fresh_context(run) {
        return false;
    }
    let run_id = text(run, "id");
    let user_message_id = text(run, "userMessageId");
    // A steering restart replaces userMessageId; the run's first prompt still records its origin.
    // A compacted thread's command read loads these prompts for every fresh-context run.
    let mut prompt: Option<&Value> = None;
    for item in turn_items {
        if text(item, "type") != Some("user_message") {
            continue;
        }
        if text(item, "runId") == run_id {
            if prompt.is_none_or(|prompt| {
                text(prompt, "runId") != run_id || ordinal(item) < ordinal(prompt)
            }) {
                prompt = Some(item);
            }
        } else if prompt.is_none() && text(item, "messageId") == user_message_id {
            prompt = Some(item);
        }
    }
    prompt.is_some_and(|prompt| prompt.get("scheduledTaskId").is_some())
}

/// Ordinal of the latest started fresh-context run. Runs before it never reach a provider again.
pub fn context_boundary_ordinal(runs: &[Value], turn_items: &[Value]) -> i64 {
    let mut boundary = 0;
    for run in runs {
        let state = RunStartState {
            status: text(run, "status").unwrap_or_default(),
            started_at: text(run, "startedAt"),
            restart_continuation_of_run_id: text(run, "restartContinuationOfRunId"),
        };
        if is_fresh_context(run)
            && state.status != "queued"
            && !cancelled_before_start(&state)
            && ordinal(run) > boundary
            && !is_scheduled_fresh_run(run, turn_items)
        {
            boundary = ordinal(run);
        }
    }
    boundary
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnItemsSinceContextBoundary<'a> {
    pub boundary: i64,
    pub turn_items: Vec<&'a Value>,
}

/// Rows of runs from the latest context boundary on; all rows when nothing was cleared.
pub fn turn_items_since_context_boundary<'a>(
    runs: &[Value],
    turn_items: &'a [Value],
) -> TurnItemsSinceContextBoundary<'a> {
    let boundary = context_boundary_ordinal(runs, turn_items);
    if boundary == 0 {
        return TurnItemsSinceContextBoundary {
            boundary,
            turn_items: turn_items.iter().collect(),
        };
    }
    let kept: HashSet<&str> = runs
        .iter()
        .filter(|run| ordinal(run) >= boundary)
        .filter_map(|run| text(run, "id"))
        .collect();
    TurnItemsSinceContextBoundary {
        boundary,
        turn_items: turn_items
            .iter()
            .filter(|item| text(item, "runId").is_some_and(|id| kept.contains(id)))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn run(id: &str, ordinal: i64, fresh: bool, status: &str, started_at: Value) -> Value {
        json!({
            "id": id,
            "ordinal": ordinal,
            "freshContext": fresh,
            "status": status,
            "startedAt": started_at,
            "userMessageId": format!("message-{id}"),
        })
    }

    fn started(id: &str, ordinal: i64, fresh: bool) -> Value {
        run(
            id,
            ordinal,
            fresh,
            "completed",
            json!("2026-01-01T00:00:00.000Z"),
        )
    }

    fn prompt(run_id: Option<&str>, message: &str, ordinal: i64, task: Option<&str>) -> Value {
        let mut item = json!({
            "type": "user_message",
            "runId": run_id,
            "messageId": message,
            "ordinal": ordinal,
        });
        if let Some(task) = task {
            item["scheduledTaskId"] = json!(task);
        }
        item
    }

    #[test]
    fn only_fresh_context_runs_can_be_scheduled_fresh_runs() {
        let items = [prompt(Some("a"), "message-a", 1, Some("task"))];
        assert!(is_scheduled_fresh_run(&started("a", 1, true), &items));
        assert!(!is_scheduled_fresh_run(&started("a", 1, false), &items));
        assert!(!is_scheduled_fresh_run(&json!({ "id": "a" }), &items));
        assert!(!is_scheduled_fresh_run(&started("a", 1, true), &[]));
    }

    #[test]
    fn the_first_prompt_of_the_run_records_its_origin() {
        let fresh = started("a", 1, true);
        let scheduled = prompt(Some("a"), "original", 1, Some("task"));
        let steering = prompt(Some("a"), "message-a", 2, None);
        assert!(is_scheduled_fresh_run(
            &fresh,
            &[scheduled.clone(), steering.clone()]
        ));
        assert!(is_scheduled_fresh_run(&fresh, &[steering, scheduled]));
    }

    #[test]
    fn the_run_message_stands_in_until_the_run_has_its_own_prompt() {
        let fresh = started("a", 1, true);
        let detached = prompt(None, "message-a", 1, Some("task"));
        assert!(is_scheduled_fresh_run(
            &fresh,
            std::slice::from_ref(&detached)
        ));
        assert!(!is_scheduled_fresh_run(
            &fresh,
            &[detached, prompt(Some("a"), "own", 9, None)]
        ));
        assert!(!is_scheduled_fresh_run(
            &fresh,
            &[prompt(Some("b"), "message-b", 1, Some("task"))]
        ));
        let mut other_type = prompt(Some("a"), "message-a", 1, Some("task"));
        other_type["type"] = json!("assistant_message");
        assert!(!is_scheduled_fresh_run(&fresh, &[other_type]));
    }

    #[test]
    fn the_boundary_is_the_latest_started_fresh_run() {
        let runs = [
            started("late", 5, true),
            started("early", 2, true),
            started("plain", 6, false),
            run("queued", 7, true, "queued", Value::Null),
            run("cancelled", 8, true, "cancelled", Value::Null),
            started("scheduled", 9, true),
        ];
        let items = [prompt(
            Some("scheduled"),
            "message-scheduled",
            1,
            Some("task"),
        )];
        assert_eq!(context_boundary_ordinal(&runs, &items), 5);
        assert_eq!(context_boundary_ordinal(&runs, &[]), 9);
        assert_eq!(context_boundary_ordinal(&[], &[]), 0);
    }

    #[test]
    fn a_fresh_run_cancelled_after_it_started_is_a_boundary() {
        let running = run("a", 3, true, "cancelled", json!("2026-01-01T00:00:00.000Z"));
        assert_eq!(context_boundary_ordinal(&[running], &[]), 3);
        let mut continuation = run("a", 3, true, "cancelled", Value::Null);
        continuation["restartContinuationOfRunId"] = json!("before");
        assert_eq!(context_boundary_ordinal(&[continuation], &[]), 3);
    }

    #[test]
    fn keeps_every_row_when_nothing_was_cleared() {
        let items = [
            json!({ "type": "error", "runId": null }),
            json!({ "type": "error", "runId": "a" }),
        ];
        let result = turn_items_since_context_boundary(&[started("a", 1, false)], &items);
        assert_eq!(result.boundary, 0);
        assert_eq!(result.turn_items, items.iter().collect::<Vec<_>>());
    }

    #[test]
    fn keeps_only_rows_of_runs_from_the_boundary_on() {
        let runs = [
            started("a", 1, false),
            started("b", 2, true),
            started("c", 3, false),
        ];
        let items = [
            json!({ "type": "error", "runId": "a" }),
            json!({ "type": "error", "runId": null }),
            json!({ "type": "error", "runId": "b" }),
            json!({ "type": "error", "runId": "c" }),
            json!({ "type": "error", "runId": "unknown" }),
        ];
        let result = turn_items_since_context_boundary(&runs, &items);
        assert_eq!(result.boundary, 2);
        assert_eq!(result.turn_items, [&items[2], &items[3]]);
    }
}
