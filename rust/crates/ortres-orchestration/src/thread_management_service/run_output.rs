//! `submitRunOutput`.

use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::errors::{ThreadManagementError, ThreadManagementFailure};
use super::runs::{cancelled_before_start, latest_active_run, newest};
use super::{ThreadManagement, ThreadManagementOrchestrator, ThreadRecords};
use crate::command_receipt_store::CommandReceiptV2Status;
use crate::context_boundary::context_boundary_ordinal;
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::prelude::{number, required, text};

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// `submitRunOutput`: stores what the thread's running turn returns, once it fits the schema
    /// that turn declared. Answers the id of the run it went to.
    pub async fn submit_run_output(
        &self,
        thread_id: &str,
        command_id: &str,
        json: &str,
    ) -> Result<String, ThreadManagementFailure> {
        let orchestrator = &self.services.orchestrator;
        let records = orchestrator
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await?;
        // A retry of a submission already taken answers for the run it went to, which a run asked
        // for a result since may have followed. Replaying the receipt ignores the command's run
        // and value.
        let receipt = self.receipt(command_id).await;
        if receipt.is_some_and(|receipt| receipt.status == CommandReceiptV2Status::Accepted)
            && let Some(any_run) = records.runs.first()
        {
            let replayed = orchestrator
                .dispatch(&json!({
                    "type": "run.output.submit",
                    "commandId": command_id,
                    "threadId": thread_id,
                    "runId": any_run["id"],
                    "value": null,
                }))
                .await?;
            let submitted = replayed
                .stored_events
                .iter()
                .find(|stored| text(&stored["event"], "type") == Some("run.output-submitted"));
            if let Some(run_id) = submitted.and_then(|stored| text(&stored["event"], "runId")) {
                return Ok(run_id.to_owned());
            }
        }
        let rejected = |problem: String, cause| ThreadManagementError::RunOutputRejected {
            thread_id: thread_id.to_owned(),
            problem,
            cause,
        };
        let not_asked = || {
            let problem = "This turn was not asked for a result. Reply in your message instead.";
            rejected(problem.to_owned(), None)
        };
        let Some(active) = latest_active_run(&records.runs) else {
            return Err(not_asked().into());
        };
        let run = if active.get("outputSchema").is_some() {
            Some(active)
        } else {
            self.owed_run(thread_id, &records).await?
        };
        let Some((run, schema)) = run.and_then(|run| Some((run, run.get("outputSchema")?))) else {
            return Err(not_asked().into());
        };
        let value = self
            .services
            .output_schemas
            .check_output(schema, json)
            .map_err(|rejection| rejected(rejection.problem, rejection.cause))?;
        self.dispatch(&json!({
            "type": "run.output.submit",
            "commandId": command_id,
            "threadId": thread_id,
            "runId": run["id"],
            "value": value,
        }))
        .await?;
        Ok(required(run, "id").to_owned())
    }

    /// `owed`. A turn that ended without its result still owes it: the agent may have ended it to
    /// wait for something, and answer from the turn that woke it. Only the newest started run asked
    /// for one can owe it, and only while the agent's conversation still reaches it.
    async fn owed_run<'a>(
        &self,
        thread_id: &str,
        records: &'a ThreadRecords,
    ) -> Result<Option<&'a Value>, OrchestratorError> {
        let asked = newest(records.runs.iter().filter(|run| {
            run.get("outputSchema").is_some()
                && text(run, "status") != Some("queued")
                && !cancelled_before_start(run)
        }));
        let Some(owing) = asked
            .filter(|run| text(run, "status") == Some("completed") && run.get("output").is_none())
        else {
            return Ok(None);
        };
        let ordinal = number(owing, "ordinal");
        let started_afresh = records
            .runs
            .iter()
            .any(|later| later["freshContext"] == true && number(later, "ordinal") > ordinal);
        if !started_afresh {
            return Ok(Some(owing));
        }
        let conversation = self
            .services
            .orchestrator
            .get_thread_records(
                thread_id,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::TurnItems,
                ],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let boundary = context_boundary_ordinal(&conversation.runs, &conversation.turn_items);
        Ok((boundary <= ordinal).then_some(owing))
    }
}
