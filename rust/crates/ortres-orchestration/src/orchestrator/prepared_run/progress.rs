use super::awaited_preparation;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchPreparedRunProgress`.
    pub(crate) async fn dispatch_prepared_run_progress(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let projection = self
            .load_prepared_run(command, &["command_execution"])
            .await?;
        let state = awaited_preparation(command, &projection)?;
        let now = self.now();
        let title = if text(command, "phase") == Some("worktree") {
            "Preparing worktree"
        } else {
            "Starting setup script"
        };
        let item = spread(
            state.preparation_item,
            json!({"title": title, "updatedAt": now}),
        );
        self.emit(
            events,
            command,
            state.event(command, "turn-item.updated", &now, item),
        );
        Ok(())
    }
}
