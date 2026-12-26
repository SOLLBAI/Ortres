use super::awaited_preparation;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPreparedRunRelease`.
    pub(crate) async fn dispatch_prepared_run_release(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let projection = self
            .load_prepared_run(command, &["command_execution"])
            .await?;
        let state = awaited_preparation(command, &projection)?;
        let now = self.now();
        let run_id = required(state.run, "id");
        let checkpoint_scope = self
            .prepare_run_scope(PrepareRunScope {
                command,
                thread: &projection.thread,
                model_selection: &state.run["modelSelection"],
                run_id,
                root_node_id: required(state.root_node, "id"),
                provider_thread_id: required(state.provider_thread, "id"),
                session_cwd: None,
                created_at: &now,
            })
            .await?;
        let mut write = |event_type: &str, payload: Value| {
            let event = state.event(command, event_type, &now, payload);
            self.emit(events, command, event);
        };
        let root_node = json!({"checkpointScopeId": checkpoint_scope["id"]});
        write("checkpoint-scope.created", checkpoint_scope);
        write("node.updated", spread(state.root_node, root_node));
        let ready = json!({
            "status": "completed",
            "title": "Workspace ready",
            "output": "Workspace preparation completed.",
            "exitCode": 0,
            "completedAt": now,
            "updatedAt": now,
        });
        write("turn-item.updated", spread(state.preparation_item, ready));
        write(
            "run.updated",
            spread(state.run, json!({"status": "starting"})),
        );
        effects.push(PendingOrchestrationEffectV2 {
            id: format!(
                "effect:{}:provider-turn.start:{run_id}",
                command_id(command)
            ),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id(command).to_owned(),
            request: OrchestrationEffectRequestV2::ProviderTurnStart {
                run_id: run_id.to_owned(),
            },
            available_at: None,
        });
        Ok(())
    }
}
