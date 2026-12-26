use super::{SelectionChange, SteerIntoRun, SteeredTurn, SteeringMessage};
use crate::command_policy::ensure_queued_messages::ensure_context_handoff;
use crate::context_boundary::context_boundary_ordinal;
use crate::context_handoff_service::{
    CoveredRunOrdinals, PrepareProviderHandoffInput, ProviderHandoffStrategy,
};
use crate::orchestrator::delegated_delivery::accept::AcceptDelegatedCompletionDelivery;
use crate::orchestrator::message::records::NewRunIds;
use crate::orchestrator::prelude::*;
use crate::provider_session_transition_policy::ProviderSessionTransition;

/// The conversation that the restarted run goes on in.
struct RestartConversation {
    provider_thread: Value,
    /// `restartSessionTransition`; `None` keeps the provider thread as it is.
    session_transition: Option<Value>,
    /// The handoff and its transfer.
    handoff: Option<(Value, Value)>,
}

/// The attempt that replaces the interrupted one.
struct NextAttempt {
    ordinal: i64,
    id: String,
    root_node_id: String,
}

/// The turn item that shows what the new provider is told, `runs` being the thread's.
fn handoff_item(
    ids: &NewRunIds<'_>,
    runs: &[Value],
    handoff: &Value,
    to_model: &Value,
    ordinal: i64,
    now: &str,
) -> Value {
    let covered = &handoff["coveredRunOrdinals"];
    let covered = number(covered, "from")..=number(covered, "to");
    let mut from_instance_ids: Vec<&Value> = Vec::new();
    // Each selection once, where it first appeared, as the last run had it.
    let mut from_selections: Vec<&Value> = Vec::new();
    for run in runs
        .iter()
        .filter(|run| covered.contains(&number(run, "ordinal")))
    {
        let instance_id = &run["providerInstanceId"];
        if !from_instance_ids.contains(&instance_id) {
            from_instance_ids.push(instance_id);
        }
        let selection = &run["modelSelection"];
        let known = from_selections.iter_mut().find(|known| {
            known["instanceId"] == selection["instanceId"] && known["model"] == selection["model"]
        });
        match known {
            Some(known) => *known = selection,
            None => from_selections.push(selection),
        }
    }
    let signal = format!("context-handoff:{}", required(handoff, "id"));
    json!({
        "id": derive::run_signal_turn_item(ids.run_id, &signal),
        "threadId": ids.thread_id,
        "runId": ids.run_id,
        "nodeId": ids.root_node_id,
        "providerThreadId": ids.provider_thread_id,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": ordinal,
        "status": "completed",
        "title": "Provider handoff",
        "startedAt": now,
        "completedAt": now,
        "updatedAt": now,
        "type": "handoff",
        "contextHandoffId": handoff["id"],
        "fromProviderThreadIds": handoff["fromProviderThreadIds"],
        "toProviderThreadId": handoff["toProviderThreadId"],
        "fromProviderInstanceIds": from_instance_ids,
        "toProviderInstanceId": ids.provider_instance_id,
        "fromModelSelections": from_selections,
        "toModel": to_model,
        "strategy": handoff["strategy"],
        "summary": handoff["summaryText"],
    })
}

impl Orchestrator {
    /// The turn stops, and its run starts over with the message in a new attempt.
    pub(super) async fn restart_running_turn(
        &self,
        input: &mut SteerIntoRun<'_>,
        turn: &SteeredTurn<'_>,
        change: &SelectionChange,
    ) -> Dispatched {
        let (command, projection) = (input.command, input.projection);
        let (thread_id, run_id) = (thread_id(command), turn.run_id());
        let model_selection = input.model_selection;
        let instance_id = required(model_selection, "instanceId");
        let now = turn.now.as_str();
        let attempts = projection.attempts.iter();
        let last_ordinal = attempts
            .filter(|attempt| text(attempt, "runId") == Some(run_id))
            .map(|attempt| number(attempt, "attemptOrdinal"))
            .fold(0, i64::max);
        let next = NextAttempt {
            ordinal: last_ordinal + 1,
            id: derive::run_attempt(run_id, last_ordinal + 1),
            root_node_id: derive::root_node_attempt(run_id, last_ordinal + 1),
        };
        let conversation = self
            .restart_conversation(input, turn, change, &next)
            .await?;
        let provider_thread = &conversation.provider_thread;
        let provider_thread_id = required(provider_thread, "id");
        // The TypeScript order of folders, which is not the one of `prepare_run_scope`.
        let session_cwd = text(&projection.thread, "worktreePath")
            .or_else(|| text(&turn.provider_session, "cwd"));
        let checkpoint_scope = self
            .prepare_run_scope(PrepareRunScope {
                command,
                thread: &projection.thread,
                model_selection,
                run_id,
                root_node_id: &next.root_node_id,
                provider_thread_id,
                session_cwd,
                created_at: now,
            })
            .await?;
        let ids = NewRunIds {
            thread_id,
            run_id,
            attempt_id: &next.id,
            root_node_id: &next.root_node_id,
            provider_instance_id: instance_id,
            provider_thread_id,
        };
        let handoff = conversation.handoff.as_ref().map(|(handoff, _)| handoff);
        let context_handoff_id = match handoff {
            Some(handoff) => &handoff["id"],
            None => &turn.run["contextHandoffId"],
        };
        let restarted_run = spread(
            turn.run,
            json!({
                "providerInstanceId": instance_id,
                "modelSelection": model_selection,
                "providerThreadId": provider_thread_id,
                "rootNodeId": next.root_node_id,
                "activeAttemptId": next.id,
                "userMessageId": input.message_id,
                "status": "starting",
                "contextHandoffId": context_handoff_id,
            }),
        );
        let next_attempt = spread(
            &ids.attempt(),
            json!({"attemptOrdinal": next.ordinal, "reason": "steering_restart"}),
        );

        self.end_current_attempt(input, turn);
        if change.changed {
            self.emit_thread_selection(input, change.instance_changed, now);
        }
        if conversation.session_transition.is_some() {
            self.emit(
                input.events,
                command,
                json!({
                    "type": "provider-thread.updated",
                    "threadId": thread_id,
                    "driver": provider_thread["driver"],
                    "providerInstanceId": instance_id,
                    "occurredAt": now,
                    "payload": provider_thread,
                }),
            );
        }
        if let Some((handoff, transfer)) = &conversation.handoff {
            for (event_type, payload) in [
                ("context-handoff.updated", handoff),
                ("context-transfer.created", transfer),
            ] {
                self.emit(
                    input.events,
                    command,
                    json!({
                        "type": event_type,
                        "threadId": thread_id,
                        "runId": run_id,
                        "providerInstanceId": instance_id,
                        "occurredAt": now,
                        "payload": payload,
                    }),
                );
            }
        }
        for (event_type, payload) in [
            ("run.updated", &restarted_run),
            ("run-attempt.created", &next_attempt),
            ("node.updated", &ids.root_node(Some(&checkpoint_scope))),
            ("checkpoint-scope.created", &checkpoint_scope),
        ] {
            let event = ids.event(event_type, now, payload);
            self.emit(input.events, command, event);
        }
        // The restart replaces the run's input, so the wake it was running can no longer be
        // settled at its terminal. Its provider turn was running, so the wake already landed.
        self.accept_delegated_completion_delivery(AcceptDelegatedCompletionDelivery {
            command,
            events: input.events,
            projection,
            message_id: required(turn.run, "userMessageId"),
            now,
        })
        .await?;
        let mut ordinal = self.next_turn_item_ordinal(projection).await?;
        // Measured on the records from before the restart, so the rewritten run is not its own
        // baseline.
        let model_switch = match handoff {
            Some(_) => json!({}),
            None => model_switch_since(projection, model_selection, None)?,
        };
        if let Some(handoff) = handoff {
            let to_model = &model_selection["model"];
            let item = handoff_item(&ids, &projection.runs, handoff, to_model, ordinal, now);
            let event = ids.event("turn-item.updated", now, &item);
            self.emit(input.events, command, event);
            ordinal += 1;
        }
        self.append_steering_message(
            input,
            turn,
            SteeringMessage {
                node_id: &next.root_node_id,
                provider_turn_id: None,
                provider_thread_id,
                provider_instance_id: instance_id,
                model_switch,
                ordinal: Some(ordinal),
            },
        )
        .await?;
        let Some(interrupted_attempt_id) = text(turn.run, "activeAttemptId") else {
            return Err(dispatch_error(
                command,
                format!("Active run {run_id} has no attempt to interrupt."),
            ));
        };
        let provider_turn_id = required(turn.provider_turn, "id");
        input.effects.push(PendingOrchestrationEffectV2 {
            id: format!(
                "effect:{}:provider-turn.restart:{provider_turn_id}",
                command_id(command)
            ),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id.to_owned(),
            request: OrchestrationEffectRequestV2::ProviderTurnRestart {
                provider_session_id: turn.provider_session_id.to_owned(),
                provider_thread_id: required(turn.provider_thread, "id").to_owned(),
                provider_turn_id: provider_turn_id.to_owned(),
                interrupted_attempt_id: interrupted_attempt_id.to_owned(),
                run_id: run_id.to_owned(),
                session_transition: conversation.session_transition,
            },
            available_at: None,
        });
        Ok(())
    }

    /// The attempt that the restart takes over from ends, and so does its root node.
    fn end_current_attempt(&self, input: &mut SteerIntoRun<'_>, turn: &SteeredTurn<'_>) {
        let projection = input.projection;
        let attempt = find(&projection.attempts, text(turn.run, "activeAttemptId"));
        let root_node = find(&projection.nodes, Some(turn.root_node_id));
        for (event_type, record, status) in [
            ("run-attempt.updated", attempt, "superseded"),
            ("node.updated", root_node, "interrupted"),
        ] {
            let Some(record) = record else {
                continue;
            };
            self.emit(
                input.events,
                input.command,
                json!({
                    "type": event_type,
                    "threadId": thread_id(input.command),
                    "runId": turn.run_id(),
                    "nodeId": turn.root_node_id,
                    "providerInstanceId": turn.instance_id(),
                    "occurredAt": turn.now,
                    "payload": spread(record, json!({"status": status, "completedAt": turn.now})),
                }),
            );
        }
    }

    /// Goes on in the provider thread of the turn when the provider can, and otherwise hands the
    /// thread's history over.
    async fn restart_conversation(
        &self,
        input: &SteerIntoRun<'_>,
        turn: &SteeredTurn<'_>,
        change: &SelectionChange,
        next: &NextAttempt,
    ) -> Dispatched<RestartConversation> {
        let can_resume_across_instances = change.instance_changed
            && !turn.provider_thread["nativeThreadRef"].is_null()
            && self.resumes_across_instances(input, turn).await?;
        if (change.instance_changed && !can_resume_across_instances)
            || change.transition_is("create_with_handoff")
        {
            return self.hand_over_conversation(input, turn, next).await;
        }
        if !can_resume_across_instances && !change.transition_is("restart_session") {
            return Ok(RestartConversation {
                provider_thread: turn.provider_thread.clone(),
                session_transition: None,
                handoff: None,
            });
        }
        let instance_id = required(input.model_selection, "instanceId");
        let provider_session_id = self
            .services
            .id_allocator
            .provider_session(instance_id, thread_id(input.command));
        let provider_thread = spread(
            turn.provider_thread,
            json!({
                "providerInstanceId": instance_id,
                "providerSessionId": provider_session_id,
                "status": "not_loaded",
                "updatedAt": turn.now,
            }),
        );
        Ok(RestartConversation {
            provider_thread,
            session_transition: Some(json!({
                "type": "replace",
                "replacementProviderSessionId": provider_session_id,
            })),
            handoff: None,
        })
    }

    /// Whether the new account shares the native history of the old one.
    async fn resumes_across_instances(
        &self,
        input: &SteerIntoRun<'_>,
        turn: &SteeredTurn<'_>,
    ) -> Dispatched<bool> {
        let mut projection = projection_value(input.projection);
        projection["thread"]["modelSelection"] = turn.run["modelSelection"].clone();
        let plan = self
            .provider_switch_service
            .plan(&projection, input.model_selection)
            .await
            .map_err(map_dispatch_error(input.command))?;
        Ok(plan.transition == ProviderSessionTransition::RestartAndResume)
    }

    async fn hand_over_conversation(
        &self,
        input: &SteerIntoRun<'_>,
        turn: &SteeredTurn<'_>,
        next: &NextAttempt,
    ) -> Dispatched<RestartConversation> {
        let (command, projection) = (input.command, input.projection);
        let (thread_id, run_id) = (thread_id(command), turn.run_id());
        let instance_id = required(input.model_selection, "instanceId");
        let now = turn.now.as_str();
        let run_ordinal = number(turn.run, "ordinal");
        let adapter_error = |cause: WriteCause| OrchestratorError::ProviderAdapter {
            command_id: command_id(command).to_owned(),
            provider_instance_id: instance_id.to_owned(),
            cause: Some(cause),
        };
        let adapter = self
            .services
            .provider_adapters
            .get(instance_id)
            .await
            .map_err(|cause| adapter_error(cause.into()))?;
        let capabilities = adapter
            .get_capabilities()
            .await
            .map_err(|cause| adapter_error(cause.into()))?;
        let context = &capabilities["context"];
        let supports = |capability: &str| context[capability] == true;
        ensure_context_handoff(
            command_id(command),
            thread_id,
            instance_id,
            supports("canConsumeHandoffSummaries"),
            supports("acceptsSyntheticUserContext"),
            supports("supportsDeltaHandoff"),
            supports("supportsFullThreadHandoff"),
            "full_thread_summary",
        )
        .map_err(map_dispatch_error(command))?;

        let existing = root_provider_threads_for_provider(projection, instance_id)
            .into_iter()
            .find(|thread| thread["id"] != turn.provider_thread["id"]);
        let provider_session_id =
            match existing.and_then(|thread| text(thread, "providerSessionId")) {
                Some(provider_session_id) => provider_session_id.to_owned(),
                None => self
                    .provider_session_id_for(adapter.as_ref(), instance_id, thread_id)
                    .await
                    .map_err(map_dispatch_error(command))?,
            };
        let provider_thread = match existing {
            Some(thread) => spread(
                thread,
                json!({
                    "providerSessionId": provider_session_id,
                    "lastRunOrdinal": run_ordinal,
                    "updatedAt": now,
                }),
            ),
            None => {
                let driver = adapter.driver();
                let native_thread_id = format!("pending:{run_id}:attempt:{}", next.ordinal);
                json!({
                    "id": derive::provider_thread(driver, None, &native_thread_id),
                    "driver": driver,
                    "providerInstanceId": instance_id,
                    "providerSessionId": provider_session_id,
                    "appThreadId": thread_id,
                    "ownerNodeId": null,
                    "nativeThreadRef": null,
                    "nativeConversationHeadRef": null,
                    "status": "not_loaded",
                    "firstRunOrdinal": run_ordinal,
                    "lastRunOrdinal": run_ordinal,
                    "handoffIds": [],
                    "forkedFrom": null,
                    "createdAt": now,
                    "updatedAt": now,
                })
            }
        };
        let transfer_id =
            self.services
                .id_allocator
                .context_transfer(thread_id, thread_id, "provider_handoff");
        let boundary = context_boundary_ordinal(&projection.runs, &projection.turn_items);
        let runs_since_boundary = (boundary != 0).then(|| {
            let runs = projection.runs.iter();
            runs.filter(|run| number(run, "ordinal") >= boundary)
                .map(|run| text(run, "id").map(str::to_owned))
                .collect()
        });
        let handoff = self
            .services
            .context_handoff_service
            .prepare_provider_handoff(PrepareProviderHandoffInput {
                thread_id: thread_id.to_owned(),
                source_thread_id: None,
                target_run_id: run_id.to_owned(),
                transfer_id: Some(transfer_id.clone()),
                from_provider_thread_ids: vec![required(turn.provider_thread, "id").to_owned()],
                to_provider_thread_id: required(&provider_thread, "id").to_owned(),
                from_provider_instance_id: turn.instance_id().to_owned(),
                to_provider_instance_id: instance_id.to_owned(),
                covered_run_ordinals: CoveredRunOrdinals {
                    from: boundary.max(1),
                    to: run_ordinal,
                },
                strategy: ProviderHandoffStrategy::FullThreadSummary,
                items: self
                    .read_handoff_items(thread_id, runs_since_boundary)
                    .await?,
                runs: Some(projection.runs.clone()),
                created_at: now.to_owned(),
            })
            .await
            .map_err(map_dispatch_error(command))?;
        let mut handoff_ids = list(&provider_thread, "handoffIds").to_vec();
        if !handoff_ids.contains(&handoff["id"]) {
            handoff_ids.push(handoff["id"].clone());
        }
        let transfer = json!({
            "id": transfer_id,
            "type": "provider_handoff",
            "sourceThreadId": thread_id,
            "targetThreadId": thread_id,
            "sourcePoint": context_source_point_for_run(projection, turn.run),
            "basePoint": null,
            "sourceProviderInstanceId": turn.instance_id(),
            "targetProviderInstanceId": instance_id,
            "targetRunId": run_id,
            "status": "consumed",
            "resolution": {"strategy": "portable_context", "contextHandoffId": handoff["id"]},
            "createdBy": input.created_by,
            "error": null,
            "createdAt": now,
            "updatedAt": now,
            "consumedAt": now,
        });
        Ok(RestartConversation {
            provider_thread: spread(&provider_thread, json!({"handoffIds": handoff_ids})),
            session_transition: Some(json!({"type": "detach"})),
            handoff: Some((handoff, transfer)),
        })
    }
}
