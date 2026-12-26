use crate::command_policy::{
    GoalCommandType, OrchestrationV2GoalCommand, OrchestrationV2ProviderGoalStatus,
    goal_command_stops_active_run,
};
use crate::orchestrator::message::wait_for_turn::runs_maintenance_command;
use crate::orchestrator::message::{DispatchMode, QueuedRunStop};
use crate::orchestrator::prelude::*;

/// `goalCommandStopsActiveRun(goalCommand, goal?.status ?? null)`.
pub(crate) fn stops_active_run(goal_command: &Value, goal: &Value) -> bool {
    let type_ = match required(goal_command, "type") {
        "set" => GoalCommandType::Set,
        "resume" => GoalCommandType::Resume,
        "clear" => GoalCommandType::Clear,
        "pause" => GoalCommandType::Pause,
        _ => GoalCommandType::Show,
    };
    let is_active = text(goal, "status") == Some("active");
    goal_command_stops_active_run(
        &OrchestrationV2GoalCommand { type_ },
        is_active.then_some(OrchestrationV2ProviderGoalStatus::Active),
    )
}

impl Orchestrator {
    /// O:7774–7805: a goal command never joins a running turn. `goal_command` is what
    /// [`parse_goal_command`] read, for a provider that runs `/goal` natively.
    ///
    /// One that starts or ends goal work stops the run and goes first in the queue; the rest wait.
    /// A send that asked to be queued (no delivery intent) only queues, and a run that is only
    /// finishing or running background work is never stopped.
    pub(super) async fn choose_goal_mode(
        &self,
        command: &Value,
        goal_command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: DispatchMode,
        queued_run_stop: &mut Option<QueuedRunStop>,
    ) -> Dispatched<DispatchMode> {
        let target = match &dispatch_mode {
            DispatchMode::SteerActive { target_run_id }
            | DispatchMode::RestartActive { target_run_id } => {
                find(&projection.runs, Some(target_run_id))
            }
            DispatchMode::QueueAfterActive if command.get("deliveryIntent").is_some() => {
                projection.runs.iter().rfind(|run| is_live_run(run))
            }
            _ => None,
        };
        let Some(target) = target else {
            return Ok(dispatch_mode);
        };
        let provider_thread = provider_thread_for_run(&projection.provider_threads, target);
        let goal = provider_thread.map_or(&Value::Null, |thread| &thread["goal"]);
        if is_live_run(target)
            && stops_active_run(goal_command, goal)
            && !runs_maintenance_command(projection, target)
            && !self.stop_reached(command, target).await?
        {
            *queued_run_stop = Some(QueuedRunStop {
                run_id: required(target, "id").to_owned(),
                reason: "Stopped to apply /goal",
                skips_held_queue: false,
            });
        }
        Ok(DispatchMode::QueueAfterActive)
    }
}

#[cfg(test)]
mod tests;
