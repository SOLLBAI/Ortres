use ortres_shared::composer_trigger::is_slash_command;
use ortres_shared::js_text::js_trim;

use super::queued_run_reorder::is_automatic_delivery;
use crate::guest_share_decider::without_guest_attribution;
use crate::orchestrator::prelude::*;

fn without(record: &Value, key: &str) -> Value {
    let mut record = record.clone();
    if let Some(record) = record.as_object_mut() {
        record.shift_remove(key);
    }
    record
}

fn attachment_ids(attachments: &[Value]) -> Vec<&str> {
    attachments
        .iter()
        .filter_map(|row| text(row, "id"))
        .collect()
}

impl Orchestrator {
    /// `dispatchQueuedRunEdit`.
    pub(crate) async fn dispatch_queued_run_edit(
        &self,
        command: &Value,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let run_id = required(command, "runId");
        let edited_text = required(command, "text");
        if js_trim(edited_text).is_empty() {
            return Err(dispatch_error(
                command,
                format!("Queued run {run_id} cannot be edited to an empty message."),
            ));
        }
        let projection = self
            .load_projection_for_command(
                command,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::Messages,
                    ProjectionRecordField::TurnItems,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["user_message"]),
                    turn_item_run_ids: Some(vec![Some(run_id.to_owned())]),
                    message_roles: strings(&["user"]),
                    message_run_ids: Some(vec![run_id.to_owned()]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let queued_run = find(&projection.runs, Some(run_id))
            .filter(|run| text(run, "status") == Some("queued"));
        let Some(queued_run) = queued_run else {
            return Err(dispatch_error(
                command,
                format!("Run {run_id} is not queued."),
            ));
        };
        let queued_message = find(&projection.messages, text(queued_run, "userMessageId"));
        let Some(queued_message) = queued_message else {
            return Err(dispatch_error(
                command,
                format!("Queued run {run_id} has no user message."),
            ));
        };
        if is_automatic_delivery(queued_message) {
            return Err(dispatch_error(
                command,
                "Automatic completion deliveries cannot be edited.",
            ));
        }
        // The agent text and the shown text of a guest message must stay the guest's words.
        if queued_message["context"].get("guest").is_some() {
            return Err(dispatch_error(
                command,
                "A guest's message cannot be edited. Cancel it instead.",
            ));
        }
        let picked_selection = command.get("modelSelection");
        let model_selection =
            picked_selection.unwrap_or_else(|| queued_run_model_selection(&projection, queued_run));
        let edited_attachments = command.get("attachments");
        let attachments = edited_attachments.unwrap_or(&queued_message["attachments"]);
        let edited = json!({"text": edited_text, "attachments": attachments});
        self.ensure_goal_command_supported(
            command,
            &edited,
            required(model_selection, "instanceId"),
        )
        .await?;
        let edit_problem = queued_run.get("outputSchema").and_then(|schema| {
            let schemas = &self.services.output_schemas;
            output_request_problem(schema, &edited, |schema| schemas.compile(schema))
        });
        if let Some(edit_problem) = edit_problem {
            return Err(dispatch_error(command, edit_problem));
        }

        let now = self.now();
        let root_node_id = optional("nodeId", text(queued_run, "rootNodeId"));
        let event = |event_type: &str, provider_instance_id: &Value, payload: Value| {
            let event = json!({
                "type": event_type,
                "threadId": required(command, "threadId"),
                "runId": run_id,
                "providerInstanceId": provider_instance_id,
                "occurredAt": now,
                "payload": payload,
            });
            spread(&event, root_node_id.clone())
        };
        let mut updated_run = picked_selection.map(|model_selection| {
            let instance_id = &model_selection["instanceId"];
            spread(
                queued_run,
                json!({"modelSelection": model_selection, "providerInstanceId": instance_id}),
            )
        });
        // A parked steer joins a turn: a command needs its own, and only a caller allowed any turn
        // may rewrite what is delivered into one.
        let is_command = list(&edited, "attachments").is_empty() && is_slash_command(edited_text);
        if queued_run.get("steerWhenReadyRunId").is_some()
            && (is_command || self.limit_forbids_parked_steer())
        {
            let parked = updated_run.as_ref().unwrap_or(queued_run);
            updated_run = Some(without(parked, "steerWhenReadyRunId"));
        }
        if let Some(updated_run) = updated_run {
            let provider_instance_id = updated_run["providerInstanceId"].clone();
            let run_event = event("run.updated", &provider_instance_id, updated_run);
            self.emit(events, command, run_event);
        }
        let mut edit = json!({"text": edited_text, "updatedAt": now});
        for key in ["attachments", "context"] {
            edit = spread(&edit, optional(key, command.get(key).cloned()));
        }
        // A message that picked its model no longer follows the thread's.
        let message = match picked_selection {
            None => queued_message.clone(),
            Some(_) => without(queued_message, "followsThreadSelection"),
        };
        let provider_instance_id = &queued_run["providerInstanceId"];
        let message = without_guest_attribution(&spread(&message, edit.clone()));
        let message_event = event("message.updated", provider_instance_id, message);
        self.emit(events, command, message_event);
        let queued_turn_item = projection.turn_items.iter().find(|item| {
            text(item, "type") == Some("user_message") && item["messageId"] == queued_message["id"]
        });
        if let Some(item) = queued_turn_item {
            let item = without_guest_attribution(&spread(item, edit));
            let item_event = event("turn-item.updated", provider_instance_id, item);
            self.emit(events, command, item_event);
        }
        // Thread deletion only cleans files the thread still references.
        let kept_attachment_ids = attachment_ids(list(&edited, "attachments"));
        let dropped_attachment_ids: Vec<String> =
            attachment_ids(list(queued_message, "attachments"))
                .into_iter()
                .filter(|id| !kept_attachment_ids.contains(id))
                .map(str::to_owned)
                .collect();
        if !dropped_attachment_ids.is_empty() {
            effects.push(PendingOrchestrationEffectV2 {
                id: format!("effect:{}:attachment.cleanup", command_id(command)),
                command_id: command_id(command).to_owned(),
                thread_id: required(command, "threadId").to_owned(),
                request: OrchestrationEffectRequestV2::AttachmentCleanup {
                    attachment_ids: dropped_attachment_ids,
                    skip_referenced: Some(true),
                },
                available_at: None,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests;
