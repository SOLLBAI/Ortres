use ortres_provider::server_notification::notification_turn_item;
use ortres_shared::composer_trigger::is_slash_command;
use ortres_shared::js_text::js_trim;

use crate::command_policy::SteeringExecutionPolicyV2;
use crate::command_policy::ensure_queued_messages::decide_steering_execution;
use crate::orchestrator::mode_limit::turn_started_modes;
use crate::orchestrator::prelude::*;

mod restart;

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

/// The running turn that the message joins or replaces.
struct SteeredTurn<'a> {
    run: &'a Value,
    root_node_id: &'a str,
    provider_thread: &'a Value,
    provider_session_id: &'a str,
    provider_turn: &'a Value,
    /// `session.providerSession`.
    provider_session: Value,
    now: String,
}

impl SteeredTurn<'_> {
    fn run_id(&self) -> &str {
        required(self.run, "id")
    }

    /// Of the run, which may not be the one of the new selection.
    fn instance_id(&self) -> &str {
        required(self.run, "providerInstanceId")
    }
}

/// How the message's model selection differs from the one the turn runs on.
struct SelectionChange {
    changed: bool,
    instance_changed: bool,
    /// The `type` of `selectionTransition`.
    transition: Option<String>,
}

impl SelectionChange {
    /// A selection the provider applies on its next turn joins the running turn as a steer and
    /// waits for the next turn. Restarting the turn for it would end the turn's native subagents,
    /// which a steer must never do.
    fn must_apply_now(&self) -> bool {
        self.changed && (self.instance_changed || !self.transition_is("apply_on_next_turn"))
    }

    fn transition_is(&self, transition: &str) -> bool {
        self.transition.as_deref() == Some(transition)
    }
}

/// Where a steering message lands in its run.
struct SteeringMessage<'a> {
    node_id: &'a str,
    provider_turn_id: Option<&'a str>,
    provider_thread_id: &'a str,
    provider_instance_id: &'a str,
    /// The fields of [`model_switch_since`].
    model_switch: Value,
    ordinal: Option<i64>,
}

impl Orchestrator {
    /// `dispatchSteerIntoRun`.
    pub(crate) fn dispatch_steer_into_run<'a>(
        &'a self,
        mut input: SteerIntoRun<'a>,
    ) -> BoxFuture<'a, Dispatched> {
        Box::pin(async move {
            let turn = self.steered_turn(&input).await?;
            let change = self.selection_change(&input, &turn).await?;
            let capabilities = &turn.provider_session["capabilities"];
            let attachments_need_restart = !input.attachments.is_empty()
                && capabilities["turns"]["activeSteeringAcceptsAttachments"] == false;
            let policy = decide_steering_execution(
                command_id(input.command),
                thread_id(input.command),
                turn.instance_id(),
                &policy_capabilities(capabilities),
                input.force_restart || change.must_apply_now() || attachments_need_restart,
            )
            .map_err(map_dispatch_error(input.command))?;
            match policy {
                SteeringExecutionPolicyV2::ActiveSteering => {
                    self.steer_running_turn(&mut input, &turn).await
                }
                SteeringExecutionPolicyV2::InterruptRestart => {
                    self.restart_running_turn(&mut input, &turn, &change).await
                }
            }
        })
    }

    /// The turn that `targetRunId` works on, or why it takes no message.
    async fn steered_turn<'a>(&self, input: &SteerIntoRun<'a>) -> Dispatched<SteeredTurn<'a>> {
        let (command, projection) = (input.command, input.projection);
        let refuse = |cause: String| Err(dispatch_error(command, cause));
        let Some(run) = find(&projection.runs, Some(input.target_run_id)) else {
            return refuse(format!("Target run {} was not found.", input.target_run_id));
        };
        let message = json!({"text": input.text, "attachments": input.attachments});
        self.ensure_steering_message(command, &message)?;
        // An explicit restart already gives up the turn, so only steering holds commands back.
        if !input.force_restart && input.attachments.is_empty() && is_slash_command(input.text) {
            return refuse(
                "Commands must run as a separate turn. Queue it or wait for the active turn to finish."
                    .to_owned(),
            );
        }
        if let Some(target_message) = find(&projection.messages, text(run, "userMessageId"))
            && is_native_maintenance_command(target_message)
        {
            let compacts = js_trim(required(target_message, "text")).to_lowercase() == "/compact";
            let cause = if compacts {
                "Wait for context compaction to finish before steering the thread."
            } else {
                "Wait for sign-out to finish before steering the thread."
            };
            return refuse(cause.to_owned());
        }
        let run_id = required(run, "id");
        let Some(root_node_id) = text(run, "rootNodeId") else {
            return refuse(format!("Target run {run_id} has no root node."));
        };
        let status = required(run, "status");
        if status != "running" {
            return refuse(format!(
                "Target run {run_id} is {status} and cannot be steered."
            ));
        }
        // The run reads as running until its provider stops, but a steer accepted after Stop never
        // reaches the agent.
        if self
            .stop_reached_run(command, thread_id(command), run_id)
            .await?
        {
            return refuse(format!(
                "Target run {run_id} is stopping and cannot be steered."
            ));
        }
        let provider_thread_id = text(run, "providerThreadId");
        let with_session = find(&projection.provider_threads, provider_thread_id)
            .and_then(|thread| Some((thread, text(thread, "providerSessionId")?)));
        let Some((provider_thread, provider_session_id)) = with_session else {
            return refuse(format!(
                "Provider thread {} has no active provider session for steering.",
                provider_thread_id.unwrap_or("null")
            ));
        };
        let provider_turn = projection.provider_turns.iter().find(|turn| {
            turn["runAttemptId"] == run["activeAttemptId"]
                && text(turn, "status") == Some("running")
        });
        let Some(provider_turn) = provider_turn else {
            return refuse(format!(
                "No running provider turn found for active run {run_id}."
            ));
        };
        let session = self
            .services
            .provider_sessions
            .get(provider_session_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let Some(session) = session else {
            return refuse(format!(
                "Provider session {provider_session_id} is not active."
            ));
        };
        Ok(SteeredTurn {
            run,
            root_node_id,
            provider_thread,
            provider_session_id,
            provider_turn,
            provider_session: session.provider_session().clone(),
            now: self.now(),
        })
    }

    async fn selection_change(
        &self,
        input: &SteerIntoRun<'_>,
        turn: &SteeredTurn<'_>,
    ) -> Dispatched<SelectionChange> {
        let current = &turn.run["modelSelection"];
        let changed = !model_selections_equal(current, input.model_selection);
        let instance_changed =
            Some(turn.instance_id()) != text(input.model_selection, "instanceId");
        if !changed || instance_changed {
            return Ok(SelectionChange {
                changed,
                instance_changed,
                transition: None,
            });
        }
        let adapter_error = |cause: WriteCause| OrchestratorError::ProviderAdapter {
            command_id: command_id(input.command).to_owned(),
            provider_instance_id: turn.instance_id().to_owned(),
            cause: Some(cause),
        };
        let adapter = self
            .services
            .provider_adapters
            .get(turn.instance_id())
            .await
            .map_err(|cause| adapter_error(cause.into()))?;
        let transition = adapter
            .plan_selection_transition(json!({
                "current": current,
                "target": input.model_selection,
                "sessionCapabilities": turn.provider_session["capabilities"],
            }))
            .await
            .map_err(|cause| adapter_error(cause.into()))?;
        let transition_type = required(&transition, "type");
        if transition_type == "reject" {
            return Err(dispatch_error(
                input.command,
                required(&transition, "reason"),
            ));
        }
        Ok(SelectionChange {
            changed,
            instance_changed,
            transition: Some(transition_type.to_owned()),
        })
    }

    /// The provider takes the message into the turn it is working on.
    async fn steer_running_turn(
        &self,
        input: &mut SteerIntoRun<'_>,
        turn: &SteeredTurn<'_>,
    ) -> Dispatched {
        let (command, projection) = (input.command, input.projection);
        self.refuse_above_dispatch_mode_limit(
            command,
            thread_id(command),
            &turn_started_modes(&projection.attempts, Some(turn.run)),
        )?;
        let thread = &projection.thread;
        // Only a user's steer carries the picker's selection; the adapter applies it to the live
        // turn.
        let carries_selection =
            input.delegated_completion.is_none() && input.notification.is_none();
        if carries_selection {
            let instance_changed =
                thread["providerInstanceId"] != input.model_selection["instanceId"];
            if instance_changed
                || !model_selections_equal(&thread["modelSelection"], input.model_selection)
            {
                self.emit_thread_selection(input, instance_changed, &turn.now);
            }
        }
        let provider_thread_id = required(turn.provider_thread, "id");
        let provider_turn_id = required(turn.provider_turn, "id");
        self.append_steering_message(
            input,
            turn,
            SteeringMessage {
                node_id: turn.root_node_id,
                provider_turn_id: Some(provider_turn_id),
                provider_thread_id,
                provider_instance_id: turn.instance_id(),
                model_switch: json!({}),
                ordinal: None,
            },
        )
        .await?;
        let last_ordinal = projection.runs.iter().map(|run| number(run, "ordinal"));
        let last_ordinal = last_ordinal.fold(0, i64::max);
        input.effects.push(PendingOrchestrationEffectV2 {
            id: format!(
                "effect:{}:provider-turn.steer:{provider_turn_id}",
                command_id(command)
            ),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id(command).to_owned(),
            request: OrchestrationEffectRequestV2::ProviderTurnSteer {
                provider_session_id: turn.provider_session_id.to_owned(),
                provider_thread_id: provider_thread_id.to_owned(),
                provider_turn_id: provider_turn_id.to_owned(),
                message_id: input.message_id.to_owned(),
                model_selection: carries_selection.then(|| input.model_selection.clone()),
                steer_follow_up_after_run_ordinal: Some(last_ordinal.unsigned_abs()),
            },
            available_at: None,
        });
        Ok(())
    }

    /// The thread goes on with the message's selection.
    fn emit_thread_selection(
        &self,
        input: &mut SteerIntoRun<'_>,
        instance_changed: bool,
        now: &str,
    ) {
        let instance_id = &input.model_selection["instanceId"];
        let changes = json!({
            "providerInstanceId": instance_id,
            "modelSelection": input.model_selection,
            "updatedAt": now,
        });
        self.emit(
            input.events,
            input.command,
            json!({
                "type": if instance_changed {
                    "thread.provider-switched"
                } else {
                    "thread.model-selection-updated"
                },
                "threadId": thread_id(input.command),
                "providerInstanceId": instance_id,
                "occurredAt": now,
                "payload": spread(&input.projection.thread, changes),
            }),
        );
    }

    /// `appendSteeringMessage`.
    async fn append_steering_message(
        &self,
        input: &mut SteerIntoRun<'_>,
        turn: &SteeredTurn<'_>,
        at: SteeringMessage<'_>,
    ) -> Dispatched {
        let (command, projection) = (input.command, input.projection);
        let thread_id = thread_id(command);
        let now = turn.now.as_str();
        let origin =
            json!({"createdBy": input.created_by, "creationSource": input.creation_source});
        let mut sender = json!({});
        for field in [
            optional("scheduledTaskId", input.scheduled_task_id),
            optional("senderThreadId", input.sender_thread_id),
            optional("linkedSender", input.linked_sender.cloned()),
            optional("idleCompaction", input.idle_compaction.cloned()),
        ] {
            sender = spread(&sender, field);
        }
        let mut said = json!({"text": input.text, "attachments": input.attachments});
        let context = input.context.filter(|context| !context.is_null());
        said = spread(&said, optional("context", context.cloned()));

        let mut message = origin.clone();
        for fields in [
            optional("delegatedCompletion", input.delegated_completion.cloned()),
            optional("notification", input.notification.cloned()),
            sender.clone(),
            json!({
                "id": input.message_id,
                "threadId": thread_id,
                "runId": turn.run_id(),
                "nodeId": at.node_id,
                "role": "user",
            }),
            said.clone(),
            json!({"streaming": false, "createdAt": now, "updatedAt": now}),
        ] {
            message = spread(&message, fields);
        }
        let ordinal = match at.ordinal {
            Some(ordinal) => ordinal,
            None => self.next_turn_item_ordinal(projection).await?,
        };
        let is_promoted = command_type(command) == "queued-message.promote-to-steer";
        let mut turn_item = origin;
        for fields in [
            sender,
            json!({
                "id": derive::user_turn_item(input.message_id),
                "threadId": thread_id,
                "runId": turn.run_id(),
                "nodeId": at.node_id,
                "providerThreadId": at.provider_thread_id,
                "providerTurnId": at.provider_turn_id,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": ordinal,
                "status": "completed",
                "title": null,
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
                "type": "user_message",
                "messageId": input.message_id,
                "inputIntent": if is_promoted { "promoted_queued_to_steer" } else { "steer" },
            }),
            said,
            at.model_switch,
        ] {
            turn_item = spread(&turn_item, fields);
        }
        let mut emit = |event_type: &str, payload: &Value| {
            self.emit(
                input.events,
                command,
                json!({
                    "type": event_type,
                    "threadId": thread_id,
                    "runId": turn.run_id(),
                    "nodeId": at.node_id,
                    "providerInstanceId": at.provider_instance_id,
                    "occurredAt": now,
                    "payload": payload,
                }),
            );
        };
        emit("message.updated", &message);
        let tasks = self
            .notification_tasks(thread_id, &message, &projection.subagents)
            .await?;
        emit(
            "turn-item.updated",
            &notification_turn_item(&turn_item, &message, &tasks),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
