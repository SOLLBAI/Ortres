use ortres_shared::composer_trigger::is_slash_command;

use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::message::wait_for_turn::runs_maintenance_command;
use crate::orchestrator::prelude::*;

/// Whether every task of the delivery wakes its parent, whatever that does.
fn always_wakes(projection: &ThreadRecords, delegated_completion: &Value) -> bool {
    list(delegated_completion, "taskIds").iter().all(|task_id| {
        find(&projection.subagents, task_id.as_str())
            .is_some_and(|task| text(task, "completionWake") == Some("always"))
    })
}

impl Orchestrator {
    /// O:7928–7985: steers a delegated task's result or question, or a command notice, into the
    /// running turn. The command has a `notification` or a `delegatedCompletion`.
    ///
    /// Queued behind a long turn or a goal run, they are never seen. This never interrupts or
    /// restarts a turn for one.
    pub(super) async fn steer_notice(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        delegated_completion: Option<&Value>,
        dispatch_mode: DispatchMode,
    ) -> Dispatched<DispatchMode> {
        let notice_kind = text(&command["notification"]["source"], "kind");
        let command_notice = matches!(notice_kind, Some("command" | "background_command"))
            && text(command, "creationSource") == Some("server");
        let joins_a_turn = match delegated_completion {
            Some(delegated_completion) => always_wakes(projection, delegated_completion),
            None => notice_kind == Some("delegated_task") || command_notice,
        };
        // Steering refuses a command, so a notice that reads like one stays queued.
        let reads_like_a_command =
            list(command, "attachments").is_empty() && is_slash_command(required(command, "text"));
        if command["freshContext"] == true
            // A steer follow-up was declined by the active turn; steering it again loses it.
            || command.get("steerFollowUpOfRunId").is_some()
            || reads_like_a_command
            || !joins_a_turn
        {
            return Ok(dispatch_mode);
        }
        let active = projection
            .runs
            .iter()
            .find(|run| text(run, "status") == Some("running"));
        let Some(active) = active else {
            return Ok(dispatch_mode);
        };
        let provider_thread =
            provider_thread_for_run(&projection.provider_threads, active).unwrap_or(&Value::Null);
        let Some(provider_session_id) = text(provider_thread, "providerSessionId") else {
            return Ok(dispatch_mode);
        };
        if !has_running_turn(projection, active)
            || (command_notice && text(&provider_thread["goal"], "status") != Some("active"))
            || runs_maintenance_command(projection, active)
        {
            return Ok(dispatch_mode);
        }
        let session = self
            .services
            .provider_sessions
            .get(provider_session_id)
            .await;
        let Ok(Some(session)) = session else {
            return Ok(dispatch_mode);
        };
        let turns = &session.provider_session()["capabilities"]["turns"];
        if turns["supportsActiveSteering"] == true
            && turns["activeSteeringInterruptsTools"] != true
            && !self.stop_reached(command, active).await?
        {
            return Ok(DispatchMode::SteerActive {
                target_run_id: required(active, "id").to_owned(),
            });
        }
        Ok(dispatch_mode)
    }
}

/// Whether the provider works on the current attempt of `run`.
pub(super) fn has_running_turn(projection: &ThreadRecords, run: &Value) -> bool {
    projection.provider_turns.iter().any(|turn| {
        turn["runAttemptId"] == run["activeAttemptId"] && text(turn, "status") == Some("running")
    })
}

#[cfg(test)]
mod tests;
