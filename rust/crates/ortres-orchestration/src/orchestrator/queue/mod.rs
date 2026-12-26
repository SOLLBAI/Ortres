//! The queue of a thread: starting its next run, and the runs that wait.

use super::prelude::*;

mod cancel_stale_question_wakes;
mod fail_queued_run_start;
mod queue_resume;
pub(crate) mod queued_run_cancel;
mod release_unattended_holds;
mod requeue_unread_steers;
mod resume_queued_runs;
mod retry_continuation_start;
mod start_queued_run;

/// The options of `startNextQueuedRun`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StartNextQueuedRun {
    pub failed_run_id: Option<String>,
    pub ended_run_id: Option<String>,
    pub queued_run_id: Option<String>,
    /// Treat the latest executed run as the one that just ended, as its run-end handler would.
    pub latest_run_ended: bool,
    pub user_started: bool,
}

impl Orchestrator {
    /// `startNextQueuedRun`. A provider failure hold leaves buffered wakes unheld, so a second
    /// pass starts the first one.
    pub(crate) async fn start_next_queued_run(
        &self,
        thread_id: &str,
        options: StartNextQueuedRun,
    ) -> Dispatched {
        if self.start_next_queued_run_once(thread_id, options).await? {
            self.start_next_queued_run_once(thread_id, StartNextQueuedRun::default())
                .await?;
        }
        Ok(())
    }

    async fn start_next_queued_run_once(
        &self,
        thread_id: &str,
        options: StartNextQueuedRun,
    ) -> Dispatched<bool> {
        match self.start_if_queued(thread_id, &options).await {
            Ok(wake_left_unheld) => Ok(wake_left_unheld),
            Err(cause) => {
                self.fail_queued_run_start(thread_id, &cause, options.queued_run_id.as_deref())
                    .await?;
                Ok(false)
            }
        }
    }

    async fn start_if_queued(
        &self,
        thread_id: &str,
        options: &StartNextQueuedRun,
    ) -> Dispatched<bool> {
        let can_start = self.projection_store.can_start_queued_run(thread_id).await;
        if !can_start.map_err(projection_error(thread_id))? {
            return Ok(false);
        }
        let projection = self.read_command_projection(thread_id, None).await?;
        if !projection.thread["archivedAt"].is_null()
            || !projection.thread["deletedAt"].is_null()
            || projection.runs.iter().any(is_active_run)
        {
            return Ok(false);
        }
        let projection = if self.cancel_stale_question_wakes(&projection).await? {
            self.read_command_projection(thread_id, None).await?
        } else {
            projection
        };
        self.start_queued_run(projection, options).await
    }
}
