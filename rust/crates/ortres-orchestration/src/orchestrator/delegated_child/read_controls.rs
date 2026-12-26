use ortres_provider::provider_core::server_subagent_projection::result_of_run::delegated_task_progress;
use ortres_store::control_reads::contexts::DelegatedChildControlRecords;

use crate::orchestrator::prelude::*;

/// What `readDelegatedChildControls` answers.
#[derive(Debug, Clone)]
pub(crate) struct ReadDelegatedChildControls {
    pub controls: DelegatedChildControlRecords,
    /// `delegatedTaskProgress(controls)`.
    pub progress: Value,
}

/// `progressAfterTurn`: a waiting run has ended its turn, so its task waits only on the work it
/// left.
pub(crate) fn progress_after_turn(child: &ThreadRecords) -> Value {
    let mut child = projection_value(child);
    if let Some(runs) = child["runs"].as_array_mut() {
        for run in runs {
            if text(run, "status") == Some("waiting") {
                run["status"] = json!("completed");
            }
        }
    }
    delegated_task_progress(&child)
}

impl Orchestrator {
    /// `readAllDelegatedChildControls`.
    pub(crate) async fn read_all_delegated_child_controls(
        &self,
        child_thread_id: &str,
    ) -> Dispatched<DelegatedChildControlRecords> {
        use ProjectionRecordField as Field;
        let records = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[
                    Field::Runs,
                    Field::Messages,
                    Field::Subagents,
                    Field::ProviderThreads,
                ],
                ProjectionRecordFilter {
                    message_roles: strings(&["user"]),
                    delegated_task_messages_only: true,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(child_thread_id))?;
        Ok(DelegatedChildControlRecords {
            records,
            runs_floor: None,
        })
    }

    /// `readDelegatedChildControls`.
    pub(crate) async fn read_delegated_child_controls(
        &self,
        child_thread_id: &str,
        task_ids: &[String],
    ) -> Dispatched<ReadDelegatedChildControls> {
        let read = self
            .projection_store
            .get_delegated_child_controls(child_thread_id, task_ids, DELEGATED_CHILD_RUN_WINDOW)
            .await
            .map_err(projection_error(child_thread_id))?;
        let mut controls = self.with_held_run_messages(child_thread_id, read).await?;
        let mut progress = delegated_task_progress(&projection_value(&controls.records));
        // The latest result may have ended before the runs read above; then read them all.
        let left_out = controls.runs_floor.as_ref().is_some_and(|floor| {
            let result_run = &progress["resultRun"];
            result_run.is_null() || !ran_since(result_run, floor)
        });
        if left_out {
            let all = self
                .read_all_delegated_child_controls(child_thread_id)
                .await?;
            controls = self.with_held_run_messages(child_thread_id, all).await?;
            progress = delegated_task_progress(&projection_value(&controls.records));
        }
        Ok(ReadDelegatedChildControls { controls, progress })
    }

    /// `readHeldRunMessages`. Progress tells a held wake from a held message the user wrote by the
    /// run's message.
    async fn with_held_run_messages(
        &self,
        child_thread_id: &str,
        mut read: DelegatedChildControlRecords,
    ) -> Dispatched<DelegatedChildControlRecords> {
        let held_run_ids: Vec<String> = read
            .records
            .runs
            .iter()
            .filter(|run| text(run, "status") == Some("queued") && run["queueHeld"] == true)
            .map(|run| required(run, "id").to_owned())
            .collect();
        if held_run_ids.is_empty() {
            return Ok(read);
        }
        let held = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[ProjectionRecordField::Messages],
                ProjectionRecordFilter {
                    message_roles: strings(&["user"]),
                    message_run_ids: Some(held_run_ids),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(child_thread_id))?;
        read.records.messages.extend(held.messages);
        Ok(read)
    }
}

#[cfg(test)]
mod tests;
