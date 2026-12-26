use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `releaseFinishedDelegateSessions`: a finished delegate otherwise keeps its provider process
    /// until the idle timeout. Callers hold the parent lock; the child lock orders this after any
    /// follow-up that started a run meanwhile. A failure is only logged.
    pub(crate) async fn release_finished_delegate_sessions(
        &self,
        child_thread_id: &str,
        result_run_id: &str,
        task_id: &str,
    ) -> Dispatched {
        let release = self.detach_finished_sessions(child_thread_id, result_run_id, task_id);
        if let Err(cause) = self.with_thread_lock(child_thread_id, release).await {
            tracing::warn!(%cause, "Failed to release a finished delegate's provider session");
        }
        Ok(())
    }

    async fn detach_finished_sessions(
        &self,
        child_thread_id: &str,
        result_run_id: &str,
        task_id: &str,
    ) -> Dispatched {
        let child = self
            .read_delegated_child_controls(child_thread_id, &[task_id.to_owned()])
            .await?;
        // Unawaited background tasks still allow a result but die with the process; the idle timer
        // keeps their process pinned.
        let mut provider_threads = child.controls.records.provider_threads.iter();
        if text(&child.progress, "state") != Some("result_available")
            || provider_threads.any(|thread| !list(thread, "pendingBackgroundTasks").is_empty())
        {
            return Ok(());
        }
        let sessions = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[ProjectionRecordField::ProviderSessions],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(child_thread_id))?
            .provider_sessions;
        for session in &sessions {
            // Shared processes unload their threads themselves; only a per-thread process lingers.
            if matches!(text(session, "status"), Some("stopped" | "error"))
                || session["capabilities"]["sessions"]["supportsMultipleProviderThreadsPerSession"]
                    == true
            {
                continue;
            }
            let session_id = required(session, "id");
            let detach = json!({
                "type": "provider-session.detach",
                "commandId": format!(
                    "command:system:delegated-task-release:{result_run_id}:{session_id}"
                ),
                "threadId": child_thread_id,
                "providerSessionId": session_id,
                "reason": "Delegated task finished.",
            });
            self.dispatch_with_receipt_effect(&detach, &[], None)
                .await?;
        }
        Ok(())
    }
}
