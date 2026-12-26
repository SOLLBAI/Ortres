use ortres_provider::server_notification::notification_turn_item;

use crate::context_handoff_service::PrepareLegacyImportInput;
use crate::orchestrator::message::records::{NewRunIds, picked, run_origin_fields, sender_fields};
use crate::orchestrator::message::{ChosenDispatch, DispatchMode, MessageStart};
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `prepareLegacyImport`, for a thread whose imported history no provider has read yet.
    async fn legacy_import_handoff(
        &self,
        command: &Value,
        chosen: &ChosenDispatch,
        start: &MessageStart,
        provider_thread_id: &str,
    ) -> Dispatched<Option<Value>> {
        let has_native_history = chosen
            .active_provider_thread
            .as_ref()
            .is_some_and(|thread| !thread["nativeThreadRef"].is_null());
        if !should_prepare_legacy_import_handoff(
            has_native_history,
            start.latest_completed_run.is_some(),
            text(&chosen.projection.thread, "historyOrigin"),
            start.legacy_import_items.len(),
        ) {
            return Ok(None);
        }
        let handoff = self
            .services
            .context_handoff_service
            .prepare_legacy_import(PrepareLegacyImportInput {
                thread_id: required(command, "threadId").to_owned(),
                target_run_id: start.run_id.clone(),
                to_provider_thread_id: provider_thread_id.to_owned(),
                to_provider_instance_id: required(&chosen.model_selection, "instanceId").to_owned(),
                items: start.legacy_import_items.clone(),
                created_at: start.now.clone(),
            })
            .await
            .map_err(map_dispatch_error(command))?;
        Ok(Some(handoff))
    }

    /// O:8685–9040: starts a run on the thread's own conversation, or on a new one.
    pub(super) async fn start_message(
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
        let reusable_provider_thread = chosen
            .active_provider_thread
            .as_ref()
            .filter(|_| !chosen.fresh_context);
        let adapter = self
            .services
            .provider_adapters
            .get(instance_id)
            .await
            .map_err(|cause| OrchestratorError::ProviderAdapter {
                command_id: command_id(command).to_owned(),
                provider_instance_id: instance_id.to_owned(),
                cause: Some(cause.into()),
            })?;
        let driver = adapter.driver();
        let provider_session_id =
            match reusable_provider_thread.and_then(|thread| text(thread, "providerSessionId")) {
                Some(provider_session_id) => provider_session_id.to_owned(),
                None => self
                    .provider_session_id_for(adapter.as_ref(), instance_id, thread_id)
                    .await
                    .map_err(map_dispatch_error(command))?,
            };
        let provider_thread_id = reusable_provider_thread.map_or_else(
            || derive::provider_thread(driver, None, &format!("pending:{run_id}")),
            |thread| required(thread, "id").to_owned(),
        );
        let legacy_import_handoff = self
            .legacy_import_handoff(command, chosen, start, &provider_thread_id)
            .await?;
        let handoff_id = legacy_import_handoff
            .as_ref()
            .and_then(|handoff| text(handoff, "id"));
        let provider_thread = match reusable_provider_thread {
            None => json!({
                "id": provider_thread_id,
                "driver": driver,
                "providerInstanceId": instance_id,
                "providerSessionId": provider_session_id,
                "appThreadId": thread_id,
                "ownerNodeId": null,
                "nativeThreadRef": null,
                "nativeConversationHeadRef": null,
                "status": "not_loaded",
                "firstRunOrdinal": start.ordinal,
                "lastRunOrdinal": start.ordinal,
                "handoffIds": append_context_handoff_id(&[], handoff_id),
                "forkedFrom": null,
                "createdAt": now,
                "updatedAt": now,
            }),
            Some(thread) => spread(
                thread,
                json!({
                    "providerSessionId": provider_session_id,
                    "lastRunOrdinal": start.ordinal,
                    "handoffIds": append_context_handoff_id(list(thread, "handoffIds"), handoff_id),
                    "updatedAt": now,
                }),
            ),
        };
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
        let deferred = match &chosen.dispatch_mode {
            DispatchMode::DeferStart { workspace_strategy } => Some(workspace_strategy.clone()),
            _ => None,
        };
        let checkpoint_scope = match deferred {
            Some(_) => None,
            None => Some(
                self.prepare_run_scope(PrepareRunScope {
                    command,
                    thread: &projection.thread,
                    model_selection,
                    run_id,
                    root_node_id: &root_node_id,
                    provider_thread_id: &provider_thread_id,
                    session_cwd: None,
                    created_at: now,
                })
                .await?,
            ),
        };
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
                "status": if deferred.is_some() { "preparing" } else { "starting" },
                "queuePosition": null,
                "requestedAt": now,
                "startedAt": null,
                "completedAt": null,
                "checkpointId": null,
                "contextHandoffId": handoff_id,
            }),
            run_origin_fields(command),
        );
        let is_deferred = deferred.is_some();
        for (field, value) in [
            ("workspacePreparation", deferred.flatten()),
            ("delegatedTaskId", chosen.continued_task_id.clone()),
            (
                "workStartedAt",
                wake_work_started_at(projection, command, WakeDelivery::Immediate),
            ),
            ("freshContext", chosen.fresh_context.then(|| json!(true))),
            ("outputSchema", chosen.output_schema.clone()),
        ] {
            if let Some(value) = value {
                run[field] = value;
            }
        }
        let message = chosen.message(command, &ids, now);
        let ordinal = self.next_turn_item_ordinal(projection).await?;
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
                "ordinal": ordinal,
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
        if chosen.fresh_context {
            turn_item["freshContext"] = json!(true);
        }
        if handoff_id.is_none() {
            turn_item = spread(
                &turn_item,
                model_switch_since(projection, model_selection, None)?,
            );
        }

        let mut emit = |event| self.emit(events, command, event);
        emit(json!({
            "type": "provider-thread.updated",
            "threadId": thread_id,
            "driver": driver,
            "providerInstanceId": instance_id,
            "occurredAt": now,
            "payload": provider_thread,
        }));
        if let Some(handoff) = &legacy_import_handoff {
            emit(json!({
                "type": "context-handoff.updated",
                "threadId": thread_id,
                "runId": run_id,
                "providerInstanceId": instance_id,
                "occurredAt": now,
                "payload": handoff,
            }));
        }
        emit(ids.event("run.created", now, &run));
        self.complete_source_plan(command, events, chosen.source_plan.as_ref(), now);
        let mut emit = |event| self.emit(events, command, event);
        if start.supersedes_fork_transfer
            && let Some(transfer) = pending_fork_transfer_for_thread(projection)
        {
            emit(fork_transfer_superseded_event(
                transfer,
                run_id,
                instance_id,
                now,
            ));
        }
        emit(ids.event("run-attempt.created", now, &ids.attempt()));
        emit(ids.event(
            "node.updated",
            now,
            &ids.root_node(checkpoint_scope.as_ref()),
        ));
        if let Some(scope) = &checkpoint_scope {
            emit(ids.event("checkpoint-scope.created", now, scope));
        }
        emit(ids.event("message.updated", now, &message));
        let tasks = self
            .notification_tasks(thread_id, &message, &projection.subagents)
            .await?;
        let mut emit = |event| self.emit(events, command, event);
        emit(ids.event(
            "turn-item.updated",
            now,
            &notification_turn_item(&turn_item, &message, &tasks),
        ));
        if is_deferred {
            let native_item_id = format!("workspace-preparation:{run_id}");
            let preparation = json!({
                "id": derive::turn_item_from_provider_item(driver, &native_item_id),
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": root_node_id,
                "providerThreadId": provider_thread_id,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": ordinal + 1,
                "status": "running",
                "title": WORKSPACE_PREPARATION_INPUT,
                "startedAt": now,
                "completedAt": null,
                "updatedAt": now,
                "type": "command_execution",
                "input": WORKSPACE_PREPARATION_INPUT,
            });
            emit(ids.event("turn-item.updated", now, &preparation));
        }
        let effect = |name: &str, id: &str, request| PendingOrchestrationEffectV2 {
            id: format!("effect:{}:{name}:{id}", command_id(command)),
            command_id: command_id(command).to_owned(),
            thread_id: thread_id.to_owned(),
            request,
            available_at: None,
        };
        for session in &start.sessions_to_detach {
            let session_id = required(session, "id");
            if session_id == provider_session_id {
                continue;
            }
            emit(json!({
                "type": "provider-session.detached",
                "threadId": thread_id,
                "driver": session["driver"],
                "providerInstanceId": session["providerInstanceId"],
                "occurredAt": now,
                "payload": {
                    "providerSessionId": session_id,
                    "detachedAt": now,
                    "reason": FRESH_CONTEXT_DETACH_REASON,
                },
            }));
            effects.push(effect(
                "provider-session.detach",
                session_id,
                OrchestrationEffectRequestV2::ProviderSessionDetach {
                    provider_session_id: session_id.to_owned(),
                    detail: Some(FRESH_CONTEXT_DETACH_REASON.to_owned()),
                    revoke_mcp_credential: None,
                },
            ));
        }
        if !is_deferred {
            effects.push(effect(
                "provider-turn.start",
                run_id,
                OrchestrationEffectRequestV2::ProviderTurnStart {
                    run_id: run_id.to_owned(),
                },
            ));
        }
        Ok(())
    }
}
