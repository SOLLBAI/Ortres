//! Prepares the workspace of a run that is already stored: a retry, or a run that another service
//! queued.

use std::sync::Arc;

use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::Deserialize;
use serde_json::{Value, json};

use super::errors::failure_detail;
use super::{
    AskedByAgent, PreparationInput, ThreadLaunch, ThreadLaunchInitialMessage,
    ThreadLaunchPreparationInput, ThreadLaunchWorkspaceStrategy,
};
use crate::orchestrator::prelude::{find, list, required, text};
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use crate::thread_management_service::ThreadManagementFailure;

/// `askedByAgent`: who sent a run's message asked for the run; preparing it again asks for the same
/// run.
pub(super) fn asked_by_agent(thread: &Value, message: Option<&Value>) -> Option<AskedByAgent> {
    let author = message
        .and_then(|message| text(message, "createdBy"))
        .or_else(|| text(thread, "createdBy"));
    (author == Some("agent")).then(|| AskedByAgent {
        thread_id: message
            .and_then(|message| text(message, "senderThreadId"))
            .map(str::to_owned),
    })
}

/// The `workspacePreparation` of a run. One that cannot be read must fail the run, which would
/// otherwise wait for its workspace forever.
pub(super) fn run_strategy(
    thread_id: &str,
    run: &Value,
) -> Result<Option<ThreadLaunchWorkspaceStrategy>, OrchestratorError> {
    let strategy = run.get("workspacePreparation");
    let strategy = strategy.map(ThreadLaunchWorkspaceStrategy::deserialize);
    strategy
        .transpose()
        .map_err(|cause| OrchestratorError::Projection {
            thread_id: thread_id.to_owned(),
            cause: Some(cause.into()),
        })
}

/// A field of a record, where `undefined` is an absent key.
pub(super) fn field(record: &Value, key: &str) -> Option<Value> {
    record.get(key).filter(|value| !value.is_null()).cloned()
}

impl ThreadLaunch {
    /// The message that a run answers.
    pub(super) async fn run_message(
        &self,
        thread_id: &str,
        run: &Value,
    ) -> Result<Option<Value>, OrchestratorError> {
        let message_id = required(run, "userMessageId");
        let filter = ProjectionRecordFilter {
            message_ids: Some(vec![message_id.to_owned()]),
            ..ProjectionRecordFilter::default()
        };
        let threads = &self.services.threads;
        let records =
            threads.get_thread_records(thread_id, &[ProjectionRecordField::Messages], filter);
        let messages = records.await?.messages;
        Ok(find(&messages, Some(message_id)).cloned())
    }

    /// `prepareRun`.
    pub(super) async fn prepare_run(self: &Arc<Self>, input: &ThreadLaunchPreparationInput) {
        let Err(error) = self.schedule_run(input).await else {
            return;
        };
        let detail = failure_detail(&error.into());
        self.fail_prepared_run(
            &input.command_id,
            &input.thread_id,
            Some(&input.run_id),
            &detail,
            None,
        )
        .await;
    }

    /// `retryPreparation`.
    pub(super) async fn retry_preparation(
        self: &Arc<Self>,
        input: &ThreadLaunchPreparationInput,
    ) -> Result<OrchestratorV2DispatchResult, ThreadManagementFailure> {
        let retry = json!({
            "type": "prepared-run.retry",
            "commandId": input.command_id,
            "threadId": input.thread_id,
            "runId": input.run_id,
        });
        let dispatched = self.services.threads.dispatch(&retry).await?;
        self.prepare_run(input).await;
        Ok(dispatched)
    }

    /// `scheduleRunPreparation`, for a run that still waits for its workspace.
    async fn schedule_run(
        self: &Arc<Self>,
        input: &ThreadLaunchPreparationInput,
    ) -> Result<(), OrchestratorError> {
        let filter = ProjectionRecordFilter {
            run_ids: Some(vec![input.run_id.clone()]),
            ..ProjectionRecordFilter::default()
        };
        let threads = &self.services.threads;
        let records =
            threads.get_thread_records(&input.thread_id, &[ProjectionRecordField::Runs], filter);
        let records = records.await?;
        let Some(run) = find(&records.runs, Some(&input.run_id)) else {
            return Ok(());
        };
        let Some(asked_for) = run_strategy(&input.thread_id, run)? else {
            return Ok(());
        };
        if text(run, "status") != Some("preparing") {
            return Ok(());
        }
        let Some(reservation) = self.reserve_preparation(&input.command_id) else {
            return Ok(());
        };
        let message = self.run_message(&input.thread_id, run).await?;
        let thread = &records.thread;
        let recorded = text(thread, "worktreePath").zip(text(thread, "branch"));
        let (workspace_strategy, reused_worktree_base) = match (asked_for, recorded) {
            (
                ThreadLaunchWorkspaceStrategy::Worktree { base_ref, .. },
                Some((worktree_path, branch)),
            ) => {
                let existing = ThreadLaunchWorkspaceStrategy::ExistingWorktree {
                    worktree_path: worktree_path.to_owned(),
                    branch: Some(branch.to_owned()),
                };
                (existing, Some(base_ref))
            }
            (asked_for, _) => (asked_for, None),
        };
        let asked_by_agent = asked_by_agent(thread, message.as_ref());
        let initial_message = message.map(|message| ThreadLaunchInitialMessage {
            text: required(&message, "text").to_owned(),
            attachments: list(&message, "attachments").to_vec(),
            context: field(&message, "context"),
            output_schema: field(run, "outputSchema"),
            ..ThreadLaunchInitialMessage::default()
        });
        let preparation = PreparationInput {
            command_id: input.command_id.clone(),
            project_id: required(thread, "projectId").to_owned(),
            workspace_strategy,
            initial_message,
            link_origin: field(thread, "linkOrigin"),
            reused_worktree_base,
            asked_by_agent,
        };
        self.schedule_preparation(
            preparation,
            input.thread_id.clone(),
            Some(input.run_id.clone()),
            reservation,
        );
        Ok(())
    }
}
