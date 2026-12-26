//! The queue of a thread: starting its next run, and the runs that wait.

use super::closure::{Defect, is_unported};
use super::prelude::*;
use crate::command_policy::CommandPolicyCapabilityUnsupportedError;

mod cancel_stale_question_wakes;
mod fail_queued_run_start;
mod queue_resume;
#[cfg(test)]
pub(super) mod queued;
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

/// Why `startNextQueuedRunOnce` failed. `ensureContextHandoff` fails unwrapped there, and
/// `failQueuedRunStart` gives that failure a code and a class of its own.
#[derive(Debug)]
pub(crate) enum QueuedRunStartError {
    Orchestrator(OrchestratorError),
    CapabilityUnsupported(CommandPolicyCapabilityUnsupportedError),
    /// What `Effect.orDie` ends, such as a failed read of the settings. The run stays queued, so
    /// `failQueuedRunStart` never gets one.
    Defect(WriteCause),
}

impl From<OrchestratorError> for QueuedRunStartError {
    fn from(error: OrchestratorError) -> Self {
        Self::Orchestrator(error)
    }
}

impl From<CommandPolicyCapabilityUnsupportedError> for QueuedRunStartError {
    fn from(error: CommandPolicyCapabilityUnsupportedError) -> Self {
        Self::CapabilityUnsupported(error)
    }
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
        let started = self.start_if_queued(thread_id, &options).await;
        self.catch_failed_start(thread_id, started, options.queued_run_id.as_deref())
            .await
    }

    /// The `Effect.catch` around `startNextQueuedRunOnce`.
    async fn catch_failed_start(
        &self,
        thread_id: &str,
        started: Result<bool, QueuedRunStartError>,
        queued_run_id: Option<&str>,
    ) -> Dispatched<bool> {
        match started {
            Ok(wake_left_unheld) => Ok(wake_left_unheld),
            Err(QueuedRunStartError::Defect(cause)) => {
                Err(projection_error(thread_id)(Defect(cause)))
            }
            // A function without a port is no failed run. This arm goes with `unported`.
            Err(QueuedRunStartError::Orchestrator(cause)) if is_unported(&cause) => Err(cause),
            Err(cause) => {
                self.fail_queued_run_start(thread_id, &cause, queued_run_id)
                    .await?;
                Ok(false)
            }
        }
    }

    async fn start_if_queued(
        &self,
        thread_id: &str,
        options: &StartNextQueuedRun,
    ) -> Result<bool, QueuedRunStartError> {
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

#[cfg(test)]
mod tests;
