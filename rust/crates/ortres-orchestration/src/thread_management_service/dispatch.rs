//! `dispatch`: every command that this service sends for a caller goes through here, so none starts
//! work on a provider instance that its project disabled.

use ortres_shared::server_settings::resolve_project_provider_instance_enabled;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::errors::{ThreadManagementError, ThreadManagementFailure};
use super::{OrchestratorV2DispatchResult, ThreadManagement, ThreadManagementOrchestrator};
use crate::command_receipt_store::CommandReceiptV2;
use crate::orchestrator::prelude::{
    command_id, command_type, dispatch_error, find, required, strings,
};
use crate::provider_commit_batch::BoxError;

/// `existingThreadIdsForCommand`: the threads whose imported v1 transcript the command needs.
pub(super) fn existing_thread_ids_for_command(command: &Value) -> Vec<&str> {
    let both = |first: &'static str, second: &'static str| {
        let (first, second) = (required(command, first), required(command, second));
        if first == second {
            vec![first]
        } else {
            vec![first, second]
        }
    };
    match command_type(command) {
        // Read-state commands only rewrite the thread payload's visited/unread watermark and open
        // stats; they never touch messages, so they do not need the imported v1 transcript
        // hydrated first. Visits fire on every thread-activity bump while a thread is open, so
        // keeping them off the import path matters.
        "thread.create" | "thread.visit" | "thread.mark-unread" => Vec::new(),
        "thread.fork" => vec![required(command, "sourceThreadId")],
        "thread.merge_back" => both("sourceThreadId", "targetThreadId"),
        "delegated_task.request"
        | "delegated_task.wake-policy"
        | "delegated_task.completion-delivery.acknowledge"
        | "delegated_task.completion-delivery.dispose"
        | "delegated_task.remote.request"
        | "delegated_task.remote.complete"
        | "delegated_task.remote.stop" => vec![required(command, "parentThreadId")],
        "thread.created.record" => both("parentThreadId", "targetThreadId"),
        _ => vec![required(command, "threadId")],
    }
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// The receipt of a command. One that cannot be read counts as none.
    pub(super) async fn receipt(&self, command_id: &str) -> Option<CommandReceiptV2> {
        let receipt = self.services.receipts.get_by_command_id(command_id).await;
        receipt.ok().flatten()
    }

    /// `hasReceipt`. Receipt replays start no work; skip enablement checks with the same command id
    /// so settings cannot reject accepted retries.
    pub async fn has_receipt(&self, command_id: &str) -> bool {
        self.receipt(command_id).await.is_some()
    }

    /// `isProviderInstanceEnabledForProject`. An error is what `Effect.orDie` dies of.
    pub async fn is_provider_instance_enabled_for_project(
        &self,
        project_id: &str,
        instance_id: &str,
    ) -> Result<bool, BoxError> {
        let settings = self.services.server_settings.get_settings().await?;
        Ok(resolve_project_provider_instance_enabled(
            &settings,
            Some(project_id),
            instance_id,
        ))
    }

    /// `assertProviderInstanceEnabled`.
    pub async fn assert_provider_instance_enabled(
        &self,
        project_id: &str,
        command_id: &str,
        instance_id: &str,
    ) -> Result<(), ThreadManagementFailure> {
        if self.has_receipt(command_id).await {
            return Ok(());
        }
        let enabled = self
            .is_provider_instance_enabled_for_project(project_id, instance_id)
            .await
            .map_err(ThreadManagementFailure::Defect)?;
        if enabled {
            return Ok(());
        }
        Err(ThreadManagementError::ProviderInstanceDisabled {
            project_id: project_id.to_owned(),
            instance_id: instance_id.to_owned(),
        }
        .into())
    }

    /// `assertDispatchTargetEnabled`.
    async fn assert_dispatch_target_enabled(
        &self,
        command: &Value,
    ) -> Result<(), ThreadManagementFailure> {
        let orchestrator = &self.services.orchestrator;
        let (thread_id, fields, filter): (_, &[_], _) = match command_type(command) {
            "thread.metadata.update" if command.get("continuation").is_none() => return Ok(()),
            "thread.metadata.update" | "message.dispatch" => (
                required(command, "threadId"),
                &[],
                ProjectionRecordFilter::default(),
            ),
            "delegated_task.request" => (
                required(command, "parentThreadId"),
                &[],
                ProjectionRecordFilter::default(),
            ),
            "prepared-run.release" | "prepared-run.retry" => (
                required(command, "threadId"),
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter {
                    run_ids: strings(&[required(command, "runId")]),
                    ..ProjectionRecordFilter::default()
                },
            ),
            _ => return Ok(()),
        };
        let records = orchestrator
            .get_thread_records(thread_id, fields, filter)
            .await?;
        let thread_selection = &records.thread["modelSelection"];
        let instance_id = match command_type(command) {
            "thread.metadata.update" => required(thread_selection, "instanceId"),
            "message.dispatch" => required(
                command.get("modelSelection").unwrap_or(thread_selection),
                "instanceId",
            ),
            "delegated_task.request" => required(&command["modelSelection"], "instanceId"),
            _ => {
                let Some(run) = find(&records.runs, Some(required(command, "runId"))) else {
                    return Ok(());
                };
                required(run, "providerInstanceId")
            }
        };
        let project_id = match command_type(command) {
            "delegated_task.request" => command
                .get("projectId")
                .and_then(Value::as_str)
                .unwrap_or(required(&records.thread, "projectId")),
            _ => required(&records.thread, "projectId"),
        };
        self.assert_provider_instance_enabled(project_id, command_id(command), instance_id)
            .await
    }

    /// `dispatch`.
    pub async fn dispatch(
        &self,
        command: &Value,
    ) -> Result<OrchestratorV2DispatchResult, ThreadManagementFailure> {
        for thread_id in existing_thread_ids_for_command(command) {
            self.ensure_legacy_transcript(thread_id)
                .await
                .map_err(|cause| dispatch_error(command, cause))?;
        }
        self.assert_dispatch_target_enabled(command).await?;
        Ok(self.services.orchestrator.dispatch(command).await?)
    }
}
