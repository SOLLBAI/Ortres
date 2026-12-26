use crate::command_policy::{
    TurnsCapabilities, provider_switch_waits_for_turn, provider_turn_capabilities,
};
use crate::orchestrator::message::{DispatchMode, QueuedRunStop};
use crate::orchestrator::prelude::*;

/// `providerTurnCapabilities`: what the session of `run` can do with its turn.
fn session_turn_capabilities(
    projection: &ThreadRecords,
    run: &Value,
) -> Dispatched<Option<TurnsCapabilities>> {
    Ok(provider_turn_capabilities(
        &policy_projection(projection)?,
        &command_policy_run(run)?,
    ))
}

impl Orchestrator {
    /// O:7865–7927: a steer that switches provider, or a restart that the provider cannot do, runs
    /// as the next turn. `dispatch_mode` is `steer_active` or `restart_active`.
    pub(super) async fn wait_for_turn(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        dispatch_mode: DispatchMode,
        queued_run_stop: &mut Option<QueuedRunStop>,
    ) -> Dispatched<DispatchMode> {
        let target = find(&projection.runs, dispatch_mode.target_run_id());
        let Some(target) = target else {
            return Ok(dispatch_mode);
        };
        let queues = match dispatch_mode {
            DispatchMode::SteerActive { .. } => {
                self.provider_switch_waits(command, projection, target)
                    .await?
            }
            DispatchMode::RestartActive { .. } => {
                let queues = self
                    .restart_runs_as_next_turn(command, projection, target)
                    .await?;
                if queues {
                    // The restart replaces the stopped turn, so an older held queue does not hold
                    // it.
                    *queued_run_stop = Some(QueuedRunStop {
                        run_id: required(target, "id").to_owned(),
                        reason: "Stopped to send a new message",
                        skips_held_queue: true,
                    });
                }
                queues
            }
            _ => false,
        };
        Ok(if queues {
            DispatchMode::QueueAfterActive
        } else {
            dispatch_mode
        })
    }

    /// A steer that switches provider needs a new turn. A provider that cannot restart its turn for
    /// new input takes it after the turn, like a provider that cannot steer at all. An explicit
    /// steer that Stop reached still fails below.
    async fn provider_switch_waits(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        target: &Value,
    ) -> Dispatched<bool> {
        let Some(model_selection) = command.get("modelSelection") else {
            return Ok(false);
        };
        if !is_active_run(target)
            || target["providerInstanceId"] == model_selection["instanceId"]
            || self.stop_reached(command, target).await?
        {
            return Ok(false);
        }
        // Before the provider session starts, the adapter's capabilities stand in for its own.
        let turns = match session_turn_capabilities(projection, target)? {
            Some(turns) => turns,
            None => {
                let adapter = self
                    .services
                    .provider_adapters
                    .get(required(target, "providerInstanceId"))
                    .await
                    .map_err(map_dispatch_error(command))?;
                let capabilities = adapter
                    .get_capabilities()
                    .await
                    .map_err(map_dispatch_error(command))?;
                policy_capabilities(&capabilities).turns
            }
        };
        Ok(provider_switch_waits_for_turn(&turns))
    }

    /// A provider that can stop a turn but not restart it with new input runs a restart as the next
    /// turn: first in the queue, with the running turn stopped.
    async fn restart_runs_as_next_turn(
        &self,
        command: &Value,
        projection: &ThreadRecords,
        target: &Value,
    ) -> Dispatched<bool> {
        if is_native_maintenance_command(command) || text(target, "status") != Some("running") {
            return Ok(false);
        }
        let only_stops = session_turn_capabilities(projection, target)?.is_some_and(|turns| {
            turns.supports_interrupt
                && turns.supports_queued_messages
                && !turns.supports_steering_by_interrupt_restart
        });
        Ok(only_stops
            && !runs_maintenance_command(projection, target)
            && !self.stop_reached(command, target).await?)
    }

    /// [`Self::stop_reached_run`] of a run of the command's thread.
    pub(super) async fn stop_reached(&self, command: &Value, run: &Value) -> Dispatched<bool> {
        self.stop_reached_run(command, required(command, "threadId"), required(run, "id"))
            .await
    }
}

/// Whether `run` carries out a command that must not be cut short.
pub(super) fn runs_maintenance_command(projection: &ThreadRecords, run: &Value) -> bool {
    find(&projection.messages, text(run, "userMessageId"))
        .is_some_and(is_native_maintenance_command)
}

#[cfg(test)]
mod tests;
