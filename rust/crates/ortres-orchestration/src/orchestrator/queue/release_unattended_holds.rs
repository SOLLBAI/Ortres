use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `releaseUnattendedHolds`.
    pub(crate) async fn release_unattended_holds(
        &self,
        thread_id: &str,
        completed_run_id: &str,
    ) -> Dispatched {
        let held = self
            .projection_store
            .get_held_queued_runs(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        if held.is_empty() {
            return Ok(());
        }
        self.release_held_runs(thread_id, completed_run_id, held)
            .await
    }

    /// The rest of `releaseUnattendedHolds`, from `held` on.
    async fn release_held_runs(
        &self,
        thread_id: &str,
        completed_run_id: &str,
        held: Vec<Value>,
    ) -> Dispatched {
        let _ = (thread_id, completed_run_id, held);
        Err(unported_system("releaseUnattendedHolds"))
    }
}
