use futures::StreamExt;
use ortres_store::recovery_thread_ids::RecoveryKind;

use crate::orchestrator::prelude::*;

const RECOVERY_CONCURRENCY: usize = 8;

impl Orchestrator {
    /// `recoverDelegatedTasks`: after a restart, settles the results that children owe their
    /// parents, the wakes that parents hold, and the steers that no provider read. A thread that
    /// fails does not keep the others from it.
    pub(crate) async fn recover_delegated_tasks(&self) -> Dispatched {
        let children = self
            .recovery_threads(
                RecoveryKind::SubagentResults,
                "Failed to inspect app-owned subagents during recovery",
            )
            .await;
        futures::stream::iter(&children)
            .for_each_concurrent(RECOVERY_CONCURRENCY, |child_thread_id| async move {
                if let Err(cause) = self.recover_subagent_result(child_thread_id).await {
                    tracing::warn!(
                        child_thread_id,
                        %cause,
                        "Failed to recover terminal app-owned subagent"
                    );
                }
            })
            .await;
        let parents = self
            .recovery_threads(
                RecoveryKind::DelegatedCompletions,
                "Failed to inspect delegated completion delivery during recovery",
            )
            .await;
        futures::stream::iter(&parents)
            .for_each_concurrent(RECOVERY_CONCURRENCY, |thread_id| async move {
                let recover = self.recover_deliveries(thread_id);
                if let Err(cause) = self.with_thread_lock(thread_id, recover).await {
                    tracing::warn!(
                        thread_id,
                        %cause,
                        "Failed to recover delegated completion delivery"
                    );
                }
            })
            .await;
        // Recovery leaves a steer the provider had not read pending, and no run update follows it.
        let steered = self
            .recovery_threads(
                RecoveryKind::UnreadSteers,
                "Failed to inspect unread steers during recovery",
            )
            .await;
        for thread_id in &steered {
            let requeue = self.requeue_unread_steers(thread_id, None);
            if let Err(cause) = self.with_thread_lock(thread_id, requeue).await {
                tracing::warn!(
                    thread_id,
                    %cause,
                    "Failed to requeue an unread steer during recovery"
                );
            }
        }
        Ok(())
    }

    /// The threads to recover, none with `warning` when they cannot be read.
    async fn recovery_threads(&self, kind: RecoveryKind, warning: &'static str) -> Vec<String> {
        match self.projection_store.get_recovery_thread_ids(kind).await {
            Ok(thread_ids) => thread_ids,
            Err(cause) => {
                tracing::warn!(%cause, "{warning}");
                Vec::new()
            }
        }
    }

    async fn recover_subagent_result(&self, child_thread_id: &str) -> Dispatched {
        let thread = self
            .projection_store
            .get_thread_shell(child_thread_id)
            .await
            .map_err(projection_error(child_thread_id))?;
        let parent_thread_id = thread
            .as_ref()
            .and_then(|thread| text(&thread["lineage"], "parentThreadId"));
        let Some(parent_thread_id) = parent_thread_id else {
            return Ok(());
        };
        let finalize = self.finalize_app_owned_subagent(
            child_thread_id,
            FinalizeAppOwnedSubagent {
                settled_continuation_of: None,
                sync_run_id: None,
            },
        );
        self.with_thread_lock(parent_thread_id, finalize).await
    }

    async fn recover_deliveries(&self, thread_id: &str) -> Dispatched {
        let runs = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(thread_id))?
            .runs;
        // Only the current delivery's run can settle its cohort; revisiting historical delivery
        // runs repeatedly reloads the thread.
        let open_deliveries: Vec<&str> = runs
            .iter()
            .filter_map(|run| text(&run["delegatedCompletion"]["delivery"], "messageId"))
            .collect();
        let ended_delivery_runs: Vec<&str> = runs
            .iter()
            .filter(|run| {
                delegated_task_terminal_status(required(run, "status")).is_some()
                    && open_deliveries.contains(&required(run, "userMessageId"))
            })
            .map(|run| required(run, "id"))
            .collect();
        if ended_delivery_runs.is_empty() {
            return self.offer_deliveries_of(thread_id, &runs).await;
        }
        for run_id in ended_delivery_runs {
            self.finalize_delegated_completion_delivery(thread_id, run_id)
                .await?;
        }
        self.offer_delegated_completion_deliveries(thread_id).await
    }
}
