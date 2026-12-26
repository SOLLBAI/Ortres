use ortres_provider::provider_core::server_subagent_projection::result_of_run::delegated_task_progress;

use crate::orchestrator::delegated_child::task_runs::{awaits_work, delegated_task_runs};
use crate::orchestrator::prelude::*;
use crate::restart_background_note::delegated_task_result_run;

impl Orchestrator {
    /// `delegatedTaskResultPending`: whether the child still owes a result, for the task
    /// `task_id` or else for all its work.
    pub(crate) async fn delegated_task_result_pending(
        &self,
        child_thread_id: &str,
        task_id: Option<&str>,
    ) -> Dispatched<bool> {
        self.result_pending(child_thread_id, task_id)
            .await
            .map_err(projection_error(child_thread_id))
    }

    async fn result_pending(
        &self,
        child_thread_id: &str,
        task_id: Option<&str>,
    ) -> Dispatched<bool> {
        use ProjectionRecordField as Field;
        let child = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[
                    Field::Runs,
                    Field::Messages,
                    Field::Subagents,
                    Field::ProviderThreads,
                    Field::ProviderTurns,
                    Field::Attempts,
                ],
                ProjectionRecordFilter {
                    message_roles: strings(&["user"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(child_thread_id))?;
        if let Some(task_id) = task_id {
            let runs = delegated_task_runs(&child, task_id)?;
            let run = delegated_task_result_run(&runs)
                .filter(|run| delegated_task_terminal_status(&run.status).is_some())
                .and_then(|run| find(&child.runs, Some(&run.id)));
            let Some(run) = run else {
                return Ok(true);
            };
            if awaits_work(&child, &runs, false)? {
                return Ok(true);
            }
            let rows = runs
                .iter()
                .filter_map(|run| find(&child.runs, Some(&run.id)));
            let rows: Vec<Value> = rows.cloned().collect();
            return self.awaits_continuation(child_thread_id, &rows, run).await;
        }
        let progress = delegated_task_progress(&projection_value(&child));
        if text(&progress, "state") != Some("result_available") {
            return Ok(true);
        }
        let result_run = &progress["resultRun"];
        if result_run.is_null() {
            return Ok(false);
        }
        self.awaits_continuation(child_thread_id, &child.runs, result_run)
            .await
    }

    async fn awaits_continuation(
        &self,
        child_thread_id: &str,
        runs: &[Value],
        result_run: &Value,
    ) -> Dispatched<bool> {
        self.child_awaits_restart_continuation(runs, result_run, None)
            .await
            .map_err(projection_error(child_thread_id))
    }
}
