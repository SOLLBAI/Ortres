use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `isStaleQuestionWake`: the question that `notification` tells about was answered, or its
    /// task ended.
    pub(crate) async fn is_stale_question_wake(
        &self,
        projection: &ThreadRecords,
        message_id: &str,
        notification: Option<&Value>,
    ) -> Dispatched<bool> {
        let Some(notification) = notification.filter(|notification| {
            text(&notification["source"], "kind") == Some("delegated_task")
                && text(notification, "outcome") == Some("updated")
        }) else {
            return Ok(false);
        };
        let task_ids = list(&notification["source"], "taskIds");
        let thread_id = required(&projection.thread, "id");
        let loaded = projection
            .subagents
            .iter()
            .find(|candidate| task_ids.contains(&candidate["id"]));
        let task = match loaded {
            Some(task) => Some(task.clone()),
            // Command projections omit settled tasks whose result was already handed over.
            None => {
                let records = self
                    .projection_store
                    .get_thread_records(
                        thread_id,
                        &[ProjectionRecordField::Subagents],
                        ProjectionRecordFilter {
                            subagent_ids: Some(
                                task_ids
                                    .iter()
                                    .filter_map(|id| id.as_str().map(str::to_owned))
                                    .collect(),
                            ),
                            ..ProjectionRecordFilter::default()
                        },
                    )
                    .await
                    .map_err(projection_error(thread_id))?;
                records.subagents.into_iter().next()
            }
        };
        // An unknown task gives no evidence the question is obsolete.
        let Some(task) = task else {
            return Ok(false);
        };
        let Some(child_thread_id) = text(&task, "childThreadId") else {
            return Ok(true);
        };
        if matches!(
            text(&task, "status"),
            Some("completed" | "failed" | "cancelled" | "interrupted")
        ) {
            return Ok(true);
        }
        let child = self
            .projection_store
            .get_thread_records(
                child_thread_id,
                &[ProjectionRecordField::RuntimeRequests],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(child_thread_id))?;
        Ok(!child.runtime_requests.iter().any(|request| {
            text(request, "kind") == Some("user_input")
                && text(request, "status") == Some("pending")
                && message_id
                    == format!(
                        "message:delegated-task-question:{thread_id}:{}",
                        required(request, "id")
                    )
        }))
    }

    /// `cancelStaleQuestionWakes`: whether it cancelled any.
    pub(super) async fn cancel_stale_question_wakes(
        &self,
        projection: &ThreadRecords,
    ) -> Dispatched<bool> {
        let thread_id = required(&projection.thread, "id");
        let mut events = Events::new();
        for run in &projection.runs {
            if text(run, "status") != Some("queued") {
                continue;
            }
            let Some(message) = find(&projection.messages, text(run, "userMessageId")) else {
                continue;
            };
            let run_id = required(run, "id");
            let stale = self
                .is_stale_question_wake(
                    projection,
                    required(message, "id"),
                    message.get("notification"),
                )
                .await;
            match stale {
                Ok(true) => self.emit_queued_run_cancellation(
                    &json!({
                        "type": "queued-run.cancel",
                        "commandId": format!("command:system:stale-question:{run_id}"),
                        "threadId": thread_id,
                        "runId": run_id,
                    }),
                    &mut events,
                    projection,
                    run,
                    &self.now(),
                ),
                Ok(false) => {}
                // A child thread read must not fail the parent's unrelated next queued run.
                Err(cause @ OrchestratorError::Projection { .. }) => {
                    tracing::warn!(run_id, %cause, "Failed to check a queued task question wake");
                }
                Err(cause) => return Err(cause),
            }
        }
        if events.is_empty() {
            return Ok(false);
        }
        self.write_system_events(events, Vec::new())
            .await
            .map_err(projection_error(thread_id))?;
        Ok(true)
    }
}
