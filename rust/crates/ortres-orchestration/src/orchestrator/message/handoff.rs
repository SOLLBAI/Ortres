use ortres_provider::server_notification::notification_turn_item;

use crate::command_policy::ForkExecutionPolicyV2;
use crate::command_policy::ensure_queued_messages::ensure_context_handoff;
use crate::orchestrator::message::records::{NewRunIds, picked, run_origin_fields, sender_fields};
use crate::orchestrator::message::{ChosenDispatch, MessageStart};
use crate::orchestrator::prelude::*;

mod fork;
mod merge_back;
mod provider_switch;

use fork::ForkHandoffs;

/// The run and the provider that take over a context.
#[derive(Clone, Copy)]
struct HandoffTarget<'a> {
    command: &'a Value,
    chosen: &'a ChosenDispatch,
    start: &'a MessageStart,
    /// `capabilities`, of the adapter.
    capabilities: &'a Value,
    /// The id of `ensuredProviderThread`.
    provider_thread_id: &'a str,
}

impl<'a> HandoffTarget<'a> {
    fn thread_id(&self) -> &'a str {
        required(self.command, "threadId")
    }

    fn instance_id(&self) -> &'a str {
        required(&self.chosen.model_selection, "instanceId")
    }

    /// `commandPolicy.ensureContextHandoff`.
    fn ensure_context_handoff(&self, strategy: &str) -> Dispatched {
        let context = &self.capabilities["context"];
        ensure_context_handoff(
            command_id(self.command),
            self.thread_id(),
            self.instance_id(),
            context["canConsumeHandoffSummaries"] == true,
            context["acceptsSyntheticUserContext"] == true,
            context["supportsDeltaHandoff"] == true,
            context["supportsFullThreadHandoff"] == true,
            strategy,
        )
        .map_err(map_dispatch_error(self.command))
    }
}

/// The turn item that shows where a run's context came from.
struct HandoffTurnItem<'a> {
    ids: &'a NewRunIds<'a>,
    start: &'a MessageStart,
    model_selection: &'a Value,
    title: &'static str,
    handoff: &'a Value,
    /// `handoffSourceRuns`.
    source_runs: Vec<&'a Value>,
}

impl HandoffTurnItem<'_> {
    /// `handoffTurnItem`.
    fn record(&self) -> Value {
        let Self {
            ids,
            start,
            handoff,
            ..
        } = self;
        let mut from_provider_instance_ids: Vec<&Value> = Vec::new();
        // Each selection once, where it first appeared, as the last run had it.
        let mut from_model_selections: Vec<&Value> = Vec::new();
        for run in &self.source_runs {
            let instance_id = &run["providerInstanceId"];
            if !from_provider_instance_ids.contains(&instance_id) {
                from_provider_instance_ids.push(instance_id);
            }
            let selection = &run["modelSelection"];
            let known = from_model_selections.iter_mut().find(|known| {
                known["instanceId"] == selection["instanceId"]
                    && known["model"] == selection["model"]
            });
            match known {
                Some(known) => *known = selection,
                None => from_model_selections.push(selection),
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
            "ordinal": start.ordinal * 100 - 1,
            "status": "completed",
            "title": self.title,
            "startedAt": start.now,
            "completedAt": start.now,
            "updatedAt": start.now,
            "type": "handoff",
            "contextHandoffId": handoff["id"],
            "fromProviderThreadIds": handoff["fromProviderThreadIds"],
            "toProviderThreadId": handoff["toProviderThreadId"],
            "fromProviderInstanceIds": from_provider_instance_ids,
            "toProviderInstanceId": ids.provider_instance_id,
            "fromModelSelections": from_model_selections,
            "toModel": self.model_selection["model"],
            "strategy": handoff["strategy"],
            "summary": handoff["summaryText"],
        })
    }
}

impl Orchestrator {
    /// O:9041–10077: starts a run that continues a fork, takes in a merge, or is handed the
    /// thread's history because its provider changed.
    pub(super) async fn start_message_with_handoff(
        &self,
        command: &Value,
        chosen: &ChosenDispatch,
        start: &MessageStart,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let projection = &chosen.projection;
        let model_selection = &chosen.model_selection;
        let instance_id = required(model_selection, "instanceId");
        let (now, run_id) = (start.now.as_str(), start.run_id.as_str());
        let adapter_error = |cause: WriteCause| OrchestratorError::ProviderAdapter {
            command_id: command_id(command).to_owned(),
            provider_instance_id: instance_id.to_owned(),
            cause: Some(cause),
        };
        let fork_source = self
            .read_fork_source(command, &projection.thread, start)
            .await?;
        let adapter = self
            .services
            .provider_adapters
            .get(instance_id)
            .await
            .map_err(|cause| adapter_error(cause.into()))?;
        let driver = adapter.driver();
        let target_provider_thread =
            if start.is_provider_switch && !start.can_resume_across_instances {
                root_provider_threads_for_provider(projection, instance_id)
                    .first()
                    .copied()
            } else {
                chosen.active_provider_thread.as_ref()
            };
        let reused_session_id = target_provider_thread
            .filter(|_| !start.can_resume_across_instances)
            .and_then(|thread| text(thread, "providerSessionId"));
        let provider_session_id = match reused_session_id {
            Some(provider_session_id) => provider_session_id.to_owned(),
            None => self
                .provider_session_id_for(adapter.as_ref(), instance_id, thread_id)
                .await
                .map_err(map_dispatch_error(command))?,
        };
        let provider_thread_id = target_provider_thread.map_or_else(
            || derive::provider_thread(driver, None, &format!("pending:{run_id}")),
            |thread| required(thread, "id").to_owned(),
        );
        let attempt_id = derive::run_attempt(run_id, 1);
        let root_node_id = derive::root_node(run_id);
        let ids = NewRunIds {
            thread_id,
            run_id,
            attempt_id: &attempt_id,
            root_node_id: &root_node_id,
            provider_instance_id: instance_id,
            provider_thread_id: &provider_thread_id,
        };
        // TypeScript resolves the runtime policy here, and what refuses it goes before what refuses
        // the handoffs.
        let checkpoint_scope = self
            .prepare_run_scope(PrepareRunScope {
                command,
                thread: &projection.thread,
                model_selection,
                run_id,
                root_node_id: &root_node_id,
                provider_thread_id: &provider_thread_id,
                session_cwd: find(&projection.provider_sessions, Some(&provider_session_id))
                    .and_then(|session| text(session, "cwd")),
                created_at: now,
            })
            .await?;
        let capabilities = adapter
            .get_capabilities()
            .await
            .map_err(|cause| adapter_error(cause.into()))?;
        let target = HandoffTarget {
            command,
            chosen,
            start,
            capabilities: &capabilities,
            provider_thread_id: &provider_thread_id,
        };
        let fork_execution = match &fork_source {
            None => None,
            Some(source) => self.fork_execution(command, instance_id, &capabilities, source)?,
        };
        let forks_natively = fork_execution == Some(ForkExecutionPolicyV2::NativeFork);
        let fork_handoffs = match &fork_source {
            None => ForkHandoffs::default(),
            Some(source) => {
                self.fork_handoffs(&target, source, fork_execution.as_ref())
                    .await?
            }
        };
        let provider_switch = self
            .provider_switch(&target, target_provider_thread)
            .await?;
        let legacy_import_recovery_handoff = self
            .legacy_import_recovery_handoff(&target, target_provider_thread)
            .await?;
        let merge_back = self.merge_back(&target).await?;

        let portable_fork_handoff = fork_handoffs.portable.as_ref();
        let side_chat_context_handoff = fork_handoffs.side_chat.as_ref();
        let provider_switch_handoff = provider_switch.as_ref().map(|switch| &switch.handoff);
        let merge_back_handoff = merge_back.as_ref().map(|merge_back| &merge_back.handoff);
        let legacy_import_recovery_handoff = legacy_import_recovery_handoff.as_ref();
        let ensured_provider_thread = match target_provider_thread {
            Some(thread) => thread.clone(),
            None => {
                let forked_from =
                    fork_source
                        .as_ref()
                        .filter(|_| forks_natively)
                        .and_then(|source| {
                            let provider_thread = source.provider_thread.as_ref()?;
                            Some(spread(
                                &json!({"providerThreadId": provider_thread["id"]}),
                                optional("providerTurnId", source.provider_turn_id.clone()),
                            ))
                        });
                json!({
                    "id": provider_thread_id,
                    "driver": driver,
                    "providerInstanceId": instance_id,
                    "providerSessionId": provider_session_id,
                    "appThreadId": thread_id,
                    "ownerNodeId": null,
                    "nativeThreadRef": null,
                    "nativeConversationHeadRef": null,
                    "status": "not_loaded",
                    "firstRunOrdinal": null,
                    "lastRunOrdinal": null,
                    "handoffIds": [],
                    "forkedFrom": forked_from,
                    "createdAt": now,
                    "updatedAt": now,
                })
            }
        };
        let mut handoff_ids = list(&ensured_provider_thread, "handoffIds").to_vec();
        handoff_ids.extend(
            [
                portable_fork_handoff,
                side_chat_context_handoff,
                provider_switch_handoff,
                legacy_import_recovery_handoff,
            ]
            .into_iter()
            .flatten()
            .map(|handoff| handoff["id"].clone()),
        );
        let has_failed = text(&ensured_provider_thread, "status") == Some("error");
        let first_run_ordinal = ensured_provider_thread["firstRunOrdinal"].as_i64();
        let provider_thread = spread(
            &ensured_provider_thread,
            json!({
                "providerInstanceId": instance_id,
                "providerSessionId": provider_session_id,
                "status": if has_failed { "error" } else { "active" },
                "firstRunOrdinal": first_run_ordinal.unwrap_or(start.ordinal),
                "lastRunOrdinal": start.ordinal,
                "handoffIds": handoff_ids,
                "updatedAt": now,
            }),
        );
        let context_handoff_id = portable_fork_handoff
            .or(provider_switch_handoff)
            .or(merge_back_handoff)
            .or(legacy_import_recovery_handoff)
            .and_then(|handoff| text(handoff, "id"));
        let mut run = spread(
            &json!({
                "id": run_id,
                "threadId": thread_id,
                "ordinal": start.ordinal,
                "providerInstanceId": instance_id,
                "modelSelection": model_selection,
                "providerThreadId": provider_thread_id,
                "userMessageId": command["messageId"],
                "rootNodeId": root_node_id,
                "activeAttemptId": attempt_id,
                "status": "starting",
                "queuePosition": null,
                "requestedAt": now,
                "startedAt": null,
                "completedAt": null,
                "checkpointId": null,
                "contextHandoffId": context_handoff_id,
            }),
            run_origin_fields(command),
        );
        for (field, value) in [
            ("delegatedTaskId", chosen.continued_task_id.clone()),
            (
                "workStartedAt",
                wake_work_started_at(projection, command, WakeDelivery::Immediate),
            ),
            ("outputSchema", chosen.output_schema.clone()),
        ] {
            run = spread(&run, optional(field, value));
        }
        let mut message = chosen.message(command, &ids, now);
        if let Some(message) = message.as_object_mut() {
            // Only TypeScript's other two ways to send a message store it.
            message.shift_remove("followsThreadSelection");
        }
        let mut turn_item = spread(
            &sender_fields(command),
            json!({
                "id": derive::user_turn_item(required(command, "messageId")),
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": root_node_id,
                "providerThreadId": provider_thread_id,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": start.ordinal * 100,
                "status": "completed",
                "title": null,
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
                "type": "user_message",
                "messageId": command["messageId"],
                "inputIntent": "turn_start",
                "text": chosen.dispatch_text,
                "attachments": command["attachments"],
            }),
        );
        turn_item = spread(&turn_item, picked(command, &["context"]));
        if context_handoff_id.is_none() {
            // Side chats do not show the parent's runs.
            let baseline = fork_source
                .as_ref()
                .filter(|source| !source.is_side_chat)
                .and_then(|source| source.run.as_ref())
                .map(|run| &run["modelSelection"]);
            turn_item = spread(
                &turn_item,
                model_switch_since(projection, model_selection, baseline)?,
            );
        }
        // A side chat's "Context from" divider already marks its copied context.
        let active_handoff = portable_fork_handoff
            .filter(|_| {
                !fork_source
                    .as_ref()
                    .is_some_and(|source| source.is_side_chat)
            })
            .or(merge_back_handoff)
            .or(provider_switch_handoff);
        let handoff_turn_item = active_handoff.map(|handoff| {
            let (title, source_runs) = if portable_fork_handoff.is_some() {
                let source_run = fork_source.as_ref().and_then(|source| source.run.as_ref());
                ("Fork context", source_run.into_iter().collect())
            } else if let Some(switch) = &provider_switch {
                ("Provider handoff", switch.covered_runs.iter().collect())
            } else {
                let merged = merge_back.iter().map(|merge_back| &merge_back.source_run);
                ("Merge-back context", merged.collect())
            };
            HandoffTurnItem {
                ids: &ids,
                start,
                model_selection,
                title,
                handoff,
                source_runs,
            }
            .record()
        });
        let tasks = self
            .notification_tasks(thread_id, &message, &projection.subagents)
            .await?;

        let mut emit = |event| self.emit(events, command, event);
        let of_run = |event_type: &str, payload: Value| {
            json!({
                "type": event_type,
                "threadId": thread_id,
                "runId": run_id,
                "providerInstanceId": instance_id,
                "occurredAt": now,
                "payload": payload,
            })
        };
        let taken_over = |transfer: &Value, status: &str, resolution: &Value| {
            let changes = json!({
                "targetProviderInstanceId": instance_id,
                "targetRunId": run_id,
                "status": status,
                "resolution": resolution,
                "error": null,
                "updatedAt": now,
            });
            spread(transfer, changes)
        };
        let consumed = |transfer: &Value, resolution: &Value| {
            let payload = taken_over(transfer, "consumed", resolution);
            of_run(
                "context-transfer.updated",
                spread(&payload, json!({"consumedAt": now})),
            )
        };
        let resolution = |strategy: &str, handoff: &Value| json!({"strategy": strategy, "contextHandoffId": handoff["id"]});
        let native_fork_resolution =
            (forks_natively && !provider_thread["nativeThreadRef"].is_null()).then(|| {
                json!({
                    "strategy": "native_fork",
                    "providerThreadRef": provider_thread["nativeThreadRef"],
                })
            });
        let portable_fork_resolution = portable_fork_handoff
            .or_else(|| {
                let source = fork_source.as_ref()?;
                side_chat_context_handoff.filter(|_| source.is_side_chat_without_source())
            })
            .map(|handoff| resolution("portable_context", handoff));
        let pending_fork_transfer = start.pending_fork_transfer.as_ref();
        if let Some(transfer) = pending_fork_transfer.filter(|_| forks_natively) {
            emit(of_run(
                "context-transfer.updated",
                taken_over(transfer, "pending", &Value::Null),
            ));
        }
        if let (Some(transfer), Some(resolution)) =
            (pending_fork_transfer, &portable_fork_resolution)
        {
            emit(of_run(
                "context-transfer.updated",
                taken_over(transfer, "resolved_portable", resolution),
            ));
        }
        emit(json!({
            "type": "provider-thread.updated",
            "threadId": thread_id,
            "providerInstanceId": instance_id,
            "occurredAt": now,
            "payload": provider_thread,
        }));
        for handoff in [
            portable_fork_handoff,
            side_chat_context_handoff,
            legacy_import_recovery_handoff,
        ]
        .into_iter()
        .flatten()
        {
            emit(of_run("context-handoff.updated", handoff.clone()));
        }
        if let Some(switch) = &provider_switch {
            emit(of_run("context-transfer.created", switch.transfer.clone()));
            emit(of_run("context-handoff.updated", switch.handoff.clone()));
        }
        if let Some(handoff) = merge_back_handoff {
            emit(of_run("context-handoff.updated", handoff.clone()));
        }
        let pending_merge_back_transfer = start.pending_merge_back_transfer.as_ref();
        let superseded_by = match pending_merge_back_transfer {
            None => "Superseded while consuming merge-back transfer.".to_owned(),
            Some(transfer) => format!(
                "Superseded by merge-back transfer {}.",
                required(transfer, "id")
            ),
        };
        for superseded_transfer in &start.superseded_merge_back_transfers {
            let changes = json!({
                "status": "superseded",
                "error": superseded_by,
                "updatedAt": now,
            });
            emit(of_run(
                "context-transfer.updated",
                spread(superseded_transfer, changes),
            ));
        }
        if let (Some(transfer), Some(handoff)) = (pending_merge_back_transfer, merge_back_handoff) {
            emit(consumed(
                transfer,
                &resolution("fork_delta_context", handoff),
            ));
        }
        emit(ids.event("run.created", now, &run));
        self.complete_source_plan(command, events, chosen.source_plan.as_ref(), now);
        let mut emit = |event| self.emit(events, command, event);
        emit(ids.event("run-attempt.created", now, &ids.attempt()));
        emit(ids.event("node.updated", now, &ids.root_node(Some(&checkpoint_scope))));
        emit(ids.event("checkpoint-scope.created", now, &checkpoint_scope));
        if let Some(handoff_turn_item) = &handoff_turn_item {
            emit(ids.event("turn-item.updated", now, handoff_turn_item));
        }
        emit(ids.event("message.updated", now, &message));
        emit(ids.event(
            "turn-item.updated",
            now,
            &notification_turn_item(&turn_item, &message, &tasks),
        ));
        let fork_resolution = native_fork_resolution.or(portable_fork_resolution);
        if let (Some(transfer), Some(resolution)) = (pending_fork_transfer, &fork_resolution) {
            emit(consumed(transfer, resolution));
        }
        let detach_detail = if start.can_resume_across_instances {
            "Provider account changed; continuing the native thread."
        } else {
            "Provider or model selection changed."
        };
        let effect = |name: &str, id: &str, request| PendingOrchestrationEffectV2 {
            id: format!("effect:{}:{name}:{id}", command_id(command)),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id.to_owned(),
            request,
            available_at: None,
        };
        for session in &start.sessions_to_detach {
            let session_id = required(session, "id");
            emit(json!({
                "type": "provider-session.detached",
                "threadId": thread_id,
                "driver": session["driver"],
                "providerInstanceId": session["providerInstanceId"],
                "occurredAt": now,
                "payload": {
                    "providerSessionId": session_id,
                    "detachedAt": now,
                    "reason": detach_detail,
                },
            }));
            effects.push(effect(
                "provider-session.detach",
                session_id,
                OrchestrationEffectRequestV2::ProviderSessionDetach {
                    provider_session_id: session_id.to_owned(),
                    detail: Some(detach_detail.to_owned()),
                    revoke_mcp_credential: None,
                },
            ));
        }
        effects.push(effect(
            "provider-turn.start",
            run_id,
            OrchestrationEffectRequestV2::ProviderTurnStart {
                run_id: run_id.to_owned(),
            },
        ));
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
