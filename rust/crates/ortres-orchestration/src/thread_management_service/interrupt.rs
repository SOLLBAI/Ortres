//! `interruptThread`.

use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::errors::{ThreadManagementError, ThreadManagementFailure};
use super::reads::ProjectThread;
use super::runs::{is_terminal, latest_active_run};
use super::{OrchestratorV2DispatchResult, ThreadManagement, ThreadManagementOrchestrator};
use crate::orchestrator::prelude::{find, optional, spread, text};

/// `ThreadManagementInterruptInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadManagementInterruptInput {
    pub project_id: String,
    pub command_id: String,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub reason: Option<String>,
}

/// `ThreadManagementInterruptResult`.
#[derive(Debug, Clone, PartialEq)]
pub enum ThreadManagementInterruptResult {
    InterruptRequested {
        run: Value,
        dispatch: OrchestratorV2DispatchResult,
    },
    NoActiveRun,
    AlreadyTerminal {
        run: Value,
    },
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// `interruptThread`.
    pub async fn interrupt_thread(
        &self,
        input: &ThreadManagementInterruptInput,
    ) -> Result<ThreadManagementInterruptResult, ThreadManagementFailure> {
        let target = self
            .get_project_thread_records(
                ProjectThread {
                    project_id: &input.project_id,
                    thread_id: &input.thread_id,
                },
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::ProviderTurns,
                ],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let orchestrator = &self.services.orchestrator;
        let explicit_run = find(&target.runs, input.run_id.as_deref());
        if let Some(run_id) = &input.run_id
            && explicit_run.is_none()
        {
            return Err(ThreadManagementError::RunNotFound {
                thread_id: input.thread_id.clone(),
                run_id: run_id.clone(),
            }
            .into());
        }
        if let Some(run) = explicit_run
            && is_terminal(run)
        {
            return Ok(ThreadManagementInterruptResult::AlreadyTerminal { run: run.clone() });
        }
        if let Some(run) = explicit_run
            && text(run, "status") == Some("queued")
        {
            let dispatch = orchestrator
                .dispatch(&json!({
                    "type": "queued-run.cancel",
                    "commandId": input.command_id,
                    "threadId": input.thread_id,
                    "runId": run["id"],
                }))
                .await?;
            let run = run.clone();
            return Ok(ThreadManagementInterruptResult::InterruptRequested { run, dispatch });
        }
        let run = latest_active_run(&target.runs);
        if let Some(run_id) = &input.run_id
            && run.and_then(|run| text(run, "id")) != Some(run_id)
        {
            return Err(ThreadManagementError::ThreadNotInterruptible {
                thread_id: input.thread_id.clone(),
                run_id: run_id.clone(),
            }
            .into());
        }
        let Some(run) = run else {
            return Ok(ThreadManagementInterruptResult::NoActiveRun);
        };
        let command = json!({
            "type": "run.interrupt",
            "commandId": input.command_id,
            "threadId": input.thread_id,
            "runId": run["id"],
        });
        let command = spread(&command, optional("reason", input.reason.clone()));
        let dispatch = orchestrator.dispatch(&command).await?;
        let run = run.clone();
        Ok(ThreadManagementInterruptResult::InterruptRequested { run, dispatch })
    }
}
