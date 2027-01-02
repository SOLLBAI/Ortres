use crate::orchestrator::prelude::*;

/// The options of `recoverDelegatedTask`.
pub(crate) struct RecoverDelegatedTask<'a> {
    pub source_run_id: Option<&'a str>,
    pub completed_run_id: Option<&'a str>,
}

impl Orchestrator {
    /// `recoverDelegatedTask`: settles again what a run of this thread owes: the wake that the run
    /// `completed_run_id` carried, and the result that the thread has for its parent.
    /// `source_run_id` is a run whose restart continuation just settled.
    pub(crate) async fn recover_delegated_task(
        &self,
        thread_id: &str,
        options: RecoverDelegatedTask<'_>,
    ) -> Dispatched {
        self.recover_task(thread_id, options)
            .await
            .map_err(projection_error(thread_id))
    }

    async fn recover_task(&self, thread_id: &str, options: RecoverDelegatedTask<'_>) -> Dispatched {
        if let Some(run_id) = options.completed_run_id {
            self.with_thread_lock(thread_id, self.recover_wake(thread_id, run_id))
                .await?;
        }
        let parent_thread_id = self
            .app_owned_subagent_parent_thread_id(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        let Some(parent_thread_id) = parent_thread_id else {
            return Ok(());
        };
        if options.source_run_id.is_none()
            && !self
                .projection_store
                .has_pending_delegated_completion(thread_id)
                .await
                .map_err(projection_error(thread_id))?
        {
            return Ok(());
        }
        self.with_thread_lock(&parent_thread_id, async {
            self.offer_child_task_deliveries(&parent_thread_id, thread_id)
                .await?;
            self.finalize_app_owned_subagent(
                thread_id,
                FinalizeAppOwnedSubagent {
                    settled_continuation_of: options.source_run_id,
                    sync_run_id: None,
                },
            )
            .await
        })
        .await
    }

    async fn recover_wake(&self, thread_id: &str, completed_run_id: &str) -> Dispatched {
        let message = self
            .projection_store
            .get_run_message(thread_id, completed_run_id)
            .await
            .map_err(projection_error(thread_id))?;
        let delivery = message
            .as_ref()
            .and_then(|message| message.get("delegatedCompletion"));
        let Some(delivery) = delivery else {
            return Ok(());
        };
        // A prior attempt may have committed the next generation before offering its wake.
        self.offer_delegated_completion_delivery(
            thread_id,
            required(delivery, "parentRunId"),
            None,
        )
        .await?;
        self.finalize_delegated_completion_delivery(thread_id, completed_run_id)
            .await
    }
}
