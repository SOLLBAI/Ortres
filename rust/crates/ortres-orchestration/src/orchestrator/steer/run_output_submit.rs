use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `dispatchRunOutputSubmit`.
    pub(crate) async fn dispatch_run_output_submit(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let run_id = required(command, "runId");
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(map_dispatch_error(command))?;
        let run = find(&projection.runs, Some(run_id));
        let Some(run) = run.filter(|run| run.get("outputSchema").is_some()) else {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} was not asked for a result."),
            ));
        };
        // The service picks the active run, but the run can end before this command is its turn. A
        // turn that completed without its result still owes it, and a later turn may give it.
        let status = required(run, "status");
        let owes = status == "completed" && run.get("output").is_none();
        if !is_active_run(run) && !owes {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} is {status} and takes no result."),
            ));
        }
        // A stopped run stays active until its provider settles; what it submits then is not kept.
        if self.stop_reached_run(command, thread_id, run_id).await? {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} was stopped and takes no result."),
            ));
        }
        let now = self.now();
        let event = json!({
            "type": "run.output-submitted",
            "threadId": thread_id,
            "runId": run_id,
            "providerInstanceId": run["providerInstanceId"],
            "occurredAt": now,
            "payload": {
                "runId": run_id,
                "output": {"value": command["value"], "submittedAt": now},
            },
        });
        let node_id = optional("nodeId", text(run, "rootNodeId"));
        self.emit(events, command, spread(&event, node_id));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
