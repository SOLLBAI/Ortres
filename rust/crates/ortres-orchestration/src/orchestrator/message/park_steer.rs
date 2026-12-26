use crate::command_policy::ensure_queued_messages::decide_steering_execution;
use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::message::steer_notice::has_running_turn;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// O:8053–8088: a steer whose run has no turn yet waits in the queue; the run it waits for goes
    /// into `steer_when_ready_run_id`. `dispatch_mode` is `steer_active`.
    pub(super) async fn park_steer(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: DispatchMode,
        steer_when_ready_run_id: &mut Option<String>,
    ) -> Dispatched<DispatchMode> {
        let target = find(&projection.runs, dispatch_mode.target_run_id());
        let Some(target) = target else {
            return Ok(dispatch_mode);
        };
        let has_no_turn_yet = match text(target, "status") {
            Some("preparing" | "starting") => true,
            Some("running") => !has_running_turn(projection, target),
            _ => false,
        };
        if !has_no_turn_yet || self.stop_reached(command, target).await? {
            return Ok(dispatch_mode);
        }
        // Such a caller's message waits for its own turn instead.
        if self.limit_forbids_parked_steer() {
            return Ok(DispatchMode::QueueAfterActive);
        }
        let provider_instance_id = required(target, "providerInstanceId");
        let adapter = self
            .services
            .provider_adapters
            .get(provider_instance_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let capabilities = adapter
            .get_capabilities()
            .await
            .map_err(map_dispatch_error(command))?;
        decide_steering_execution(
            command_id(command),
            required(command, "threadId"),
            provider_instance_id,
            &policy_capabilities(&capabilities),
            false,
        )
        .map_err(map_dispatch_error(command))?;
        self.ensure_steering_message(command, command)?;
        *steer_when_ready_run_id = Some(required(target, "id").to_owned());
        Ok(DispatchMode::QueueAfterActive)
    }
}

#[cfg(test)]
mod tests;
