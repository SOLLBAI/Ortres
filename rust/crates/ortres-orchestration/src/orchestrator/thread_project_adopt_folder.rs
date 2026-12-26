use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchThreadProjectAdoptFolder`.
    pub(crate) async fn dispatch_thread_project_adopt_folder(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let _ = events;
        Err(unported(command, "dispatchThreadProjectAdoptFolder"))
    }
}
