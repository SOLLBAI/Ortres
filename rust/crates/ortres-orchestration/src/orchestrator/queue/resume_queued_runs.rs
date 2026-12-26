use ortres_store::recovery_thread_ids::RecoveryKind;

use crate::orchestrator::prelude::*;
use crate::orchestrator::queue::StartNextQueuedRun;

impl Orchestrator {
    /// `resumeQueuedRuns`: starts what waited while the server was down, and answers on how many
    /// threads.
    pub(crate) async fn resume_queued_runs(&self) -> Dispatched<i64> {
        let command = json!({
            "commandId": "command:system:resume-queued-runs",
            "type": "message.dispatch",
        });
        let thread_ids = self
            .projection_store
            .get_recovery_thread_ids(RecoveryKind::QueuedRuns)
            .await
            .map_err(map_dispatch_error(&command))?;
        let mut resumed = 0;
        for thread_id in thread_ids {
            match self.resume_queue(&thread_id).await {
                Ok(true) => resumed += 1,
                Ok(false) => {}
                // One thread's queue must not keep the others from starting.
                Err(cause) => {
                    tracing::warn!(
                        thread_id,
                        %cause,
                        "Failed to resume queued V2 run after recovery"
                    );
                }
            }
        }
        Ok(resumed)
    }

    async fn resume_queue(&self, thread_id: &str) -> Dispatched<bool> {
        let can_start = self.projection_store.can_start_queued_run(thread_id).await;
        if !can_start.map_err(projection_error(thread_id))? {
            return Ok(false);
        }
        self.with_thread_lock(
            thread_id,
            self.start_next_queued_run(thread_id, StartNextQueuedRun::default()),
        )
        .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
