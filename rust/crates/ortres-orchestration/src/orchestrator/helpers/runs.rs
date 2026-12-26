//! What `Orchestrator.ts` asks of a thread's runs, with the failure reads of
//! `@ortres/shared/orchestrationV2ThreadError`.

use ortres_provider::provider_core::server_subagent_projection::result_of_run::{
    RunRecordSlices, result_of_run_records,
};
use ortres_provider::provider_core::server_subagent_projection::{
    report_runs_among, stop_notice_among,
};
use ortres_store::thread_records::records::ThreadRecords;
pub use ortres_store::thread_records::run_ran_after;
use serde_json::{Value, json};

use super::values::{find, millis, number, text};

fn status(run: &Value) -> &str {
    text(run, "status").unwrap_or_default()
}

fn not_started(run: &Value) -> bool {
    run["startedAt"].is_null()
}

/// `nextRunOrdinal`: ordinals can skip values, as a queued run moves past newer runs when it starts.
pub fn next_run_ordinal(runs: &[Value]) -> i64 {
    runs.iter()
        .map(|run| number(run, "ordinal"))
        .fold(0, i64::max)
        + 1
}

/// `threadHasUnfinishedWork`: unfinished runs or open requests block moving a thread.
pub fn thread_has_unfinished_work(records: &ThreadRecords) -> bool {
    records.runs.iter().any(|run| {
        !matches!(
            status(run),
            "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back"
        )
    }) || records
        .runtime_requests
        .iter()
        .any(|request| status(request) == "pending")
}

/// `isLiveRun`: a waiting run only drains output; its agent turn is over.
pub fn is_live_run(run: &Value) -> bool {
    matches!(status(run), "preparing" | "starting" | "running")
}

/// `hasLiveRun`.
pub fn has_live_run(runs: &[Value]) -> bool {
    runs.iter().any(is_live_run)
}

/// `latestExecutedRun`.
pub fn latest_executed_run(runs: &[Value]) -> Option<&Value> {
    runs.iter()
        .filter(|run| status(run) != "queued" && !(status(run) == "cancelled" && not_started(run)))
        .reduce(|latest, run| {
            if run_ran_after(run, latest) {
                run
            } else {
                latest
            }
        })
}

/// `latestStartedRun`.
pub fn latest_started_run(runs: &[Value]) -> Option<&Value> {
    runs.iter()
        .filter(|run| status(run) != "queued")
        .reduce(|latest, run| {
            if number(run, "ordinal") > number(latest, "ordinal") {
                run
            } else {
                latest
            }
        })
}

/// `latestStableRun`.
pub fn latest_stable_run(runs: &[Value]) -> Option<&Value> {
    runs.iter()
        .filter(|run| status(run) == "completed" && !run["checkpointId"].is_null())
        .reduce(|latest, run| {
            if number(run, "ordinal") > number(latest, "ordinal") {
                run
            } else {
                latest
            }
        })
}

/// `runForSourcePoint`: the run a fork or merge-back starts from.
pub fn run_for_source_point<'a>(
    projection: &'a ThreadRecords,
    source_point: &Value,
) -> Option<&'a Value> {
    match text(source_point, "type")? {
        "latest_stable" => latest_stable_run(&projection.runs),
        "run" => find(&projection.runs, text(source_point, "runId")),
        "checkpoint" => {
            let checkpoint = find(&projection.checkpoints, text(source_point, "checkpointId"))?;
            find(&projection.runs, text(checkpoint, "runId"))
        }
        _ => None,
    }
}

/// `providerThreadForRun`.
pub fn provider_thread_for_run<'a>(
    provider_threads: &'a [Value],
    run: &Value,
) -> Option<&'a Value> {
    find(provider_threads, text(run, "providerThreadId"))
}

/// `providerTurnForRun`.
pub fn provider_turn_for_run<'a>(projection: &'a ThreadRecords, run: &Value) -> Option<&'a Value> {
    let attempt_id = text(run, "activeAttemptId")?;
    super::latest_provider_turn_for_attempt(&projection.provider_turns, Some(attempt_id)).or_else(
        || {
            let attempt = find(&projection.attempts, Some(attempt_id))?;
            find(&projection.provider_turns, text(attempt, "providerTurnId"))
        },
    )
}

/// `isTerminalDelegatedTaskStatus`.
pub fn is_terminal_delegated_task_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled" | "interrupted")
}

/// `delegatedTaskTerminalStatus`: the task status a run that ended this way gives.
pub fn delegated_task_terminal_status(run_status: &str) -> Option<&'static str> {
    match run_status {
        "completed" => Some("completed"),
        "failed" => Some("failed"),
        "cancelled" | "rolled_back" => Some("cancelled"),
        "interrupted" => Some("interrupted"),
        _ => None,
    }
}

fn failed_setup_of_a_worktree(run: &Value) -> bool {
    not_started(run) && run["workspacePreparation"]["type"] == "worktree"
}

/// `worktreeSetupPending`: failed worktree setup keeps the queue held, so queued messages cannot
/// start in the project checkout.
pub fn worktree_setup_pending(projection: &ThreadRecords) -> bool {
    projection.thread["worktreePath"].is_null()
        && projection.runs.iter().any(|run| {
            matches!(status(run), "failed" | "interrupted") && failed_setup_of_a_worktree(run)
        })
}

/// `orchestrationV2WorktreePending`: work started now would run in the project checkout.
pub fn orchestration_v2_worktree_pending(worktree_path: &Value, runs: &[Value]) -> bool {
    worktree_path.is_null()
        && latest_executed_run(runs).is_some_and(|run| {
            matches!(status(run), "preparing" | "failed" | "interrupted")
                && failed_setup_of_a_worktree(run)
        })
}

/// `latestRootProviderFailure`.
pub fn latest_root_provider_failure<'a>(run: &Value, turn_items: &'a [Value]) -> Option<&'a Value> {
    if status(run) != "failed" {
        return None;
    }
    turn_items
        .iter()
        .filter(|item| {
            text(item, "type") == Some("error")
                && status(item) == "failed"
                && item.get("runId") == run.get("id")
                && item.get("nodeId") == run.get("rootNodeId")
        })
        .reduce(|latest, item| {
            let key = |item: &Value| (millis(item, "updatedAt"), number(item, "ordinal"));
            if key(item) > key(latest)
                || (key(item) == key(latest) && text(item, "id") > text(latest, "id"))
            {
                item
            } else {
                latest
            }
        })
        .map(|item| &item["failure"])
}

/// `usageLimitBlockedRun`.
pub fn usage_limit_blocked_run<'a>(
    runs: &'a [Value],
    turn_items: &[Value],
    session_error: Option<&str>,
) -> Option<&'a Value> {
    let executed = latest_executed_run(runs).filter(|run| status(run) == "failed")?;
    let failure = latest_root_provider_failure(executed, turn_items)?;
    // A newer session error replaces the failure it does not name.
    if session_error.is_some_and(|error| text(failure, "message") != Some(error)) {
        return None;
    }
    (text(failure, "class") == Some("usage_limit")).then_some(executed)
}

/// `subagentResultForRun`: a run that completed without saying anything reports what an earlier run
/// of the task said. The answer is `{ text, messageId, turnItemId }`.
pub fn subagent_result_for_run(projection: &ThreadRecords, run: &Value) -> Value {
    let records = RunRecordSlices {
        runs: &projection.runs,
        messages: &projection.messages,
        turn_items: &projection.turn_items,
        provider_turns: &projection.provider_turns,
    };
    let result = result_of_run_records(records, run);
    let silent = |result: &Value| result["messageId"].is_null() && result["turnItemId"].is_null();
    if status(run) != "completed"
        || !silent(&result)
        || stop_notice_among(&projection.turn_items, run).is_some()
    {
        return result;
    }
    report_runs_among(&projection.runs, &projection.messages, run)
        .into_iter()
        .map(|earlier| result_of_run_records(records, earlier))
        .find(|report| !silent(report))
        .unwrap_or(result)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn run(ordinal: i64, status: &str, completed_at: Option<&str>) -> Value {
        json!({
            "id": format!("run:{ordinal}"), "ordinal": ordinal, "status": status,
            "startedAt": "2026-10-06T14:00:00.000Z", "completedAt": completed_at,
            "rootNodeId": format!("root:{ordinal}"), "checkpointId": null,
        })
    }

    #[test]
    fn a_held_queue_makes_the_run_that_ended_last_the_latest() {
        let late = run(1, "failed", Some("2026-10-06T15:00:00.000Z"));
        let early = run(2, "completed", Some("2026-10-06T14:30:00.000Z"));
        let mut queued = run(3, "queued", None);
        let mut dropped = run(4, "cancelled", None);
        queued["startedAt"] = Value::Null;
        dropped["startedAt"] = Value::Null;
        let runs = [late.clone(), early.clone(), queued, dropped];
        assert_eq!(latest_executed_run(&runs), Some(&late));
        assert_eq!(latest_started_run(&runs), Some(&runs[3]));
        assert_eq!(latest_stable_run(&runs), None);
        assert_eq!(next_run_ordinal(&runs), 5);
        assert_eq!(next_run_ordinal(&[]), 1);
        assert!(!has_live_run(&runs));
    }

    #[test]
    fn a_usage_limit_blocks_until_a_newer_session_error_replaces_it() {
        let runs = [run(1, "failed", Some("2026-10-06T15:00:00.000Z"))];
        let error = |id: &str, ordinal: i64, class: &str| {
            json!({
                "id": id, "type": "error", "status": "failed", "runId": "run:1",
                "nodeId": "root:1", "ordinal": ordinal,
                "updatedAt": "2026-10-06T15:00:00.000Z",
                "failure": { "class": class, "message": id },
            })
        };
        let items = [
            error("limit", 2, "usage_limit"),
            error("other", 1, "unknown"),
        ];
        assert_eq!(usage_limit_blocked_run(&runs, &items, None), Some(&runs[0]));
        assert_eq!(
            usage_limit_blocked_run(&runs, &items, Some("limit")),
            Some(&runs[0])
        );
        assert_eq!(usage_limit_blocked_run(&runs, &items, Some("gone")), None);
        assert_eq!(usage_limit_blocked_run(&runs, &items[1..], None), None);
    }

    #[test]
    fn only_a_failed_worktree_setup_holds_the_queue() {
        let mut setup = run(1, "failed", Some("2026-10-06T15:00:00.000Z"));
        setup["startedAt"] = Value::Null;
        setup["workspacePreparation"] = json!({ "type": "worktree" });
        let mut projection = ThreadRecords {
            thread: json!({ "worktreePath": null }),
            runs: vec![setup],
            ..Default::default()
        };
        assert!(worktree_setup_pending(&projection));
        assert!(orchestration_v2_worktree_pending(
            &Value::Null,
            &projection.runs
        ));
        // Later work ran past the failed setup.
        projection
            .runs
            .push(run(2, "completed", Some("2026-10-06T16:00:00.000Z")));
        assert!(worktree_setup_pending(&projection));
        assert!(!orchestration_v2_worktree_pending(
            &Value::Null,
            &projection.runs
        ));
        projection.thread["worktreePath"] = json!("/tree");
        assert!(!worktree_setup_pending(&projection));
    }

    /// `Orchestrator.control-reads.test.ts` "finds a run's provider turn in at most 2·(T + A) id
    /// reads when its attempt …": the turn found. The read count is a JavaScript getter's.
    #[test]
    fn finds_a_runs_provider_turn_when_its_attempt_names_it() {
        let size = 2000;
        let run = json!({ "activeAttemptId": format!("attempt:lookup:{}", size - 1) });
        for (name, value, finds_first_legacy) in [
            ("names no provider turn", None, false),
            ("names a provider turn listed twice", Some("legacy"), true),
            ("is missing", Some("missing"), false),
        ] {
            let attempts = (0..size)
                .map(|index| {
                    let turn = value
                        .filter(|_| index == size - 1)
                        .map(|value| format!("provider-turn:lookup:{value}"));
                    json!({ "id": format!("attempt:lookup:{index}"), "providerTurnId": turn })
                })
                .collect();
            let provider_turns = (0..size)
                .map(|index| {
                    let legacy = index >= size - 2;
                    let id = if legacy {
                        "legacy".to_owned()
                    } else {
                        index.to_string()
                    };
                    json!({ "id": format!("provider-turn:lookup:{id}"), "ordinal": index,
                        "runAttemptId": (!legacy).then(|| format!("attempt:lookup:{index}")) })
                })
                .collect();
            let projection = ThreadRecords {
                attempts,
                provider_turns,
                ..Default::default()
            };
            let expected = finds_first_legacy.then(|| &projection.provider_turns[size - 2]);
            assert_eq!(provider_turn_for_run(&projection, &run), expected, "{name}");
        }
    }
}
