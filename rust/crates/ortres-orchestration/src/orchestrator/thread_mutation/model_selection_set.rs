use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2ApplyModelSelectionInput;
use serde::Deserialize;

use super::shared::{DetachReason, UpdatedThread, is_live_session};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// Queues the new selection for the session of the running turn, when it can take one.
    async fn apply_selection_to_running_turn(
        &self,
        command: &Value,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let running = self
            .projection_store
            .get_running_turn_context(thread_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let (Some(provider_thread), Some(_)) = (running.provider_thread, running.provider_turn)
        else {
            return Ok(());
        };
        let Some(session_id) =
            text(&provider_thread, "providerSessionId").filter(|id| !id.is_empty())
        else {
            return Ok(());
        };
        let session = self
            .services
            .provider_sessions
            .get(session_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let Some(session) = session else {
            return Ok(());
        };
        let input = ProviderAdapterV2ApplyModelSelectionInput {
            provider_thread: Deserialize::deserialize(&provider_thread)
                .map_err(map_dispatch_error(command))?,
            model_selection: Deserialize::deserialize(&command["modelSelection"])
                .map_err(map_dispatch_error(command))?,
        };
        // Asked for its answer only: the effect applies the selection after the commit.
        if session.apply_model_selection(input).is_none() {
            return Ok(());
        }
        effects.push(PendingOrchestrationEffectV2 {
            id: format!(
                "effect:{}:provider-session.apply-model-selection",
                command_id(command)
            ),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id.to_owned(),
            request: OrchestrationEffectRequestV2::ProviderSessionApplyModelSelection {
                provider_session_id: session_id.to_owned(),
                provider_thread_id: required(&provider_thread, "id").to_owned(),
                model_selection: command["modelSelection"].clone(),
            },
            available_at: None,
        });
        Ok(())
    }
}

impl Orchestrator {
    /// `thread.model-selection.set` and `provider.switch` of `dispatchThreadMutation`.
    pub(super) async fn thread_model_selection_set(
        &self,
        command: &Value,
        thread: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let selection = &command["modelSelection"];
        let instance_id = required(selection, "instanceId");
        let context = self
            .projection_store
            .get_thread_provider_context(thread_id, Some(instance_id))
            .await
            .map_err(map_dispatch_error(command))?;
        self.services
            .provider_adapters
            .get(instance_id)
            .await
            .map_err(|cause| OrchestratorError::ProviderAdapter {
                command_id: command_id(command).to_owned(),
                provider_instance_id: instance_id.to_owned(),
                cause: Some(cause.into()),
            })?;
        let projection = json!({
            "thread": context.thread,
            "providerSessions": context.provider_sessions,
            "providerThreads": context.provider_threads,
        });
        let plan = self
            .provider_switch_service
            .plan(&projection, selection)
            .await
            .map_err(map_dispatch_error(command))?;
        let keeps_sessions = !plan.instance_changed && plan.release_provider_session_ids.is_empty();
        if !keeps_sessions {
            let records = self
                .load_projection_for_command(
                    command,
                    &[ProjectionRecordField::Runs],
                    ProjectionRecordFilter {
                        turn_item_types: strings(&[]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await?;
            if records.runs.iter().any(is_active_run) {
                return Err(OrchestratorError::ProviderSelectionBusy {
                    command_id: command_id(command).to_owned(),
                    thread_id: thread_id.to_owned(),
                });
            }
        }
        let live_sessions: Vec<Value> = context
            .provider_sessions
            .iter()
            .filter(|session| {
                let id = required(session, "id");
                plan.release_provider_session_ids
                    .iter()
                    .any(|released| released == id)
            })
            .filter(is_live_session)
            .cloned()
            .collect();
        self.refuse_live_background_work(command, &live_sessions)
            .await?;
        let now = self.now();
        let changes = json!({
            "providerInstanceId": instance_id,
            "modelSelection": selection,
            "updatedAt": now,
        });
        let updated = spread(thread, changes);
        let selects = command_type(command) == "thread.model-selection.set";
        let event_type = if selects && text(thread, "providerInstanceId") == Some(instance_id) {
            "thread.model-selection-updated"
        } else {
            "thread.provider-switched"
        };
        self.emit_updated_thread(
            command,
            &UpdatedThread {
                event_type: event_type,
                thread,
                updated: &updated,
                now: &now,
            },
            events,
            effects,
        );
        if selects && keeps_sessions {
            self.apply_selection_to_running_turn(command, effects)
                .await?;
        }
        self.detach_live_sessions(
            command,
            &live_sessions,
            DetachReason::SelectionChanged,
            &now,
            events,
            effects,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
