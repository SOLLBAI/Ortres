use std::collections::HashMap;

use crate::orchestrator::delegated_delivery::records::{
    run_updated_event, task_updated_event, unobserved,
};
use crate::orchestrator::prelude::*;
use crate::restart_background_note::{
    DelegatedCompletionMessageRef, ErrorTurnItemRef, delegated_delivery_start_retry,
};

fn error_turn_item(item: &Value) -> ErrorTurnItemRef {
    ErrorTurnItemRef {
        id: required(item, "id").to_owned(),
        run_id: text(item, "runId").map(str::to_owned),
        node_id: text(item, "nodeId").map(str::to_owned),
        status: required(item, "status").to_owned(),
        ordinal: number(item, "ordinal"),
        updated_at: required(item, "updatedAt").to_owned(),
        failure_class: text(&item["failure"], "class").map(str::to_owned),
    }
}

impl Orchestrator {
    /// `finalizeDelegatedCompletionDelivery`. Ordinary turns do not own a delegated delivery, so
    /// this reads just their input first.
    pub(crate) async fn finalize_delegated_completion_delivery(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Dispatched {
        let message = self
            .projection_store
            .get_run_message(thread_id, run_id)
            .await
            .map_err(projection_error(thread_id))?;
        match message {
            Some(message) if message.get("delegatedCompletion").is_some() => {
                self.finalize_delivery(thread_id, run_id, &message).await
            }
            _ => Ok(()),
        }
    }

    /// The rest of `finalizeDelegatedCompletionDelivery`; `message` has a `delegatedCompletion`.
    /// The results that the ended run carried are delivered, and what a cancelled one carried or
    /// came in meanwhile goes into the next wake.
    async fn finalize_delivery(
        &self,
        thread_id: &str,
        run_id: &str,
        message: &Value,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let parent_run_id = required(&message["delegatedCompletion"], "parentRunId");
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[Field::Runs, Field::Messages, Field::Subagents],
                ProjectionRecordFilter {
                    run_ids: strings(&[run_id, parent_run_id]),
                    message_ids: strings(&[required(message, "id")]),
                    subagent_run_ids: strings(&[parent_run_id]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        let Some(delivery_run) = find(&projection.runs, Some(run_id)) else {
            return Ok(());
        };
        let ownership = find(&projection.messages, text(delivery_run, "userMessageId"))
            .and_then(|message| message.get("delegatedCompletion"));
        let Some(ownership) = ownership else {
            return Ok(());
        };
        let Some(parent_run) = find(&projection.runs, text(ownership, "parentRunId")) else {
            return Ok(());
        };
        let cohort = &parent_run["delegatedCompletion"];
        let delivery = &cohort["delivery"];
        if delivery.is_null()
            || delivery["messageId"] != delivery_run["userMessageId"]
            || delivery["generation"] != ownership["generation"]
        {
            return Ok(());
        }

        let parent_run_id = required(parent_run, "id");
        let retry_plan = if matches!(text(delivery_run, "status"), Some("failed" | "interrupted"))
            && text(cohort, "disposition") == Some("open")
            && projection.thread["archivedAt"].is_null()
            && projection.thread["deletedAt"].is_null()
            && !self
                .projection_store
                .has_run_interrupt_request(thread_id, run_id)
                .await
                .map_err(projection_error(thread_id))?
        {
            let retry_projection = self
                .projection_store
                .get_thread_records(
                    thread_id,
                    &[
                        Field::Runs,
                        Field::Messages,
                        Field::ProviderTurns,
                        Field::TurnItems,
                    ],
                    ProjectionRecordFilter {
                        turn_item_types: strings(&["error"]),
                        turn_item_run_ids: Some(vec![Some(run_id.to_owned())]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await
                .map_err(projection_error(thread_id))?;
            let runs = retry_projection
                .runs
                .iter()
                .map(restart_background_note_run)
                .collect::<Result<Vec<_>, _>>()?;
            let provider_turns: Vec<_> = retry_projection
                .provider_turns
                .iter()
                .map(provider_turn_state)
                .collect();
            let turn_items: Vec<_> = retry_projection
                .turn_items
                .iter()
                .map(error_turn_item)
                .collect();
            let messages: Vec<DelegatedCompletionMessageRef> = retry_projection
                .messages
                .iter()
                .filter_map(|message| {
                    let completion = &message["delegatedCompletion"];
                    if completion.is_null() {
                        return None;
                    }
                    Some(DelegatedCompletionMessageRef {
                        id: required(message, "id").to_owned(),
                        parent_run_id: required(completion, "parentRunId").to_owned(),
                        task_ids: list(completion, "taskIds")
                            .into_iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect(),
                    })
                })
                .collect();
            let delivery_task_ids: Vec<String> = list(delivery, "taskIds")
                .into_iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            delegated_delivery_start_retry(
                &restart_background_note_run(delivery_run)?,
                parent_run_id,
                &delivery_task_ids,
                &messages,
                &runs,
                &provider_turns,
                &turn_items,
            )
        } else {
            None
        };
        let now = self.now();
        let tasks = || {
            projection.subagents.iter().filter(|task| {
                text(task, "origin") == Some("app_owned")
                    && text(task, "runId") == Some(parent_run_id)
            })
        };
        let state_of = |task: &Value| {
            text(&task["completionDelivery"], "state")
                .unwrap_or_default()
                .to_owned()
        };
        let carried = if text(delivery_run, "status") == Some("cancelled") {
            "pending"
        } else {
            "delivered"
        };
        let told = list(delivery, "taskIds");
        let mut reopened_for_retry = false;
        let mut next_states: HashMap<&str, &str> = tasks()
            .filter(|task| told.contains(&task["id"]) && state_of(task) == "claimed")
            .map(|task| {
                let retry_task = retry_plan
                    .as_ref()
                    .is_some_and(|plan| plan.retry_task_ids.contains(required(task, "id")));
                if retry_task {
                    reopened_for_retry = true;
                }
                (
                    required(task, "id"),
                    if retry_task { "pending" } else { carried },
                )
            })
            .collect();
        let pending_task_ids: Vec<&str> = tasks()
            .filter(|task| {
                is_terminal_delegated_task_status(required(task, "status"))
                    && (state_of(task) == "pending"
                        || next_states.get(required(task, "id")) == Some(&"pending"))
            })
            .map(|task| required(task, "id"))
            .collect();
        let reserves_follow_up = text(cohort, "disposition") == Some("open")
            && projection.thread["archivedAt"].is_null()
            && projection.thread["deletedAt"].is_null()
            && !pending_task_ids.is_empty();
        let generation = number(cohort, "nextGeneration");
        let next_delivery = if reserves_follow_up {
            for task_id in &pending_task_ids {
                next_states.insert(task_id, "claimed");
            }
            json!({
                "generation": generation,
                "messageId": self.next_wake_message_id(thread_id).await?,
                "taskIds": pending_task_ids,
            })
        } else {
            Value::Null
        };
        let next_cohort = json!({
            "nextGeneration": generation + i64::from(reserves_follow_up),
            "delivery": next_delivery,
        });
        let updated_parent_run = spread(
            parent_run,
            json!({"delegatedCompletion": spread(cohort, next_cohort)}),
        );
        let mut events: Vec<Value> = projection
            .subagents
            .iter()
            .filter_map(|task| {
                let state = next_states.get(required(task, "id"))?;
                let updated = json!({"completionDelivery": unobserved(state), "updatedAt": now});
                Some(task_updated_event(thread_id, &spread(task, updated), &now))
            })
            .collect();
        events.push(run_updated_event(thread_id, &updated_parent_run, &now));
        self.write_system_events(events, Vec::new())
            .await
            .map_err(projection_error(thread_id))?;
        if reserves_follow_up {
            let retry_delay_ms = if reopened_for_retry {
                retry_plan.as_ref().map(|plan| plan.delay_ms)
            } else {
                None
            };
            self.offer_delegated_completion_delivery(thread_id, parent_run_id, retry_delay_ms)
                .await?;
        }
        Ok(())
    }
}
