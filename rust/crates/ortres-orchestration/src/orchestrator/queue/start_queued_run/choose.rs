use crate::orchestrator::prelude::*;
use crate::orchestrator::queue::StartNextQueuedRun;

/// The queued run whose turn it is, and the thread as it is once the queue is cleaned up.
pub(super) struct ChosenRun {
    pub projection: ThreadRecords,
    /// With the model it starts on.
    pub run: Value,
}

impl Orchestrator {
    /// Cancels the wakes about pull requests that moved on, and answers the run that is next.
    pub(super) async fn choose_queued_run(
        &self,
        mut projection: ThreadRecords,
        options: &StartNextQueuedRun,
    ) -> Dispatched<Option<ChosenRun>> {
        let thread_id = required(&projection.thread, "id").to_owned();
        let hosts = self.services.change_request_hosts.as_ref();
        let mut next = match options.queued_run_id.as_deref() {
            None => next_queued_run(&projection)?.cloned(),
            Some(id) => find(&projection.runs, Some(id))
                .filter(|run| text(run, "status") == Some("queued"))
                .cloned(),
        };
        while let Some(run) = &next
            && is_stale_pull_request_watch_wake(hosts, &projection, run)
        {
            let events = queued_run_cancellation_events(&projection, run, &self.now());
            self.write_system_events(events, Vec::new())
                .await
                .map_err(projection_error(&thread_id))?;
            projection = self.read_command_projection(&thread_id, None).await?;
            next = next_queued_run(&projection)?.cloned();
        }
        let Some(mut run) = next else {
            return Ok(None);
        };
        // A wake that outlived some of its pull requests tells only the current ones.
        if let Some(wake) = current_pull_request_watch_wake(hosts, &projection, &run) {
            let now = self.now();
            let mut event = json!({
                "type": "message.updated",
                "threadId": thread_id,
                "runId": run["id"],
                "providerInstanceId": run["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(&wake, json!({"updatedAt": now})),
            });
            if !run["rootNodeId"].is_null() {
                event["nodeId"] = run["rootNodeId"].clone();
            }
            self.write_system_events(vec![event], Vec::new())
                .await
                .map_err(projection_error(&thread_id))?;
            projection = self.read_command_projection(&thread_id, None).await?;
            let Some(reread) = find(&projection.runs, text(&run, "id")) else {
                return Ok(None);
            };
            run = reread.clone();
        }
        let model_selection = queued_run_model_selection(&projection, &run).clone();
        run = spread(
            &run,
            json!({
                "providerInstanceId": model_selection["instanceId"],
                "modelSelection": model_selection,
            }),
        );
        Ok(Some(ChosenRun { projection, run }))
    }
}
