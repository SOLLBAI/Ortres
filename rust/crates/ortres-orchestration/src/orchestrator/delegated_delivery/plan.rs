use crate::orchestrator::prelude::*;

/// `task` is the stored row, `updated_task` the one to write.
pub(crate) struct PlanDelegatedCompletionDelivery<'a> {
    pub parent_projection: &'a ThreadRecords,
    pub parent_run: Option<&'a Value>,
    pub task: &'a Value,
    pub updated_task: &'a Value,
    pub now: &'a str,
}

impl Orchestrator {
    /// `planDelegatedCompletionDelivery`.
    pub(crate) async fn plan_delegated_completion_delivery(
        &self,
        input: PlanDelegatedCompletionDelivery<'_>,
    ) -> Dispatched<PlannedDelivery> {
        let _ = input;
        Err(unported_system("planDelegatedCompletionDelivery"))
    }
}
