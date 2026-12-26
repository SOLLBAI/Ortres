//! A run that waits for its workspace.

use super::prelude::*;

mod fail;
mod progress;
mod release;
mod retry;
#[cfg(test)]
mod tests;

const ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE: &str = "workspace_preparation_failed";

/// What `preparedRunState` answers.
pub(crate) struct PreparedRunState<'a> {
    pub run: &'a Value,
    pub attempt: &'a Value,
    pub root_node: &'a Value,
    pub provider_thread: &'a Value,
    pub preparation_item: &'a Value,
}

impl PreparedRunState<'_> {
    /// An event about the run and its root node.
    fn event(&self, command: &Value, event_type: &str, now: &str, payload: Value) -> Value {
        json!({
            "type": event_type,
            "threadId": command["threadId"],
            "runId": self.run["id"],
            "nodeId": self.root_node["id"],
            "providerInstanceId": self.run["providerInstanceId"],
            "occurredAt": now,
            "payload": payload,
        })
    }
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

/// [`prepared_run_state`] for the commands that end or report a preparation under way.
fn awaited_preparation<'a>(
    command: &Value,
    projection: &'a ThreadRecords,
) -> Dispatched<PreparedRunState<'a>> {
    prepared_run_state(command, projection).ok_or_else(|| {
        let run_id = required(command, "runId");
        dispatch_error(
            command,
            format!("Run {run_id} is not awaiting workspace preparation."),
        )
    })
}

impl Orchestrator {
    /// What [`prepared_run_state`] reads, with the run's items of these types.
    async fn load_prepared_run(
        &self,
        command: &Value,
        turn_item_types: &[&str],
    ) -> Dispatched<ThreadRecords> {
        use ProjectionRecordField as Field;
        self.load_projection_for_command(
            command,
            &[
                Field::Runs,
                Field::Attempts,
                Field::Nodes,
                Field::ProviderThreads,
                Field::TurnItems,
            ],
            ProjectionRecordFilter {
                turn_item_types: strings(turn_item_types),
                turn_item_run_id: text(command, "runId").map(str::to_owned),
                ..ProjectionRecordFilter::default()
            },
        )
        .await
    }
}
