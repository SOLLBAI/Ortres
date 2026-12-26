use crate::orchestrator::prelude::*;

/// What `readDelegatedCompletionPlanRecords` answers.
#[derive(Debug, Clone, Default)]
pub(crate) struct DelegatedCompletionPlanRecords {
    /// `thread`, `runs`, `messages` and `subagents`.
    pub parent_projection: ThreadRecords,
    pub parent_run: Option<Value>,
}

/// `completionDeliveryRun`: the run of a cohort's wake.
pub(crate) fn completion_delivery_run<'a>(
    projection: &'a ThreadRecords,
    delivery: &Value,
) -> Option<&'a Value> {
    let message = completion_delivery_message(projection, delivery)?;
    find(&projection.runs, text(message, "runId"))
}

/// `completionDeliveryMessage`. `delivery` is `null` for a cohort without a wake.
pub(crate) fn completion_delivery_message<'a>(
    projection: &'a ThreadRecords,
    delivery: &Value,
) -> Option<&'a Value> {
    find(&projection.messages, text(delivery, "messageId"))
}

/// `isUnobservedAcknowledgement`.
pub(crate) fn is_unobserved_acknowledgement(command: &Value) -> bool {
    command_type(command) == "delegated_task.completion-delivery.acknowledge"
        && command["observedByRunId"].is_null()
}

/// `delegatedCompletionPlanEvents`: the parent run and wake message of a
/// `planDelegatedCompletionDelivery` result, as events without an `id`.
pub(crate) fn delegated_completion_plan_events(
    thread_id: &str,
    plan: &PlannedDelivery,
    thread_provider_instance_id: &str,
    occurred_at: &str,
) -> Vec<Value> {
    let mut events = Vec::new();
    if let Some(run) = &plan.parent_run {
        let mut event = json!({
            "type": "run.updated",
            "threadId": thread_id,
            "runId": run["id"],
        });
        if !run["rootNodeId"].is_null() {
            event["nodeId"] = run["rootNodeId"].clone();
        }
        events.push(spread(
            &event,
            json!({
                "providerInstanceId": run["providerInstanceId"],
                "occurredAt": occurred_at,
                "payload": run,
            }),
        ));
    }
    if let Some(message) = &plan.message {
        let mut event = json!({"type": "message.updated", "threadId": thread_id});
        for field in ["runId", "nodeId"] {
            if !message[field].is_null() {
                event[field] = message[field].clone();
            }
        }
        let provider_instance_id = plan
            .parent_run
            .as_ref()
            .map_or(thread_provider_instance_id, |run| {
                required(run, "providerInstanceId")
            });
        events.push(spread(
            &event,
            json!({
                "providerInstanceId": provider_instance_id,
                "occurredAt": occurred_at,
                "payload": message,
            }),
        ));
    }
    events
}

impl Orchestrator {
    /// `readDelegatedCompletionPlanRecords`: what [`PlanDelegatedCompletionDelivery`] reads of the
    /// parent for one task.
    pub(crate) async fn read_delegated_completion_plan_records(
        &self,
        parent_thread_id: &str,
        task: &Value,
    ) -> Dispatched<DelegatedCompletionPlanRecords> {
        use ProjectionRecordField as Field;
        let read = |fields: &'static [Field], filter| async move {
            self.projection_store
                .get_thread_records(parent_thread_id, fields, filter)
                .await
                .map_err(projection_error(parent_thread_id))
        };
        let parent = read(
            &[Field::Runs],
            ProjectionRecordFilter {
                run_ids: Some(text(task, "runId").map(str::to_owned).into_iter().collect()),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?;
        let mut parent_projection = ThreadRecords {
            thread: parent.thread,
            ..ThreadRecords::default()
        };
        let parent_run = parent.runs.into_iter().next();
        let delivery = parent_run
            .as_ref()
            .map(|run| run["delegatedCompletion"]["delivery"].clone())
            .unwrap_or_default();
        if delivery.is_null() {
            return Ok(DelegatedCompletionPlanRecords {
                parent_projection,
                parent_run,
            });
        }
        parent_projection.messages = read(
            &[Field::Messages],
            ProjectionRecordFilter {
                message_ids: strings(&[required(&delivery, "messageId")]),
                message_roles: strings(&["user"]),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?
        .messages;
        let delivery_run_id = parent_projection
            .messages
            .first()
            .and_then(|message| text(message, "runId"));
        let task_ids = list(&delivery, "taskIds")
            .iter()
            .filter_map(Value::as_str)
            .chain([required(task, "id")]);
        let records = read(
            &[Field::Runs, Field::Subagents],
            ProjectionRecordFilter {
                run_ids: Some(delivery_run_id.map(str::to_owned).into_iter().collect()),
                subagent_ids: Some(task_ids.map(str::to_owned).collect()),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?;
        parent_projection.runs = records.runs;
        parent_projection.subagents = records.subagents;
        Ok(DelegatedCompletionPlanRecords {
            parent_projection,
            parent_run,
        })
    }
}
