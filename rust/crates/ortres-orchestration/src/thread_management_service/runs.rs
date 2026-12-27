//! Which run of a thread a command or a wait is about.

use serde_json::Value;

use crate::orchestrator::prelude::{self, number, text};
use crate::restart_background_note::{self, RunStartState};

/// `isActiveRun`.
pub fn is_active_run(run: &Value) -> bool {
    prelude::is_active_run(run)
}

/// `isTerminalRunStatus`.
pub fn is_terminal_run_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back"
    )
}

/// `isTerminalRunStatus(run.status)`.
pub(super) fn is_terminal(run: &Value) -> bool {
    text(run, "status").is_some_and(is_terminal_run_status)
}

/// `runs.toSorted((left, right) => right.ordinal - left.ordinal)[0]`.
pub(super) fn newest<'a>(runs: impl Iterator<Item = &'a Value>) -> Option<&'a Value> {
    runs.reduce(|newest, run| {
        if number(run, "ordinal") > number(newest, "ordinal") {
            run
        } else {
            newest
        }
    })
}

/// `latestRun`.
pub fn latest_run(runs: &[Value]) -> Option<&Value> {
    newest(runs.iter())
}

/// `latestRestartContinuation`.
pub(super) fn latest_restart_continuation<'a>(runs: &'a [Value], run: &'a Value) -> &'a Value {
    let mut current = run;
    for _ in runs {
        let next = runs.iter().find(|candidate| {
            text(candidate, "restartContinuationOfRunId")
                .is_some_and(|source| Some(source) == text(current, "id"))
        });
        let Some(next) = next else { break };
        current = next;
    }
    current
}

/// `latestActiveRun`.
pub fn latest_active_run(runs: &[Value]) -> Option<&Value> {
    newest(runs.iter().filter(|run| is_active_run(run)))
}

/// `latestSteerableRun`.
pub(super) fn latest_steerable_run<'a>(
    runs: &'a [Value],
    provider_turns: &[Value],
) -> Option<&'a Value> {
    newest(runs.iter().filter(|run| {
        text(run, "status") == Some("running")
            && text(run, "activeAttemptId").is_some_and(|attempt| {
                provider_turns.iter().any(|turn| {
                    text(turn, "runAttemptId") == Some(attempt)
                        && text(turn, "status") == Some("running")
                })
            })
    }))
}

/// `cancelledBeforeStart`.
pub(super) fn cancelled_before_start(run: &Value) -> bool {
    restart_background_note::cancelled_before_start(&RunStartState {
        status: text(run, "status").unwrap_or_default(),
        started_at: text(run, "startedAt"),
        restart_continuation_of_run_id: text(run, "restartContinuationOfRunId"),
    })
}
