use crate::checkpoint_restore_safety::SHARED_WORKSPACE_RESTORE_MESSAGE;
use crate::checkpoint_rollback_service::managed_restore_root;
use crate::command_policy::ensure_queued_messages::ensure_rollback;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchCheckpointRollback`: asks the provider to forget what followed a checkpoint, and
    /// the worktree to return to it. The effect worker does both, once the thread's runs are over.
    pub(crate) async fn dispatch_checkpoint_rollback(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let thread_id = required(command, "threadId");
        let checkpoint_id = required(command, "checkpointId");
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::ProviderThreads,
                    Field::Checkpoints,
                    Field::CheckpointScopes,
                    Field::Runs,
                    Field::ProviderTurns,
                    Field::Attempts,
                ],
                ProjectionRecordFilter {
                    turn_item_types: Some(Vec::new()),
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let thread = &projection.thread;
        if !thread["deletedAt"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Thread {thread_id} is deleted."),
            ));
        }
        let active_provider_thread_id = text(thread, "activeProviderThreadId");
        let Some(provider_thread) = find(&projection.provider_threads, active_provider_thread_id)
        else {
            return Err(dispatch_error(
                command,
                "No active provider thread exists for rollback.",
            ));
        };
        let provider_thread_id = required(provider_thread, "id");
        if provider_thread["providerSessionId"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Provider thread {provider_thread_id} has no provider session."),
            ));
        }
        let instance_id = required(&thread["modelSelection"], "instanceId");
        self.ensure_provider_rolls_back(command, instance_id)
            .await?;

        let Some(checkpoint) = find(&projection.checkpoints, Some(checkpoint_id)) else {
            return Err(dispatch_error(
                command,
                format!("Checkpoint {checkpoint_id} was not found."),
            ));
        };
        let restores_files = command["restoreFiles"] != false;
        let task_folder = match text(thread, "worktreePath").filter(|_| restores_files) {
            Some(worktree_path) => self
                .services
                .task_folder_store
                .find_containing(worktree_path)
                .await
                .map_err(map_dispatch_error(command))?,
            None => None,
        };
        let target_ordinal = checkpoint["appRunOrdinal"].as_i64().unwrap_or(0);
        ensure_restorable(command, &projection, checkpoint, task_folder.as_ref())?;
        let scope = target_scope(command, &projection, checkpoint)?;
        if restores_files {
            let repositories = task_folder
                .iter()
                .flat_map(|folder| list(folder, "repositories"));
            let worktree_paths: Vec<String> = repositories
                .map(|repository| required(repository, "worktreePath").to_owned())
                .collect();
            let managed_worktree = match text(thread, "worktreePath") {
                Some(worktree_path) => {
                    let root = managed_restore_root(worktree_path, task_folder.as_ref());
                    (self.services.is_managed_worktree_path)(root).await
                }
                None => false,
            };
            let is_isolated = self
                .services
                .checkpoint_restore_safety
                .is_checkpoint_restore_isolated(
                    thread_id,
                    text(thread, "worktreePath"),
                    required(scope, "cwd"),
                    &worktree_paths,
                    managed_worktree,
                )
                .await
                .map_err(map_dispatch_error(command))?;
            if !is_isolated {
                return Err(dispatch_error(command, SHARED_WORKSPACE_RESTORE_MESSAGE));
            }
        }
        if target_ordinal > 0 {
            ensure_provider_thread_ran(command, &projection, target_ordinal, provider_thread_id)?;
        }

        let now = self.now();
        let requested = json!({
            "rollbackRequestId": command["commandId"],
            "rollbackFailure": null,
            "rollbackUnrestored": null,
            "updatedAt": now,
        });
        self.emit(
            events,
            command,
            json!({
                "type": "thread.metadata-updated",
                "threadId": thread_id,
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(thread, requested),
            }),
        );
        let scope_id = required(scope, "id");
        self.emit(
            events,
            command,
            json!({
                "type": "checkpoint.rollback-requested",
                "threadId": thread_id,
                "providerInstanceId": instance_id,
                "occurredAt": now,
                "payload": {
                    "scopeId": scope_id,
                    "checkpointId": checkpoint_id,
                    "requestedAt": now,
                },
            }),
        );
        let command_id = command_id(command);
        effects.push(PendingOrchestrationEffectV2 {
            id: format!(
                "effect:{command_id}:provider-thread.rollback:{provider_thread_id}:{checkpoint_id}"
            ),
            command_id: command_id.to_owned(),
            thread_id: thread_id.to_owned(),
            request: OrchestrationEffectRequestV2::ProviderThreadRollback {
                restore_files: command["restoreFiles"].as_bool(),
                provider_thread_id: provider_thread_id.to_owned(),
                checkpoint_id: checkpoint_id.to_owned(),
                scope_id: scope_id.to_owned(),
            },
            available_at: None,
        });
        Ok(())
    }

    async fn ensure_provider_rolls_back(&self, command: &Value, instance_id: &str) -> Dispatched {
        let adapter_error = |cause: WriteCause| OrchestratorError::ProviderAdapter {
            command_id: command_id(command).to_owned(),
            provider_instance_id: instance_id.to_owned(),
            cause: Some(cause),
        };
        let adapter = self
            .services
            .provider_adapters
            .get(instance_id)
            .await
            .map_err(|cause| adapter_error(cause.into()))?;
        let capabilities = adapter
            .get_capabilities()
            .await
            .map_err(|cause| adapter_error(cause.into()))?;
        let checkpointing = &capabilities["checkpointing"];
        ensure_rollback(
            command_id(command),
            required(command, "threadId"),
            instance_id,
            capabilities["threads"]["canRollbackThread"] == true,
            checkpointing["providerCanRollbackConversation"] == true,
            capabilities["context"]["canConsumeHandoffSummaries"] == true,
            checkpointing["providerRollbackReturnsSnapshot"] == true,
        )
        .map_err(map_dispatch_error(command))
    }
}

/// Missing or failed snapshots support a rewind of the conversation only.
fn ensure_restorable(
    command: &Value,
    projection: &ThreadRecords,
    checkpoint: &Value,
    task_folder: Option<&Value>,
) -> Dispatched {
    let keeps_files = command["restoreFiles"] == false;
    let status = required(checkpoint, "status");
    let is_restorable = match status {
        "ready" => true,
        "error" => keeps_files,
        "missing" => {
            keeps_files
                || task_folder
                    .is_some_and(|folder| restores_repositories(projection, checkpoint, folder))
        }
        _ => false,
    };
    if is_restorable {
        return Ok(());
    }
    Err(dispatch_error(
        command,
        format!(
            "Checkpoint {} is {status} and cannot be restored.",
            required(checkpoint, "id")
        ),
    ))
}

/// A task folder's linked project folder has no snapshot; its repositories can still restore.
fn restores_repositories(
    projection: &ThreadRecords,
    checkpoint: &Value,
    task_folder: &Value,
) -> bool {
    let target_ordinal = checkpoint["appRunOrdinal"].as_i64().unwrap_or(0);
    task_folder["projectIsWorktree"] != true
        && projection
            .checkpoint_scopes
            .iter()
            .filter(|scope| text(scope, "repositoryPath").is_some())
            .any(|scope| {
                let checkpoints = projection.checkpoints.iter();
                let of_scope = checkpoints.filter(|row| row["scopeId"] == scope["id"]);
                let of_scope: Vec<Value> = of_scope.cloned().collect();
                repository_rewind_checkpoint(&of_scope, target_ordinal).is_some()
            })
}

fn target_scope<'a>(
    command: &Value,
    projection: &'a ThreadRecords,
    checkpoint: &Value,
) -> Dispatched<&'a Value> {
    let checkpoint_id = required(checkpoint, "id");
    let scope_id = required(checkpoint, "scopeId");
    let Some(scope) = find(&projection.checkpoint_scopes, Some(scope_id)) else {
        return Err(dispatch_error(
            command,
            format!("Checkpoint scope {scope_id} was not found."),
        ));
    };
    let asked_scope_id = required(command, "scopeId");
    if scope_id != asked_scope_id {
        return Err(dispatch_error(
            command,
            format!(
                "Checkpoint {checkpoint_id} belongs to scope {scope_id}, not {asked_scope_id}."
            ),
        ));
    }
    // A repository's checkpoints follow the thread's; they are not a place to rewind to.
    if text(scope, "repositoryPath").is_some() {
        return Err(dispatch_error(
            command,
            format!(
                "Checkpoint {checkpoint_id} belongs to a tracked repository; roll back to the thread's own checkpoint instead."
            ),
        ));
    }
    Ok(scope)
}

/// The provider can only return to a turn that its current conversation holds.
fn ensure_provider_thread_ran(
    command: &Value,
    projection: &ThreadRecords,
    target_ordinal: i64,
    provider_thread_id: &str,
) -> Dispatched {
    let checkpoint_id = required(command, "checkpointId");
    let mut runs = projection.runs.iter();
    let turn = runs
        .find(|run| number(run, "ordinal") == target_ordinal)
        .filter(|run| text(run, "status") != Some("rolled_back"))
        .and_then(|run| provider_turn_for_run(projection, run));
    let Some(turn) = turn else {
        return Err(dispatch_error(
            command,
            format!(
                "Cannot roll back to checkpoint {checkpoint_id}: its provider turn is unavailable."
            ),
        ));
    };
    let turn_thread_id = required(turn, "providerThreadId");
    if turn_thread_id != provider_thread_id {
        return Err(dispatch_error(
            command,
            format!(
                "Cannot roll back provider thread {provider_thread_id} to checkpoint {checkpoint_id}: target provider turn {} belongs to provider thread {turn_thread_id}.",
                required(turn, "id")
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
