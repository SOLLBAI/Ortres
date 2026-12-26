use ortres_provider::provider_core::server_id_allocator::allocate::EventInput;
use ortres_provider::server_notification::notification_turn_item;

use super::QueuedStart;
use super::conversation::QueuedConversation;
use super::handoff::QueuedHandoff;
use crate::orchestrator::message::records::{picked, sender_fields};
use crate::orchestrator::prelude::*;

/// Everything that is decided about a start before its records are written.
pub(super) struct StartRecords<'r, 'a> {
    pub start: &'r QueuedStart<'a>,
    pub conversation: &'r QueuedConversation<'a>,
    pub handoff: &'r QueuedHandoff<'a>,
    pub checkpoint_scope: &'r Value,
    pub reuses_checkpoint_scope: bool,
    pub provider_session_id: &'r str,
    pub work_started_at: Option<Value>,
}

impl StartRecords<'_, '_> {
    fn provider_thread_id(&self) -> &Value {
        &self.conversation.provider_thread["id"]
    }

    /// An event about the run, without its `id`.
    fn run_event(&self, event_type: &str, payload: Value) -> Value {
        json!({
            "type": event_type,
            "threadId": self.start.thread_id(),
            "runId": self.start.run_id(),
            "providerInstanceId": self.start.instance_id(),
            "occurredAt": self.start.now,
            "payload": payload,
        })
    }

    /// An event about the run's root node, without its `id`.
    fn node_event(&self, event_type: &str, payload: Value) -> Value {
        let mut event = self.run_event(event_type, payload);
        event["nodeId"] = self.start.root_node["id"].clone();
        event
    }

    fn selection_event(&self) -> Value {
        let (start, thread) = (self.start, &self.start.projection.thread);
        let instance_id = start.instance_id();
        json!({
            "type": if text(thread, "providerInstanceId") == Some(instance_id) {
                "thread.model-selection-updated"
            } else {
                "thread.provider-switched"
            },
            "threadId": start.thread_id(),
            "providerInstanceId": instance_id,
            "occurredAt": start.now,
            "payload": spread(
                thread,
                json!({
                    "providerInstanceId": instance_id,
                    "modelSelection": start.run["modelSelection"],
                    "updatedAt": start.now,
                }),
            ),
        })
    }

    /// `providerThread`.
    fn provider_thread(&self) -> Value {
        let queued = &self.conversation.provider_thread;
        let delivery = self.conversation.delivery_provider_thread();
        let provider_handoff = self.handoff.provider.as_ref();
        let handoff_ids = append_context_handoff_id(
            list(queued, "handoffIds"),
            provider_handoff.and_then(|handoff| text(&handoff.record, "id")),
        );
        let legacy_import = self.handoff.legacy_import.as_ref();
        let first_run_ordinal = queued["firstRunOrdinal"]
            .as_i64()
            .unwrap_or(self.start.ordinal);
        spread(
            &delivery,
            json!({
                "providerSessionId": self.provider_session_id,
                "status": if text(&delivery, "status") == Some("error") {
                    "error"
                } else {
                    "not_loaded"
                },
                "firstRunOrdinal": first_run_ordinal,
                "lastRunOrdinal": self.start.ordinal,
                "handoffIds": append_context_handoff_id(
                    &handoff_ids,
                    legacy_import.and_then(|handoff| text(handoff, "id")),
                ),
                "updatedAt": self.start.now,
            }),
        )
    }

    /// `startingRun`.
    fn starting_run(&self) -> Value {
        let handoff_id = self.handoff.active().map(|handoff| handoff["id"].clone());
        let run = spread(
            self.start.run,
            json!({
                "providerThreadId": self.provider_thread_id(),
                "ordinal": self.start.ordinal,
                "status": "starting",
                "queuePosition": null,
                "startedAt": null,
                "contextHandoffId": handoff_id,
            }),
        );
        spread(
            &run,
            optional("workStartedAt", self.work_started_at.clone()),
        )
    }

    /// `userTurnItem`.
    fn user_turn_item(&self) -> Dispatched<Value> {
        let start = self.start;
        let (message, now) = (start.message, start.now);
        let legacy = start.projection.turn_items.iter().find(|item| {
            text(item, "type") == Some("user_message")
                && text(item, "runId") == Some(start.run_id())
                && item["messageId"] == message["id"]
        });
        let item = match legacy {
            Some(item) => item.clone(),
            None => {
                let item = json!({
                    "id": derive::user_turn_item(required(message, "id")),
                    "threadId": start.thread_id(),
                    "runId": start.run_id(),
                    "nodeId": start.root_node["id"],
                    "providerTurnId": null,
                    "nativeItemRef": null,
                    "parentItemId": null,
                    "ordinal": start.ordinal * 100,
                    "title": null,
                    "type": "user_message",
                    "messageId": message["id"],
                    "text": message["text"],
                    "attachments": message["attachments"],
                });
                let item = spread(&item, picked(message, &["context"]));
                spread(&item, sender_fields(message))
            }
        };
        let mut item = spread(
            &item,
            json!({
                "providerThreadId": self.provider_thread_id(),
                "inputIntent": "queued_turn",
                "status": "completed",
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
            }),
        );
        if start.fresh_context {
            item["freshContext"] = json!(true);
        }
        if self.handoff.active().is_some() {
            return Ok(item);
        }
        let switched = model_switch_since(start.projection, &start.run["modelSelection"], None)?;
        Ok(spread(&item, switched))
    }

    /// `executionIdentityEvents`: the run was queued for another folder, conversation or provider.
    fn identity_events(&self) -> Vec<Value> {
        let start = self.start;
        let provider_thread_id = self.provider_thread_id();
        if self.reuses_checkpoint_scope
            && start.stored_provider_thread["id"] == *provider_thread_id
            && text(start.attempt, "providerInstanceId") == Some(start.instance_id())
        {
            return Vec::new();
        }
        let scope = json!({"providerThreadId": provider_thread_id});
        let node = json!({
            "providerThreadId": provider_thread_id,
            "checkpointScopeId": self.checkpoint_scope["id"],
        });
        let attempt = json!({
            "providerInstanceId": start.instance_id(),
            "providerThreadId": provider_thread_id,
        });
        vec![
            self.node_event(
                "checkpoint-scope.created",
                spread(self.checkpoint_scope, scope),
            ),
            self.node_event("node.updated", spread(start.root_node, node)),
            self.node_event("run-attempt.updated", spread(start.attempt, attempt)),
        ]
    }

    fn detach_reason(&self) -> &'static str {
        if self.start.fresh_context {
            FRESH_CONTEXT_DETACH_REASON
        } else {
            "Provider or model selection changed."
        }
    }

    fn detach_event(&self, session: &Value) -> Value {
        json!({
            "type": "provider-session.detached",
            "threadId": self.start.thread_id(),
            "driver": session["driver"],
            "providerInstanceId": session["providerInstanceId"],
            "occurredAt": self.start.now,
            "payload": {
                "providerSessionId": session["id"],
                "detachedAt": self.start.now,
                "reason": self.detach_reason(),
            },
        })
    }

    fn handoff_events(&self) -> Vec<Value> {
        let (start, handoff) = (self.start, self.handoff);
        let mut events = Vec::new();
        if let Some(provider) = &handoff.provider {
            events.push(self.run_event(
                "context-transfer.created",
                handoff.transfer(start, provider),
            ));
            events.push(self.run_event("context-handoff.updated", provider.record.clone()));
        }
        if let Some(record) = &handoff.legacy_import {
            events.push(self.run_event("context-handoff.updated", record.clone()));
        }
        // A scheduled fresh run is a side conversation, so it must not drop the fork's context.
        if start.fresh_context
            && start.message.get("scheduledTaskId").is_none()
            && let Some(transfer) = pending_fork_transfer_for_thread(start.projection)
        {
            events.push(fork_transfer_superseded_event(
                transfer,
                start.run_id(),
                start.instance_id(),
                start.now,
            ));
        }
        if let Some(item) = handoff.turn_item(start) {
            events.push(self.node_event("turn-item.updated", item));
        }
        events
    }

    fn effect(
        &self,
        id: String,
        request: OrchestrationEffectRequestV2,
    ) -> PendingOrchestrationEffectV2 {
        let command_id = command_id(self.start.command);
        PendingOrchestrationEffectV2 {
            id: format!("effect:{command_id}:{id}"),
            command_id: command_id.to_owned(),
            thread_id: self.start.thread_id().to_owned(),
            request,
            available_at: None,
        }
    }

    fn effects(&self, start_event_id: &str) -> Effects {
        let run_id = self.start.run_id();
        let detach = |session: &&Value| {
            let session_id = required(session, "id");
            self.effect(
                format!("provider-session.detach:{session_id}"),
                OrchestrationEffectRequestV2::ProviderSessionDetach {
                    provider_session_id: session_id.to_owned(),
                    detail: Some(self.detach_reason().to_owned()),
                    revoke_mcp_credential: None,
                },
            )
        };
        let start = self.effect(
            // A restart can return this run to the queue after its previous start effect was
            // cancelled.
            format!("provider-turn.start:{run_id}:{start_event_id}"),
            OrchestrationEffectRequestV2::ProviderTurnStart {
                run_id: run_id.to_owned(),
            },
        );
        let detached = self.conversation.sessions_to_detach.iter().map(detach);
        detached.chain([start]).collect()
    }
}

impl Orchestrator {
    pub(super) async fn write_queued_start(&self, records: &StartRecords<'_, '_>) -> Dispatched {
        let start = records.start;
        let thread_id = start.thread_id();
        let mut events = Vec::new();
        if records.conversation.selection_changed {
            events.push(records.selection_event());
        }
        events.extend(records.handoff_events());
        let detached = records.conversation.sessions_to_detach.iter();
        events.extend(detached.map(|session| records.detach_event(session)));
        events.extend(records.identity_events());
        events.push(json!({
            "type": "provider-thread.updated",
            "threadId": thread_id,
            "providerInstanceId": start.instance_id(),
            "occurredAt": start.now,
            "payload": records.provider_thread(),
        }));
        let tasks = self
            .notification_tasks(thread_id, start.message, &start.projection.subagents)
            .await?;
        let prompt = notification_turn_item(&records.user_turn_item()?, start.message, &tasks);
        events.push(records.node_event("turn-item.updated", prompt));
        events.push(records.node_event("run.updated", records.starting_run()));
        // The replay counts ids, so this one comes before those of the events, as in TypeScript.
        let start_event_id = self.services.id_allocator.event(EventInput {
            thread_id: Some(thread_id),
            command_id: Some(command_id(start.command)),
            ..EventInput::default()
        });
        self.write_system_events(events, records.effects(&start_event_id))
            .await
            .map_err(projection_error(thread_id))
    }
}
