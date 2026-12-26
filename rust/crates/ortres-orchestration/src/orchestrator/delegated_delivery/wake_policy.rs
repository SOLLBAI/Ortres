use crate::orchestrator::delegated_delivery::plan::PlanDelegatedCompletionDelivery;
use crate::orchestrator::delegated_delivery::records::{
    delegated_completion_plan_events, task_updated_event,
};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchDelegatedTaskWakePolicy`: after blocking waits time out, enable later completions
    /// to wake the parent. Runs under the parent's lock, which finalization shares, so that
    /// full-row writes are serialized. Answers the run whose row changes only
    /// in its `delegatedCompletion`.
    pub(crate) async fn dispatch_delegated_task_wake_policy(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched<Option<String>> {
        use ProjectionRecordField as Field;
        let parent_thread_id = required(command, "parentThreadId");
        let task_id = required(command, "taskId");
        let completion_wake = required(command, "completionWake");
        // Delivery planning reads only this task and the undelivered tasks of the queued delivery.
        let parent_projection = self
            .load_projection_for_command(
                command,
                &[
                    Field::Subagents,
                    Field::Runs,
                    Field::Messages,
                    Field::ProviderTurns,
                ],
                ProjectionRecordFilter {
                    omit_settled_subagents: Some(OmitSettledSubagents::Except(vec![
                        task_id.to_owned(),
                    ])),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let task = find(&parent_projection.subagents, Some(task_id))
            .filter(|task| text(task, "origin") == Some("app_owned"));
        let Some(task) = task else {
            return Err(dispatch_error(
                command,
                format!(
                    "Delegated task {task_id} is not an app-owned task of thread {parent_thread_id}."
                ),
            ));
        };
        if text(task, "completionWake") == Some(completion_wake) {
            return Err(dispatch_error(
                command,
                format!(
                    "Delegated task {task_id} already wakes the parent with completionWake {completion_wake}."
                ),
            ));
        }
        let now = self.now();
        let updated_task = spread(
            task,
            json!({"completionWake": completion_wake, "updatedAt": now}),
        );
        // Finalization already offered for ended parent runs; another offer would duplicate the
        // wake.
        let parent_run =
            find(&parent_projection.runs, text(task, "runId")).filter(|run| is_live_run(run));
        if completion_wake != "always"
            || !is_terminal_delegated_task_status(required(task, "status"))
            || parent_run.is_none()
        {
            let event = task_updated_event(parent_thread_id, &updated_task, &now);
            self.emit(events, command, event);
            return Ok(None);
        }
        let plan = self
            .plan_delegated_completion_delivery(PlanDelegatedCompletionDelivery {
                parent_projection: &parent_projection,
                parent_run,
                task: &updated_task,
                updated_task: &updated_task,
                now: &now,
            })
            .await?;
        let event = task_updated_event(parent_thread_id, &plan.task, &now);
        self.emit(events, command, event);
        let thread_provider_instance_id = required(&parent_projection.thread, "providerInstanceId");
        for event in delegated_completion_plan_events(
            parent_thread_id,
            &plan,
            thread_provider_instance_id,
            &now,
        ) {
            self.emit(events, command, event);
        }
        Ok(plan.parent_run.map(|run| required(&run, "id").to_owned()))
    }
}
