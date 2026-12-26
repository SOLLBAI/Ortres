//! Delegated tasks and native subagents, as `Orchestrator.ts` reads them.

use std::time::Duration;

use ortres_provider::provider_core::server_subagent_projection::monitor_update_run_ids;
use ortres_shared::js_text::js_trim;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use serde_json::{Value, json};

use super::values::{spread, text};

const DELEGATED_RESULT_INLINE_BYTES: usize = 16_000;

/// `delegatedCompletionWakeDetail`: results inline while they fit, else where to read them.
pub fn delegated_completion_wake_detail(task_ids: &[&str], tasks: &[Value]) -> String {
    let mut remaining_bytes = DELEGATED_RESULT_INLINE_BYTES;
    task_ids
        .iter()
        .map(|task_id| {
            let task = tasks.iter().find(|task| text(task, "id") == Some(task_id));
            // A follow-up gets a fresh task id; the child thread links it to the task
            // delegate_task returned.
            let thread = task
                .and_then(|task| text(task, "childThreadId"))
                .map_or_else(String::new, |id| format!(" in child thread {id}"));
            let title = task
                .and_then(|task| text(task, "title"))
                .map_or_else(String::new, |title| format!(" ({title})"));
            let status = task.map_or_else(
                || " reached a terminal state".to_owned(),
                |task| format!(" [{}]", text(task, "status").unwrap_or_default()),
            );
            let label = format!("Delegated task {task_id}{title}{thread}{status}");
            if let Some(result) = task.and_then(|task| text(task, "result")) {
                let detail = format!("{label}:\n{result}");
                if let Some(remaining) = remaining_bytes.checked_sub(detail.len()) {
                    remaining_bytes = remaining;
                    return detail;
                }
            }
            format!("{label}. Use task_status with taskId {task_id} to read the result.")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `parentTaskSyncRetry`: the delay before retry `attempt` (from 0), `None` once an hour has
/// passed. Startup recovery settles whatever is still missed after it.
pub fn parent_task_sync_retry(attempt: u32, elapsed: Duration) -> Option<Duration> {
    let delay = Duration::from_secs(1u64 << attempt.min(5)).min(Duration::from_secs(30));
    (elapsed <= Duration::from_secs(60 * 60)).then_some(delay)
}

/// `cancelledAppOwnedTask`: Stop ended it, so its result is not delivered to the parent agent.
pub fn cancelled_app_owned_task(task: &Value, now: &str) -> Value {
    spread(
        task,
        json!({
            "status": "cancelled",
            "completedAt": now,
            "updatedAt": now,
            "completionDelivery": { "state": "disposed", "observedByRunId": null },
        }),
    )
}

/// `askedForLinkedMachine`: whether a link card asked for the machine now linked.
pub fn asked_for_linked_machine(card: &Value, linked: &Value) -> bool {
    if card["requestedAccess"] != linked["requestedAccess"] {
        return false;
    }
    if let Some(environment_id) = card.get("environmentId") {
        return Some(environment_id) == linked.get("linkedEnvironmentId");
    }
    if let Some(url) = card.get("url") {
        return linked.get("url") == Some(url);
    }
    let normalize = |row: &Value, key| js_trim(text(row, key).unwrap_or_default()).to_lowercase();
    let hint = normalize(card, "hint");
    !hint.is_empty()
        && hint == normalize(linked, "hint")
        && hint == normalize(linked, "linkedLabel")
}

/// `ranSince`.
pub fn ran_since(run: &Value, floor: &Value) -> bool {
    run["id"] == floor["id"] || super::run_ran_after(run, floor)
}

/// `reportRunsRead`: the walk back to a report is exact when it stops at a run that ran since the
/// floor. `runs_floor` is set when `runs` holds only what ran since it.
pub fn report_runs_read(
    runs: &[Value],
    messages: &[Value],
    runs_floor: Option<&Value>,
    run: &Value,
    report_runs: &[Value],
) -> bool {
    let Some(floor) = runs_floor else {
        return true;
    };
    if text(run, "status") != Some("completed") {
        return true;
    }
    let oldest = report_runs.last().unwrap_or(run);
    if !ran_since(oldest, floor) {
        return false;
    }
    let monitor_runs = monitor_update_run_ids(messages);
    runs.iter().any(|candidate| {
        candidate["id"] != run["id"]
            && !candidate["startedAt"].is_null()
            && text(candidate, "status") != Some("rolled_back")
            && !text(candidate, "id").is_some_and(|id| monitor_runs.contains(id))
            && super::run_ran_after(oldest, candidate)
            && ran_since(candidate, floor)
    })
}

/// `DELEGATED_CHILD_RUN_WINDOW`.
pub const DELEGATED_CHILD_RUN_WINDOW: u32 = 20;

/// `nativeSubagentRef`: the fields of a subagent that `DyingNativeSubagent` reads.
pub fn native_subagent_ref(subagent: &Value) -> Value {
    let mut reference = json!({ "subagentId": subagent["id"] });
    for key in ["origin", "childThreadId", "providerInstanceId"] {
        reference[key] = subagent[key].clone();
    }
    reference
}

/// `hasRunningDelegatedTasks`.
pub fn has_running_delegated_tasks(subagents: &[Value]) -> bool {
    subagents.iter().any(|task| {
        text(task, "origin") == Some("app_owned")
            && !task["childThreadId"].is_null()
            && is_orchestration_v2_work_active(text(task, "status").unwrap_or_default())
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_wake_inlines_results_until_they_no_longer_fit() {
        let task = |id: &str, result: String| {
            json!({ "id": id, "title": null, "childThreadId": null, "status": "completed",
                "result": result })
        };
        let tasks = [
            task("a", "x".repeat(15_900)),
            task("b", "y".repeat(100)),
            json!({ "id": "c", "title": "Docs", "childThreadId": "child", "status": "failed",
                "result": null }),
        ];
        let detail = delegated_completion_wake_detail(&["a", "b", "c", "d"], &tasks);
        let parts: Vec<_> = detail.split("\n\n").collect();
        assert_eq!(
            parts[0],
            format!("Delegated task a [completed]:\n{}", "x".repeat(15_900))
        );
        assert_eq!(
            parts[1],
            "Delegated task b [completed]. Use task_status with taskId b to read the result."
        );
        assert_eq!(
            parts[2],
            "Delegated task c (Docs) in child thread child [failed]. Use task_status with taskId c to read the result."
        );
        assert_eq!(
            parts[3],
            "Delegated task d reached a terminal state. Use task_status with taskId d to read the result."
        );
    }

    #[test]
    fn retries_a_parent_sync_for_an_hour() {
        let at = |attempt| parent_task_sync_retry(attempt, Duration::ZERO).unwrap();
        assert_eq!(at(0), Duration::from_secs(1));
        assert_eq!(at(4), Duration::from_secs(16));
        assert_eq!(at(5), Duration::from_secs(30));
        assert_eq!(at(90), Duration::from_secs(30));
        assert_eq!(parent_task_sync_retry(1, Duration::from_secs(3_601)), None);
    }

    #[test]
    fn matches_a_link_card_by_machine_address_or_name() {
        let linked = json!({ "requestedAccess": "full", "linkedEnvironmentId": "env",
            "url": "https://box", "hint": "Box", "linkedLabel": " box " });
        let asked = |mut card: Value| {
            card["requestedAccess"] = json!("full");
            asked_for_linked_machine(&card, &linked)
        };
        assert!(asked(json!({ "environmentId": "env" })));
        assert!(!asked(
            json!({ "environmentId": "other", "url": "https://box" })
        ));
        assert!(asked(json!({ "url": "https://box" })));
        assert!(asked(json!({ "hint": "BOX" })));
        assert!(!asked(json!({})));
        assert!(!asked_for_linked_machine(
            &json!({ "requestedAccess": "read", "environmentId": "env" }),
            &linked
        ));
    }

    #[test]
    fn a_report_is_read_only_past_a_run_that_ran_since_the_floor() {
        let run = |id: &str, ordinal: i64| {
            json!({ "id": id, "ordinal": ordinal, "status": "completed", "startedAt": "s",
                "completedAt": format!("2026-10-06T14:00:0{ordinal}.000Z") })
        };
        let (old, floor, last) = (run("old", 1), run("floor", 2), run("last", 3));
        let runs = [floor.clone(), last.clone()];
        assert!(report_runs_read(&runs, &[], None, &last, &[]));
        // A run between the report and the floor shows that nothing was left unread.
        assert!(report_runs_read(&runs, &[], Some(&floor), &last, &[]));
        assert!(!report_runs_read(&runs[1..], &[], Some(&floor), &last, &[]));
        assert!(!report_runs_read(&runs, &[], Some(&floor), &last, &[old]));
        assert!(report_runs_read(
            &runs,
            &[],
            Some(&floor),
            &last,
            &[run("floor", 2), run("last", 3)]
        ));
    }
}
