use crate::orchestrator::prelude::*;

/// `command` is a `message.dispatch` or a `queued-message.promote-to-steer`. The message fields come
/// from it or from the queued message.
pub(crate) struct SteerIntoRun<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub effects: &'a mut Effects,
    pub projection: &'a ThreadRecords,
    pub model_selection: &'a Value,
    pub target_run_id: &'a str,
    pub message_id: &'a str,
    pub text: &'a str,
    pub attachments: &'a [Value],
    pub context: Option<&'a Value>,
    pub created_by: &'a str,
    pub creation_source: &'a str,
    pub scheduled_task_id: Option<&'a str>,
    pub sender_thread_id: Option<&'a str>,
    pub linked_sender: Option<&'a Value>,
    pub idle_compaction: Option<&'a Value>,
    pub delegated_completion: Option<&'a Value>,
    pub notification: Option<&'a Value>,
    pub force_restart: bool,
}

impl Orchestrator {
    /// `dispatchSteerIntoRun`.
    pub(crate) fn dispatch_steer_into_run<'a>(
        &'a self,
        input: SteerIntoRun<'a>,
    ) -> BoxFuture<'a, Dispatched> {
        Box::pin(async move { Err(unported(input.command, "dispatchSteerIntoRun")) })
    }
}
