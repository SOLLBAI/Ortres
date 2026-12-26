use crate::orchestrator::delegated_delivery::records::{
    completion_delivery_message, completion_delivery_run, is_handed_over, unobserved,
};
use crate::orchestrator::prelude::*;

/// `task` is the stored row, `updated_task` the one to write.
pub(crate) struct PlanDelegatedCompletionDelivery<'a> {
    pub parent_projection: &'a ThreadRecords,
    pub parent_run: Option<&'a Value>,
    pub task: &'a Value,
    pub updated_task: &'a Value,
    pub now: &'a str,
}

impl PlannedDelivery {
    /// Writes `task` alone.
    fn only(task: Value) -> Self {
        Self {
            task,
            parent_run: None,
            message: None,
            offer: false,
        }
    }
}

fn told(task: &Value, state: &str) -> Value {
    spread(task, json!({"completionDelivery": unobserved(state)}))
}

/// `delivery.taskIds` with `task` added once.
fn with_task(delivery: &Value, task: &Value) -> Vec<Value> {
    let mut task_ids = list(delivery, "taskIds").to_vec();
    if !task_ids.contains(&task["id"]) {
        task_ids.push(task["id"].clone());
    }
    task_ids
}

impl PlanDelegatedCompletionDelivery<'_> {
    /// Adds the task to the wake that the cohort holds.
    fn join(&self, parent_run: &Value, cohort: &Value, delivery: &Value) -> PlannedDelivery {
        let task_ids = with_task(delivery, self.task);
        let wake_run = completion_delivery_run(self.parent_projection, delivery);
        let is_queued = wake_run.is_some_and(|run| {
            text(run, "status") == Some("queued") && run["userMessageId"] == delivery["messageId"]
        });
        // The terminal-run listener reserves successor wakes; keep racing siblings pending to
        // avoid competing deliveries.
        if wake_run.is_some() && !is_queued {
            return PlannedDelivery::only(told(self.updated_task, "pending"));
        }
        let message = completion_delivery_message(self.parent_projection, delivery)
            .filter(|_| is_queued)
            .map(|message| self.retold(message, parent_run, delivery, &task_ids));
        let next_cohort = spread(
            cohort,
            json!({"delivery": spread(delivery, json!({"taskIds": task_ids}))}),
        );
        PlannedDelivery {
            task: told(self.updated_task, "claimed"),
            parent_run: Some(spread(
                parent_run,
                json!({"delegatedCompletion": next_cohort}),
            )),
            message,
            offer: !is_queued,
        }
    }

    /// The queued wake's `message` with the results of `task_ids`.
    fn retold(
        &self,
        message: &Value,
        parent_run: &Value,
        delivery: &Value,
        task_ids: &[Value],
    ) -> Value {
        let tasks = self.parent_projection.subagents.iter();
        let tasks: Vec<Value> = tasks
            .map(|task| {
                if task["id"] == self.updated_task["id"] {
                    self.updated_task.clone()
                } else {
                    task.clone()
                }
            })
            .collect();
        let ids: Vec<&str> = task_ids.iter().filter_map(Value::as_str).collect();
        spread(
            message,
            json!({
                "text": delegated_completion_wake_detail(&ids, &tasks),
                "delegatedCompletion": {
                    "parentRunId": parent_run["id"],
                    "generation": delivery["generation"],
                    "taskIds": task_ids,
                },
                "updatedAt": self.now,
            }),
        )
    }
}

impl Orchestrator {
    /// `planDelegatedCompletionDelivery`: how the parent hears of a task that ended.
    pub(crate) async fn plan_delegated_completion_delivery(
        &self,
        input: PlanDelegatedCompletionDelivery<'_>,
    ) -> Dispatched<PlannedDelivery> {
        let updated_task = input.updated_task;
        if is_handed_over(updated_task) {
            return Ok(PlannedDelivery::only(updated_task.clone()));
        }
        let thread = &input.parent_projection.thread;
        let cohort = input
            .parent_run
            .and_then(|run| run.get("delegatedCompletion"));
        let accepts_wakes = thread["archivedAt"].is_null()
            && thread["deletedAt"].is_null()
            && cohort.is_none_or(|cohort| text(cohort, "disposition") == Some("open"));
        let Some(parent_run) = input.parent_run.filter(|_| accepts_wakes) else {
            return Ok(PlannedDelivery::only(told(updated_task, "disposed")));
        };
        // settled_only relies on a blocking wait that ends with the spawning turn; later results
        // need another delivery path.
        let completion_wake = text(input.task, "completionWake").unwrap_or("settled_only");
        if completion_wake == "settled_only" && is_live_run(parent_run) {
            return Ok(PlannedDelivery::only(updated_task.clone()));
        }
        if let Some(cohort) = cohort.filter(|cohort| !cohort["delivery"].is_null()) {
            return Ok(input.join(parent_run, cohort, &cohort["delivery"]));
        }

        let generation = cohort.map_or(1, |cohort| number(cohort, "nextGeneration"));
        let next_cohort = json!({
            "disposition": "open",
            "nextGeneration": generation + 1,
            "delivery": {
                "generation": generation,
                "messageId": self
                    .next_wake_message_id(required(parent_run, "threadId"))
                    .await?,
                "taskIds": [input.task["id"]],
            },
        });
        Ok(PlannedDelivery {
            task: told(updated_task, "claimed"),
            parent_run: Some(spread(
                parent_run,
                json!({"delegatedCompletion": next_cohort}),
            )),
            message: None,
            offer: true,
        })
    }

    /// The id of the message that the next wake of the thread sends.
    pub(super) async fn next_wake_message_id(&self, thread_id: &str) -> Dispatched<String> {
        let messages = self
            .projection_store
            .get_message_count(thread_id)
            .await
            .map_err(map_delegated_completion_error)?;
        Ok(self.services.id_allocator.message(thread_id, messages + 1))
    }
}
