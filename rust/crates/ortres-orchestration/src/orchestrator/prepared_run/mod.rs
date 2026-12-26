//! A run that waits for its workspace.

use super::prelude::*;

mod fail;
mod progress;
mod release;
mod retry;

/// What `preparedRunState` answers.
pub(crate) struct PreparedRunState<'a> {
    pub run: &'a Value,
    pub attempt: &'a Value,
    pub root_node: &'a Value,
    pub provider_thread: &'a Value,
    pub preparation_item: &'a Value,
}

/// `preparedRunState`: `projection` has `runs`, `attempts`, `nodes`, `providerThreads` and
/// `turnItems`.
pub(crate) fn prepared_run_state<'a>(
    command: &Value,
    projection: &'a ThreadRecords,
) -> Option<PreparedRunState<'a>> {
    let run = find(&projection.runs, text(command, "runId"))?;
    let expected = if command_type(command) == "prepared-run.retry" {
        "failed"
    } else {
        "preparing"
    };
    if text(run, "status") != Some(expected) {
        return None;
    }
    Some(PreparedRunState {
        run,
        attempt: find(&projection.attempts, text(run, "activeAttemptId"))?,
        root_node: find(&projection.nodes, text(run, "rootNodeId"))?,
        provider_thread: find(&projection.provider_threads, text(run, "providerThreadId"))?,
        preparation_item: projection.turn_items.iter().find(|item| {
            item["runId"] == command["runId"]
                && text(item, "type") == Some("command_execution")
                && text(item, "input") == Some(WORKSPACE_PREPARATION_INPUT)
        })?,
    })
}
