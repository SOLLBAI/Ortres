use crate::orchestrator::prelude::*;

/// Answers the parent run whose cohort this delivery belonged to.
pub(crate) struct AcceptDelegatedCompletionDelivery<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
    pub message_id: &'a str,
    pub now: &'a str,
}

impl Orchestrator {
    /// `acceptDelegatedCompletionDelivery`.
    pub(crate) async fn accept_delegated_completion_delivery(
        &self,
        input: AcceptDelegatedCompletionDelivery<'_>,
    ) -> Dispatched<Option<String>> {
        Err(unported(input.command, "acceptDelegatedCompletionDelivery"))
    }
}
