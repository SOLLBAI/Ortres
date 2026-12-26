use ortres_store::payload_scalars::iso_time;

use super::mode_limit::modes;
use super::prelude::*;
use crate::thread_fork_service::{
    self, ThreadForkServiceV2Shape, forkable_source_run_status_error, is_forkable_source_run_status,
};

impl Orchestrator {
    /// `dispatchThreadFork`.
    pub(crate) async fn dispatch_thread_fork(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let source_thread_id = required(command, "sourceThreadId");
        let target_thread_id = required(command, "targetThreadId");
        let source_point = &command["sourcePoint"];
        let source_point_type = required(source_point, "type");
        let side_chat = command["sideChat"] == true;
        let mut fields = vec![
            Field::Runs,
            Field::ProviderThreads,
            Field::ProviderTurns,
            Field::Attempts,
        ];
        if source_point_type == "checkpoint" {
            fields.push(Field::Checkpoints);
        }
        let source = self
            .projection_store
            .get_thread_records(source_thread_id, &fields, ProjectionRecordFilter::default())
            .await
            .map_err(projection_error(source_thread_id))?;
        // Read under the source's lock; validate the modes copied here, not an earlier read.
        self.refuse_above_dispatch_mode_limit(command, source_thread_id, &modes(&source.thread))?;
        if !source.thread["deletedAt"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Thread {source_thread_id} was deleted."),
            ));
        }
        // The fork would copy no worktree path and run in the project checkout.
        if side_chat
            && orchestration_v2_worktree_pending(&source.thread["worktreePath"], &source.runs)
        {
            return Err(dispatch_error(
                command,
                format!(
                    "Thread {source_thread_id} has no worktree yet. Start the side chat once its worktree is set up."
                ),
            ));
        }
        if self.find_thread(target_thread_id).await?.is_some() {
            return Err(OrchestratorError::ThreadAlreadyExists {
                command_id: command_id(command).to_owned(),
                thread_id: target_thread_id.to_owned(),
            });
        }

        let source_run = run_for_source_point(&source, source_point);
        // A side chat may open during the parent's first turn; it starts from a digest instead.
        if source_run.is_none() && !(side_chat && source_point_type == "latest_stable") {
            return Err(dispatch_error(
                command,
                format!("No stable source run was found for fork source {source_point_type}."),
            ));
        }
        if let Some(run) = source_run
            && !is_forkable_source_run_status(required(run, "status"))
        {
            return Err(dispatch_error(
                command,
                forkable_source_run_status_error(run),
            ));
        }
        let source_provider_thread =
            source_run.and_then(|run| provider_thread_for_run(&source.provider_threads, run));
        let now = iso_time(&command["createdAt"]).unwrap_or_else(|| self.now());
        let transfer_id =
            self.services
                .id_allocator
                .context_transfer(source_thread_id, target_thread_id, "fork");
        let mut plan = json!({
            "sourceProjection": {"thread": source.thread},
            "sourceRun": source_run,
            "sourceProviderThread": source_provider_thread,
            "canonicalSourcePoint": source_run.map_or_else(
                || json!({"threadId": source.thread["id"]}),
                |run| context_source_point_for_run(&source, run),
            ),
            "transferId": transfer_id,
            "targetThreadId": target_thread_id,
            "sideChat": side_chat,
            "createdBy": command["createdBy"],
            "creationSource": command["creationSource"],
            "createdAt": now,
        });
        let source_token_usage = source_run
            .and_then(|run| provider_turn_for_run(&source, run))
            .and_then(|turn| turn.get("tokenUsage"));
        plan = spread(
            &plan,
            optional("sourceTokenUsage", source_token_usage.cloned()),
        );
        plan = spread(&plan, optional("title", command.get("title").cloned()));
        let planned = thread_fork_service::layer()
            .plan(&plan)
            .map_err(map_dispatch_error(command))?;
        let (target_thread, transfer) = (planned.target_thread, planned.transfer);
        let transfer_instance_id = match &transfer["sourceProviderInstanceId"] {
            Value::Null => &target_thread["providerInstanceId"],
            instance_id => instance_id,
        }
        .clone();

        self.emit(
            events,
            command,
            json!({
                "type": "thread.created",
                "threadId": target_thread_id,
                "providerInstanceId": target_thread["providerInstanceId"],
                "occurredAt": now,
                "payload": target_thread,
            }),
        );
        self.emit(
            events,
            command,
            json!({
                "type": "context-transfer.created",
                "threadId": target_thread_id,
                "providerInstanceId": transfer_instance_id,
                "occurredAt": now,
                "payload": transfer,
            }),
        );
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests;
