#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `closeAgentRequest` to
//! `emitTextSegment`: the runtime's termination and input, item ordinals, provider retries,
//! proposed plans and text segment emission.

use std::sync::{Arc, Weak};

use serde_json::{Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    ActiveAcpSubagent, acp_subagent_status_is_terminal,
};
use super::acp_mcp_call_launcher::AcpMcpContext;
use super::acp_negotiated_flag::{AcpChildSessionStatus, AcpSubagentUpdateStatus};
use super::acp_runtime::AcpSharedProcessPoolRef;
use super::acp_session::{AcpCapturedProposedPlan, AcpOpenAgentRequests, AcpSession};
use super::acp_session_parts::AcpFinalizeTurnOptions;
use super::acp_session_scope::lock;
use super::node_status::{
    AcpActiveProviderRetry, AcpBackgroundCommandStatus, AcpProjectedToolStatus, AcpTextSegmentRef,
    AcpTurnEndStatus, AcpTurnRef, ActiveAcpTurn, ActiveTextStream, tool_status,
};
use super::{AcpAdapterV2RuntimeInput, AcpCallback, AcpClientInfo, AcpProtocolLogging};
use crate::adapter_event::{
    MessageUpdated, NodeUpdated, OrchestrationV2ProviderFailure,
    OrchestrationV2ProviderFailureClass, OrchestrationV2ProviderRetry, PlanUpdated,
    ProviderAdapterV2Event, TurnItemUpdated,
};
use crate::provider_failure::{
    ProviderRetryTurnItemInput, RetryTurnItemStatus, make_provider_retry_turn_item,
};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::server_acp_session_router::AcpError;
use ortres_shared::js_text::js_trim;

/// The `kind` of a text stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpTextKind {
    User,
    Assistant,
    Reasoning,
}

impl AcpTextKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Reasoning => "reasoning",
        }
    }
}

/// `textStreamFor`.
pub fn text_stream_for(context: &mut ActiveAcpTurn, kind: AcpTextKind) -> &mut ActiveTextStream {
    match kind {
        AcpTextKind::User => &mut context.user,
        AcpTextKind::Assistant => &mut context.assistant,
        AcpTextKind::Reasoning => &mut context.reasoning,
    }
}

/// `resolveItemOrdinal`.
pub fn resolve_item_ordinal(context: &mut ActiveAcpTurn, native_item_id: &str) -> u64 {
    if let Some(existing) = context.item_ordinals.get(native_item_id) {
        return *existing;
    }
    let ordinal =
        context.input.provider_turn_ordinal * 100 + context.item_ordinals.len() as u64 + 1;
    context
        .item_ordinals
        .insert(native_item_id.to_owned(), ordinal);
    ordinal
}

/// `resolveSubagentChildOrdinal`.
pub fn resolve_subagent_child_ordinal(
    subagent: &mut ActiveAcpSubagent,
    native_item_id: &str,
) -> u64 {
    if let Some(existing) = subagent.child_item_ordinals.get(native_item_id) {
        return *existing;
    }
    let ordinal = subagent.next_child_ordinal;
    subagent.next_child_ordinal += 1;
    subagent
        .child_item_ordinals
        .insert(native_item_id.to_owned(), ordinal);
    ordinal
}

fn transport_failure() -> OrchestrationV2ProviderFailure {
    make_provider_failure(&ProviderFailureInput {
        class: Some(OrchestrationV2ProviderFailureClass::TransportError),
        ..ProviderFailureInput::default()
    })
}

impl AcpSession {
    /// `emitProviderEvent` of a `node.updated`.
    pub fn emit_node(&self, node: Value) {
        self.emit_provider_event(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
            driver: self.driver().to_owned(),
            node,
        }));
    }

    /// `emitProviderEvent` of a `turn_item.updated`.
    pub fn emit_turn_item(&self, turn_item: Value) {
        self.emit_provider_event(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
            driver: self.driver().to_owned(),
            turn_item,
            session_scoped: None,
        }));
    }

    /// `emitProviderEvent` of a `message.updated`.
    pub fn emit_message(&self, message: Value) {
        self.emit_provider_event(ProviderAdapterV2Event::MessageUpdated(MessageUpdated {
            driver: self.driver().to_owned(),
            message,
        }));
    }

    /// `closeAgentRequest`.
    pub fn close_agent_request(&self, agent_requests: &AcpOpenAgentRequests, request_id: &str) {
        let removed = lock(agent_requests).remove(request_id);
        let current =
            self.with_state(|state| Arc::ptr_eq(agent_requests, &state.open_agent_requests));
        if removed && current {
            self.note_prompt_progress(None);
        }
    }

    /// `handleRuntimeTerminationAtGeneration`.
    pub async fn handle_runtime_termination_at_generation(
        self: &Arc<Self>,
        runtime_generation: u64,
    ) {
        self.run_runtime_callback_at_generation(runtime_generation, self.handle_termination())
            .await;
    }

    async fn handle_termination(self: &Arc<Self>) {
        let follows = self.with_state(|state| {
            state.runtime_restart_required = true;
            state.follows_agent_work_state
        });
        if !follows {
            self.fail_held_turn().await;
            return;
        }
        let children = self.with_state(|state| {
            state.agent_work = Some(json!({
                "sessionUpdate": "state_update",
                "state": "idle",
                "stopReason": "error",
            }));
            for child in state.native_children.values() {
                let mut child = lock(child);
                if child.status == AcpChildSessionStatus::Running {
                    child.status = AcpChildSessionStatus::Failed;
                    child.result = None;
                }
            }
            state.native_children.values().cloned().collect::<Vec<_>>()
        });
        for child in children {
            let open = {
                let mut child = lock(&child);
                let open = child.subagent.as_ref().is_some_and(|subagent| {
                    !acp_subagent_status_is_terminal(
                        lock(subagent).task["status"].as_str().unwrap_or_default(),
                    )
                });
                if open {
                    child.result = None;
                }
                open
            };
            if open {
                self.parts
                    .publish_native_child_status(self, &child, AcpSubagentUpdateStatus::Failed)
                    .await;
            }
        }
        self.with_state(|state| {
            state.agent_requests.clear();
            state.wake_buffer.clear();
            state.continuation_requested = false;
        });
        self.parts.cancel_pending_runtime_requests(self, true).await;
        let Some(context) = self.active_turn() else {
            return;
        };
        let open = {
            let turn = lock(&context);
            !turn.finalized && !turn.interrupted
        };
        if open {
            self.parts
                .terminalize_open_foreground_tools(
                    self,
                    &context,
                    AcpBackgroundCommandStatus::Failed,
                    false,
                )
                .await;
        }
        self.fail_turn_with_transport(&context).await;
    }

    /// An open prompt fails with its transport. A turn held open for a running tool has no
    /// prompt, so nothing else ends it.
    async fn fail_held_turn(self: &Arc<Self>) {
        if self.flavor().tool_outlives_prompt.is_none() {
            return;
        }
        let Some(held) = self.active_turn() else {
            return;
        };
        let waits = {
            let turn = lock(&held);
            turn.prompt_settled && !turn.finalized
        };
        if !waits || !self.parts.has_deferred_background_work(self, &held, None) {
            return;
        }
        let tool_call_ids: Vec<String> = lock(&held)
            .tool_state
            .tools
            .keys()
            .map(str::to_owned)
            .collect();
        for tool_call_id in tool_call_ids {
            let tool = lock(&held)
                .tool_state
                .tools
                .get(&tool_call_id)
                .map(|tool| tool.call.clone());
            if let Some(tool) = tool
                && matches!(
                    tool_status(tool.status),
                    AcpProjectedToolStatus::Pending
                        | AcpProjectedToolStatus::Running
                        | AcpProjectedToolStatus::Waiting
                )
            {
                self.parts
                    .emit_tool(
                        self,
                        &held,
                        tool,
                        Some(AcpProjectedToolStatus::Failed),
                        None,
                    )
                    .await;
            }
        }
        self.fail_turn_with_transport(&held).await;
    }

    async fn fail_turn_with_transport(self: &Arc<Self>, context: &AcpTurnRef) {
        self.parts
            .finalize_turn(
                self,
                context,
                AcpTurnEndStatus::Failed,
                Some(transport_failure()),
                AcpFinalizeTurnOptions::default(),
            )
            .await;
    }

    /// `makeRuntimeInput`; without `on_termination` the session handles the termination of
    /// `runtime_generation`. The callbacks hold the session weakly, since it owns the runtime.
    pub fn make_runtime_input(
        self: &Arc<Self>,
        runtime_generation: u64,
        agent_requests: &AcpOpenAgentRequests,
        mcp_context: &AcpMcpContext,
        resume_session_id: Option<String>,
        on_termination: Option<AcpCallback<AcpError>>,
    ) -> AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef> {
        let flavor = self.flavor();
        let policy = &self.input.runtime_policy;
        let mut elicitation = json!({ "form": {} });
        if flavor.on_url_elicitation.is_some() {
            elicitation["url"] = json!({});
        }
        let mut client_capabilities = json!({
            "fs": {
                "readTextFile": flavor.client_file_system.is_some(),
                "writeTextFile": flavor
                    .client_file_system
                    .as_ref()
                    .is_some_and(|files| files.write_text_file.is_some()),
            },
            "terminal": self.client_terminals.is_some(),
            "elicitation": elicitation,
        });
        if let Some(meta) = &flavor.client_capabilities_meta {
            client_capabilities["_meta"] = meta.clone();
        }

        let session = Arc::downgrade(self);
        let on_termination: AcpCallback<AcpError> = on_termination.unwrap_or_else(|| {
            let session = Weak::clone(&session);
            Arc::new(move |_| {
                let session = Weak::clone(&session);
                Box::pin(async move {
                    if let Some(session) = session.upgrade() {
                        session
                            .handle_runtime_termination_at_generation(runtime_generation)
                            .await;
                    }
                })
            })
        });
        let requests = Arc::clone(agent_requests);
        let on_termination: AcpCallback<AcpError> = Arc::new(move |error| {
            lock(&requests).clear();
            on_termination(error)
        });
        let requests = Arc::clone(agent_requests);
        let settle: AcpCallback<(String, Result<(), AcpError>)> =
            Arc::new(move |(request_id, result)| {
                let (session, requests) = (session.upgrade(), Arc::clone(&requests));
                Box::pin(async move {
                    if let Some(session) = session {
                        session
                            .settle_native_response(runtime_generation, &request_id, result)
                            .await;
                        session.close_agent_request(&requests, &request_id);
                    }
                })
            });
        let settle_failed = Arc::clone(&settle);

        AcpAdapterV2RuntimeInput {
            cwd: policy.cwd.clone().unwrap_or_else(|| self.host.cwd()),
            runtime_policy: policy.clone(),
            model_selection: self.with_state(|state| state.latest_model_selection.clone()),
            extra_roots: policy
                .workspace
                .as_ref()
                .map(|workspace| workspace.extra_roots.clone()),
            mcp_servers: mcp_context.servers.clone(),
            acp_mcp_servers: Some(mcp_context.acp_servers.clone()),
            http_mcp_servers: Some(mcp_context.http_servers.clone()),
            // A shared process serves many threads, so the thread's identity and MCP credentials
            // reach it only through each session's MCP server config, never the process env.
            process_environment: if self.shared_processes.is_some() {
                None
            } else {
                mcp_context.process_environment.clone()
            },
            shared_processes: self.shared_processes.clone(),
            resume_session_id,
            interrupt_prompt_on_cancel: Some(flavor.interrupt_prompt_on_cancel.unwrap_or(false)),
            session_meta: None,
            client_capabilities: Some(client_capabilities),
            client_info: AcpClientInfo {
                name: "t3-code".to_owned(),
                title: None,
                version: "0.0.0".to_owned(),
            },
            request_logger: self
                .native_logging
                .as_ref()
                .and_then(|logging| logging.request_logger.clone()),
            protocol_logging: self
                .native_logging
                .as_ref()
                .and_then(|logging| logging.protocol_logging.clone())
                .unwrap_or_else(|| AcpProtocolLogging {
                    log_incoming: Some(false),
                    log_outgoing: Some(false),
                    logger: Some(Arc::new(|_| Box::pin(std::future::ready(())))),
                }),
            on_termination,
            on_outgoing_response_failure: Some(Arc::new(move |failure| {
                settle_failed((failure.request_id, Err(failure.error)))
            })),
            on_outgoing_response: Some(Arc::new(move |request_id| settle((request_id, Ok(()))))),
            agent_scope_thread_id: None,
            on_incoming_request: flavor.prompt_inactivity_timeout.map(|_| {
                let requests = Arc::clone(agent_requests);
                let track: AcpCallback<super::AcpIncomingRequest> = Arc::new(move |request| {
                    lock(&requests).insert(request.request_id);
                    Box::pin(std::future::ready(()))
                });
                track
            }),
        }
    }

    /// The shared body of `onOutgoingResponse` and `onOutgoingResponseFailure`.
    async fn settle_native_response(
        &self,
        runtime_generation: u64,
        request_id: &str,
        result: Result<(), AcpError>,
    ) {
        let entry = self.with_state(|state| {
            let entries = &mut state.native_response_acknowledgements;
            entries
                .get(request_id)
                .is_some_and(|entry| entry.generation == runtime_generation)
                .then(|| entries.remove(request_id))
                .flatten()
        });
        let event_type = match entry {
            Some(entry) => {
                entry.acknowledgement.succeed(result);
                "removed"
            }
            None => "late_noop",
        };
        self.emit_native_response_lifecycle(event_type, Some(runtime_generation), Some(request_id))
            .await;
    }

    /// The finalizer that closes the current `runtimeScope` with the session. It holds the
    /// session strongly until the session scope closes.
    pub async fn add_runtime_scope_finalizer(self: &Arc<Self>) {
        let session = Arc::clone(self);
        self.session_scope
            .add_finalizer(async move {
                if let Some(scope) = session.with_state(|state| state.runtime_scope.clone()) {
                    scope.close().await;
                }
            })
            .await;
    }

    /// `emitProviderRetry`.
    pub fn emit_provider_retry(&self, context: &AcpTurnRef, status: RetryTurnItemStatus) {
        let now = self.now();
        let mut turn = lock(context);
        let Some(retry) = &turn.provider_retry else {
            return;
        };
        let turn_item = make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
            id: None,
            driver: self.driver(),
            thread_id: &turn.input.thread_id,
            run_id: Some(&turn.input.run_id),
            node_id: Some(&turn.input.root_node_id),
            provider_thread_id: turn.input.provider_thread["id"]
                .as_str()
                .unwrap_or_default(),
            provider_turn_id: &turn.provider_turn_id,
            item_ordinal: retry.item_ordinal,
            failure: &retry.failure,
            retry: &retry.retry,
            status,
            started_at: &retry.started_at,
            updated_at: &now,
        });
        if !matches!(status, RetryTurnItemStatus::Running) {
            turn.provider_retry = None;
        }
        drop(turn);
        self.emit_turn_item(turn_item);
    }

    /// `reportProviderRetry`.
    pub fn report_provider_retry(&self, session_id: &str, failure: OrchestrationV2ProviderFailure) {
        let now = self.now();
        let context = self.with_state(|state| {
            if state.stopped_run_quarantine {
                None
            } else {
                state.active_turn.clone()
            }
        });
        let Some(context) = context else {
            return;
        };
        {
            let mut turn = lock(&context);
            if turn.finalized || turn.interrupted || turn.native_thread_id != session_id {
                return;
            }
            let (attempt, started_at, item_ordinal) = match &turn.provider_retry {
                Some(previous) => (
                    previous.retry.attempt,
                    previous.started_at.clone(),
                    previous.item_ordinal,
                ),
                None => {
                    let item = format!("terminal-failure:{}", turn.provider_turn_id);
                    (0, now, resolve_item_ordinal(&mut turn, &item))
                }
            };
            turn.provider_retry = Some(AcpActiveProviderRetry {
                failure,
                retry: OrchestrationV2ProviderRetry {
                    attempt: attempt + 1,
                    max_attempts: None,
                    retry_delay_ms: None,
                },
                started_at,
                item_ordinal,
            });
        }
        self.emit_provider_retry(&context, RetryTurnItemStatus::Running);
    }

    /// `captureProposedPlan`.
    pub fn capture_proposed_plan(&self, plan_markdown: &str) {
        let Some(context) = self.active_turn() else {
            return;
        };
        let markdown = js_trim(plan_markdown);
        if markdown.is_empty() {
            return;
        }
        let driver = self.driver();
        let (thread_id, run_id, native_turn_id) = {
            let turn = lock(&context);
            (
                turn.input.thread_id.clone(),
                turn.input.run_id.clone(),
                turn.native_turn_id.clone(),
            )
        };
        let plan_id = self.with_state(|state| {
            let previous = state
                .last_captured_proposed_plan
                .as_ref()
                .filter(|previous| previous.native_turn_id == native_turn_id);
            if previous.is_some_and(|previous| previous.markdown == markdown) {
                return None;
            }
            let plan_id = match previous {
                Some(previous) => previous.plan_id.clone(),
                None => self.id_allocator.allocate_plan(&thread_id, &run_id, driver),
            };
            state.last_captured_proposed_plan = Some(AcpCapturedProposedPlan {
                native_turn_id: native_turn_id.clone(),
                markdown: markdown.to_owned(),
                plan_id: plan_id.clone(),
            });
            Some(plan_id)
        });
        let Some(plan_id) = plan_id else {
            return;
        };
        let native_item_id = format!("{native_turn_id}:proposed-plan");
        let now = self.now();
        let node_id = self
            .id_allocator
            .node_from_provider_item(driver, &native_item_id);
        let turn_item_id = self
            .id_allocator
            .turn_item_from_provider_item(driver, &native_item_id);
        let native_item_ref =
            json!({ "driver": driver, "nativeId": native_item_id, "strength": "weak" });
        let mut turn = lock(&context);
        let ordinal = resolve_item_ordinal(&mut turn, &native_item_id);
        self.emit_node(json!({
            "id": node_id,
            "threadId": thread_id,
            "runId": run_id,
            "parentNodeId": turn.input.root_node_id,
            "rootNodeId": turn.input.root_node_id,
            "kind": "plan",
            "status": "completed",
            "countsForRun": false,
            "providerThreadId": turn.input.provider_thread["id"],
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": turn.started_at,
            "completedAt": now,
        }));
        self.emit_provider_event(ProviderAdapterV2Event::PlanUpdated(PlanUpdated {
            driver: driver.to_owned(),
            plan: json!({
                "id": plan_id,
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": node_id,
                "kind": "proposed_plan",
                "status": "completed",
                "markdown": markdown,
            }),
        }));
        self.emit_turn_item(json!({
            "id": turn_item_id,
            "threadId": thread_id,
            "runId": run_id,
            "nodeId": node_id,
            "providerThreadId": turn.input.provider_thread["id"],
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "completed",
            "title": null,
            "startedAt": turn.started_at,
            "completedAt": now,
            "updatedAt": now,
            "type": "proposed_plan",
            "planId": plan_id,
            "markdown": markdown,
            "streaming": false,
        }));
    }

    /// `lastProposedPlanMarkdown`.
    pub fn last_proposed_plan_markdown(&self) -> Option<String> {
        self.with_state(|state| {
            let context = lock(state.active_turn.as_ref()?);
            state
                .last_captured_proposed_plan
                .as_ref()
                .filter(|previous| previous.native_turn_id == context.native_turn_id)
                .map(|previous| previous.markdown.clone())
        })
    }

    /// `rememberSnapshotMessage`; `message` is an `OrchestrationV2ConversationMessage`.
    pub fn remember_snapshot_message(&self, message: Value) {
        let key = message["id"].as_str().unwrap_or_default().to_owned();
        self.with_state(|state| {
            if !state.snapshot.messages.contains_key(&key) {
                state.snapshot.order.push(key.clone());
            }
            state.snapshot.messages.insert(key, message);
        });
    }

    /// `emitTextSegment`: emits the stream's current segment. A `flush_of` call is a delayed
    /// flush: it emits only while that segment is still current and has unsent text. The permit
    /// keeps a flush from landing after the segment's completed snapshot.
    pub async fn emit_text_segment(
        &self,
        context: &AcpTurnRef,
        kind: AcpTextKind,
        completed: bool,
        flush_of: Option<&AcpTextSegmentRef>,
    ) {
        let _permit = self.text_emission_permit.take().await;
        let ids = self.item_ids();
        let now = self.now();
        let driver = self.driver();
        let mut turn = lock(context);
        let Some(segment) = text_stream_for(&mut turn, kind).current.clone() else {
            return;
        };
        let (native_item_id, text, started_at, emits_node) = {
            let mut current = lock(&segment);
            if flush_of.is_some_and(|flush| !Arc::ptr_eq(flush, &segment) || !current.dirty) {
                return;
            }
            // The node carries no text, so it changes only when the segment opens and when it
            // completes.
            let emits_node = completed || !current.emitted;
            current.emitted = true;
            current.dirty = false;
            (
                current.native_item_id.clone(),
                current.text.clone(),
                current.started_at.clone(),
                emits_node,
            )
        };
        let ordinal = resolve_item_ordinal(&mut turn, &native_item_id);
        let node_id = ids.node(&native_item_id);
        let provider_thread_id = &turn.input.provider_thread["id"];
        let status = if completed { "completed" } else { "running" };
        let completed_at = completed.then_some(&now);
        let native_item_ref =
            json!({ "driver": driver, "nativeId": native_item_id, "strength": "weak" });
        if kind != AcpTextKind::User && emits_node {
            self.emit_node(json!({
                "id": node_id,
                "threadId": turn.input.thread_id,
                "runId": turn.input.run_id,
                "parentNodeId": turn.input.root_node_id,
                "rootNodeId": turn.input.root_node_id,
                "kind": if kind == AcpTextKind::Assistant { "assistant_message" } else { "reasoning" },
                "status": status,
                "countsForRun": false,
                "providerThreadId": provider_thread_id,
                "providerTurnId": turn.provider_turn_id,
                "nativeItemRef": native_item_ref,
                "runtimeRequestId": null,
                "checkpointScopeId": null,
                "startedAt": started_at,
                "completedAt": completed_at,
            }));
        }
        let item_node_id = if kind == AcpTextKind::User {
            &turn.input.root_node_id
        } else {
            &node_id
        };
        let mut turn_item = json!({
            "id": ids.turn_item(&native_item_id),
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": item_node_id,
            "providerThreadId": provider_thread_id,
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": status,
            "title": null,
            "startedAt": started_at,
            "completedAt": completed_at,
            "updatedAt": now,
            "text": text,
        });
        if kind == AcpTextKind::Reasoning {
            turn_item["type"] = json!("reasoning");
            turn_item["streaming"] = json!(!completed);
            self.emit_turn_item(turn_item);
            return;
        }
        let message_id = ids.message(&native_item_id);
        turn_item["messageId"] = json!(message_id);
        if kind == AcpTextKind::User {
            turn_item["createdBy"] = json!("user");
            turn_item["creationSource"] = json!("provider");
            turn_item["type"] = json!("user_message");
            turn_item["inputIntent"] = json!("turn_start");
            turn_item["attachments"] = json!([]);
        } else {
            turn_item["type"] = json!("assistant_message");
            turn_item["streaming"] = json!(!completed);
        }
        let message = json!({
            "createdBy": if kind == AcpTextKind::User { "user" } else { "agent" },
            "creationSource": "provider",
            "id": message_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": item_node_id,
            "role": kind.as_str(),
            "text": text,
            "attachments": [],
            "streaming": !completed,
            "createdAt": started_at,
            "updatedAt": now,
        });
        self.emit_message(message.clone());
        self.emit_turn_item(turn_item);
        drop(turn);
        if completed {
            self.remember_snapshot_message(message);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use super::super::acp_completed_turn_should_terminalize_tool::AcpNativeChildSession;
    use super::super::acp_model_selection_error::AcpClientFileSystem;
    use super::super::acp_negotiated_flag::{AcpAdapterV2ClientTerminals, AcpAdapterV2TestHooks};
    use super::super::acp_runtime::AcpSharedProcessPool;
    use super::super::acp_session_scope::AcpScope;
    use super::super::acp_session_test_support::{TestSession, subagent, turn};
    use super::super::node_status::{AcpDeferred, AcpTurnTool, ActiveTextSegment};
    use super::super::{AcpAdapterV2NativeLogging, AcpIncomingRequest, AcpProtocolLogging};
    use super::*;
    use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};

    fn activate(test: &TestSession) -> AcpTurnRef {
        let context = turn();
        test.session
            .with_state(|state| state.active_turn = Some(Arc::clone(&context)));
        context
    }

    fn requests(ids: &[&str]) -> AcpOpenAgentRequests {
        Arc::new(Mutex::new(ids.iter().map(|id| (*id).to_owned()).collect()))
    }

    fn tool(turn: &AcpTurnRef, id: &str, status: AcpToolCallStatus) {
        lock(turn).tool_state.tools.insert(
            id.to_owned(),
            AcpTurnTool {
                call: AcpToolCallState {
                    tool_call_id: id.to_owned(),
                    kind: None,
                    title: None,
                    status: Some(status),
                    command: None,
                    detail: None,
                    data: serde_json::Map::new(),
                },
                background_command_task_id: None,
            },
        );
    }

    #[tokio::test]
    async fn a_closed_request_of_the_live_runtime_is_progress() {
        let test = TestSession::open(|flavor| {
            flavor.prompt_inactivity_timeout = Some(Duration::from_secs(60));
        })
        .await;
        let context = activate(&test);
        let (live, old) = (requests(&["a"]), requests(&["a"]));
        test.session
            .with_state(|state| state.open_agent_requests = Arc::clone(&live));
        test.host.advance(Duration::from_millis(5));
        test.session.close_agent_request(&old, "a");
        test.session.close_agent_request(&live, "unknown");
        assert_eq!(lock(&context).last_progress_at, 0);
        test.session.close_agent_request(&live, "a");
        assert_eq!(lock(&context).last_progress_at, 5);
        assert!(lock(&old).is_empty());
    }

    #[tokio::test]
    async fn a_termination_of_an_old_runtime_changes_nothing() {
        let test = TestSession::open(|_| {}).await;
        test.session
            .handle_runtime_termination_at_generation(9)
            .await;
        assert!(
            !test
                .session
                .with_state(|state| state.runtime_restart_required)
        );
    }

    #[tokio::test]
    async fn a_termination_fails_a_turn_held_open_for_a_tool() {
        let test = TestSession::open(|flavor| {
            flavor.tool_outlives_prompt = Some(Arc::new(|_| true));
        })
        .await;
        let terminate = || test.session.handle_runtime_termination_at_generation(0);
        terminate().await;
        assert!(
            test.session
                .with_state(|state| state.runtime_restart_required)
        );
        let context = activate(&test);
        terminate().await;
        lock(&context).prompt_settled = true;
        lock(&context).finalized = true;
        terminate().await;
        assert_eq!(test.parts.calls(), Vec::<&str>::new());

        lock(&context).finalized = false;
        test.parts.queue("has_deferred_background_work", false);
        terminate().await;
        assert_eq!(test.parts.take_calls(), ["has_deferred_background_work"]);

        tool(&context, "running", AcpToolCallStatus::InProgress);
        tool(&context, "done", AcpToolCallStatus::Completed);
        tool(&context, "waiting", AcpToolCallStatus::RequiresAction);
        tool(&context, "pending", AcpToolCallStatus::Pending);
        test.parts.queue("has_deferred_background_work", true);
        terminate().await;
        assert_eq!(
            test.parts.take_calls(),
            [
                "has_deferred_background_work",
                "emit_tool",
                "emit_tool",
                "emit_tool",
                "finalize_turn"
            ]
        );
    }

    #[tokio::test]
    async fn a_termination_leaves_an_open_prompt_to_its_own_failure() {
        let test = TestSession::open(|_| {}).await;
        lock(&activate(&test)).prompt_settled = true;
        test.session
            .handle_runtime_termination_at_generation(0)
            .await;
        assert_eq!(test.parts.calls(), Vec::<&str>::new());
    }

    #[tokio::test]
    async fn a_termination_ends_all_work_of_a_session_that_reports_its_state() {
        let test = TestSession::open(|_| {}).await;
        let context = activate(&test);
        let child = |status, task: Option<&str>| {
            let subagent = task.map(|status| {
                let subagent = subagent();
                lock(&subagent).task["status"] = json!(status);
                subagent
            });
            Arc::new(Mutex::new(AcpNativeChildSession {
                parent_session_id: None,
                status,
                result: Some("kept".to_owned()),
                delegation_id: None,
                prompt: String::new(),
                subagent,
                owner: None,
                pending: vec![],
            }))
        };
        let children = [
            child(AcpChildSessionStatus::Running, Some("running")),
            child(AcpChildSessionStatus::Completed, Some("completed")),
            child(AcpChildSessionStatus::Completed, Some("running")),
            child(AcpChildSessionStatus::Running, None),
        ];
        test.session.with_state(|state| {
            state.follows_agent_work_state = true;
            for (index, child) in children.iter().enumerate() {
                state
                    .native_children
                    .insert(index.to_string(), Arc::clone(child));
            }
            state.agent_requests.insert(1);
            state.wake_buffer.push(json!({}));
            state.continuation_requested = true;
        });
        test.session
            .handle_runtime_termination_at_generation(0)
            .await;
        assert_eq!(
            children.map(|child| {
                let child = lock(&child);
                (child.status, child.result.clone())
            }),
            [
                (AcpChildSessionStatus::Failed, None),
                (AcpChildSessionStatus::Completed, Some("kept".to_owned())),
                (AcpChildSessionStatus::Completed, None),
                (AcpChildSessionStatus::Failed, None),
            ]
        );
        test.session.with_state(|state| {
            assert_eq!(
                state.agent_work,
                Some(
                    json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "error"})
                )
            );
            assert!(state.agent_requests.is_empty() && state.wake_buffer.is_empty());
            assert!(!state.continuation_requested);
        });
        assert_eq!(
            test.parts.take_calls(),
            [
                "publish_native_child_status",
                "publish_native_child_status",
                "cancel_pending_runtime_requests",
                "terminalize_open_foreground_tools",
                "finalize_turn"
            ]
        );
        lock(&context).interrupted = true;
        test.session
            .with_state(|state| state.native_children.clear());
        test.session
            .handle_runtime_termination_at_generation(0)
            .await;
        assert_eq!(
            test.parts.take_calls(),
            ["cancel_pending_runtime_requests", "finalize_turn"]
        );
        test.session.with_state(|state| state.active_turn = None);
        test.session
            .handle_runtime_termination_at_generation(0)
            .await;
        assert_eq!(test.parts.take_calls(), ["cancel_pending_runtime_requests"]);
    }

    fn mcp_context() -> AcpMcpContext {
        AcpMcpContext {
            servers: vec![json!("stdio")],
            acp_servers: vec![json!("acp")],
            http_servers: vec![json!("http")],
            process_environment: Some([("TOKEN".to_owned(), "x".to_owned())].into()),
            endpoint: None,
            authorization: None,
        }
    }

    // AcpAdapterV2.test.ts:4846, the default
    #[tokio::test]
    async fn builds_the_smallest_runtime_input() {
        let test =
            TestSession::open_with(|_| {}, |input| input.input.runtime_policy.cwd = None).await;
        let input = test
            .session
            .make_runtime_input(1, &requests(&[]), &mcp_context(), None, None);
        assert_eq!(input.cwd, "/process");
        assert_eq!(input.model_selection.model, "model");
        assert_eq!(input.extra_roots, None);
        assert_eq!(input.mcp_servers, [json!("stdio")]);
        assert_eq!(input.acp_mcp_servers, Some(vec![json!("acp")]));
        assert_eq!(input.http_mcp_servers, Some(vec![json!("http")]));
        assert_eq!(input.process_environment, mcp_context().process_environment);
        assert!(input.shared_processes.is_none() && input.resume_session_id.is_none());
        assert_eq!(input.interrupt_prompt_on_cancel, Some(false));
        assert_eq!(
            input.client_capabilities,
            Some(json!({
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
                "elicitation": { "form": {} },
            }))
        );
        assert_eq!(
            (
                input.client_info.name.as_str(),
                input.client_info.version.as_str()
            ),
            ("t3-code", "0.0.0")
        );
        assert!(input.on_incoming_request.is_none() && input.request_logger.is_none());
        assert_eq!(
            (
                input.protocol_logging.log_incoming,
                input.protocol_logging.log_outgoing
            ),
            (Some(false), Some(false))
        );
    }

    struct Pool;

    impl AcpSharedProcessPool for Pool {
        fn can_join(&self, _key: &str, _cwd: &str) -> bool {
            true
        }
    }

    // AcpAdapterV2.test.ts:4846, the explicit logger
    #[tokio::test]
    async fn builds_the_fullest_runtime_input() {
        let test = TestSession::open_with(
            |flavor| {
                flavor.interrupt_prompt_on_cancel = Some(true);
                flavor.on_url_elicitation = Some(Arc::new(|_| Box::pin(std::future::ready(true))));
                flavor.client_capabilities_meta = Some(json!({ "x": 1 }));
                flavor.prompt_inactivity_timeout = Some(Duration::from_secs(1));
                let file =
                    |_: Value, _: Option<String>| -> futures::future::BoxFuture<'static, _> {
                        Box::pin(std::future::ready(Ok(Value::Null)))
                    };
                let read_file = |_: Value,
                                 _: Option<String>,
                                 _: Vec<String>|
                 -> futures::future::BoxFuture<'static, _> {
                    Box::pin(std::future::ready(Ok(Value::Null)))
                };
                flavor.client_file_system = Some(AcpClientFileSystem {
                    read_text_file: Arc::new(read_file),
                    write_text_file: Some(Arc::new(file)),
                });
            },
            |input| {
                input.shared_processes = Some(Arc::new(Pool));
                input.options.client_terminals = Some(AcpAdapterV2ClientTerminals::default());
                input.options.native_logging = Some(Arc::new(|thread_id| {
                    assert_eq!(thread_id, "thread");
                    AcpAdapterV2NativeLogging {
                        request_logger: Some(Arc::new(|_| Box::pin(std::future::ready(())))),
                        protocol_logging: Some(AcpProtocolLogging {
                            log_incoming: Some(true),
                            ..AcpProtocolLogging::default()
                        }),
                    }
                }));
                input.input.runtime_policy.cwd = Some("/work".to_owned());
                input.input.runtime_policy.workspace = Some(
                    serde_json::from_value(json!({
                        "folders": [{ "name": "work", "path": "/work", "isGitRepository": true }],
                        "extraRoots": ["/extra"],
                    }))
                    .unwrap(),
                );
            },
        )
        .await;
        let open = requests(&[]);
        let input = test.session.make_runtime_input(
            1,
            &open,
            &mcp_context(),
            Some("resumed".to_owned()),
            None,
        );
        assert_eq!(input.cwd, "/work");
        assert_eq!(input.extra_roots, Some(vec!["/extra".to_owned()]));
        assert!(input.shared_processes.is_some() && input.process_environment.is_none());
        assert_eq!(input.resume_session_id.as_deref(), Some("resumed"));
        assert_eq!(input.interrupt_prompt_on_cancel, Some(true));
        assert_eq!(
            input.client_capabilities,
            Some(json!({
                "fs": { "readTextFile": true, "writeTextFile": true },
                "terminal": true,
                "elicitation": { "form": {}, "url": {} },
                "_meta": { "x": 1 },
            }))
        );
        assert!(input.request_logger.is_some());
        assert_eq!(input.protocol_logging.log_incoming, Some(true));
        (input.on_incoming_request.unwrap())(AcpIncomingRequest {
            request_id: "a".to_owned(),
            method: "fs/read_text_file".to_owned(),
            payload: Value::Null,
        })
        .await;
        assert!(lock(&open).contains("a"));
    }

    #[tokio::test]
    async fn settles_a_response_of_its_own_generation_only() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::clone(&log);
        let test = TestSession::open_with(
            |_| {},
            |input| {
                input.options.test_hooks = Some(AcpAdapterV2TestHooks {
                    on_native_response_lifecycle: Some(Arc::new(move |event| {
                        lock(&events).push(event.event_type);
                        Box::pin(std::future::ready(()))
                    })),
                    ..AcpAdapterV2TestHooks::default()
                });
            },
        )
        .await;
        let open = requests(&["a", "b", "c"]);
        let input = test
            .session
            .make_runtime_input(1, &open, &mcp_context(), None, None);
        let acknowledgements = [AcpDeferred::new(), AcpDeferred::new(), AcpDeferred::new()];
        for ((generation, id), acknowledgement) in [(1, "a"), (1, "b"), (2, "c")]
            .into_iter()
            .zip(&acknowledgements)
        {
            test.session
                .register_native_response_acknowledgement(generation, id, acknowledgement.clone())
                .await;
        }
        lock(&log).clear();
        let sent = input.on_outgoing_response.unwrap();
        let failed = input.on_outgoing_response_failure.unwrap();
        let error = AcpError::invalid_params("closed");
        sent("a".to_owned()).await;
        failed(super::super::AcpOutgoingResponseFailure {
            request_id: "b".to_owned(),
            error: error.clone(),
        })
        .await;
        sent("c".to_owned()).await;
        sent("a".to_owned()).await;
        assert_eq!(
            acknowledgements.map(|acknowledgement| acknowledgement.poll()),
            [Some(Ok(())), Some(Err(error)), None]
        );
        assert_eq!(
            *lock(&log),
            ["removed", "removed", "late_noop", "late_noop"]
        );
        assert!(lock(&open).is_empty());
    }

    #[tokio::test]
    async fn a_termination_clears_the_runtimes_requests_first() {
        let test = TestSession::open(|_| {}).await;
        let open = requests(&["a"]);
        let input = test
            .session
            .make_runtime_input(0, &open, &mcp_context(), None, None);
        (input.on_termination)(AcpError::invalid_params("gone")).await;
        assert!(lock(&open).is_empty());
        assert!(
            test.session
                .with_state(|state| state.runtime_restart_required)
        );

        let (open, seen) = (requests(&["a"]), Arc::new(Mutex::new(None)));
        let (requests, result) = (Arc::clone(&open), Arc::clone(&seen));
        let input = test.session.make_runtime_input(
            0,
            &open,
            &mcp_context(),
            None,
            Some(Arc::new(move |error| {
                *lock(&result) = Some((lock(&requests).len(), error.error_message));
                Box::pin(std::future::ready(()))
            })),
        );
        (input.on_termination)(AcpError::invalid_params("gone")).await;
        assert_eq!(*lock(&seen), Some((0, "gone".to_owned())));
    }

    #[tokio::test]
    async fn the_session_scope_closes_the_runtime_scope() {
        let test = TestSession::open(|_| {}).await;
        test.session.add_runtime_scope_finalizer().await;
        let scope = AcpScope::make();
        test.session
            .with_state(|state| state.runtime_scope = Some(scope.clone()));
        test.session.session_scope.close().await;
        assert!(scope.is_closed());
    }

    #[tokio::test]
    async fn ordinals_count_up_once_per_item() {
        let context = turn();
        let mut context = lock(&context);
        let ordinals = ["a", "b", "a"].map(|id| resolve_item_ordinal(&mut context, id));
        assert_eq!(ordinals, [201, 202, 201]);
        let subagent = subagent();
        let mut subagent = lock(&subagent);
        let ordinals = ["a", "b", "a"].map(|id| resolve_subagent_child_ordinal(&mut subagent, id));
        assert_eq!(ordinals, [101, 102, 101]);
    }

    #[tokio::test]
    async fn reports_a_provider_retry_until_it_ends() {
        let mut test = TestSession::open(|_| {}).await;
        let report = |test: &TestSession, session_id: &str| {
            test.session
                .report_provider_retry(session_id, transport_failure());
        };
        report(&test, "root");
        let context = activate(&test);
        report(&test, "other");
        for (finalized, interrupted) in [(true, false), (false, true)] {
            let mut turn = lock(&context);
            (turn.finalized, turn.interrupted) = (finalized, interrupted);
            drop(turn);
            report(&test, "root");
        }
        lock(&context).interrupted = false;
        test.session
            .with_state(|state| state.stopped_run_quarantine = true);
        report(&test, "root");
        test.session
            .emit_provider_retry(&context, RetryTurnItemStatus::Completed);
        assert_eq!(test.drain(), Vec::<Value>::new());

        test.session
            .with_state(|state| state.stopped_run_quarantine = false);
        report(&test, "root");
        test.host.advance(Duration::from_millis(1));
        report(&test, "root");
        test.session
            .emit_provider_retry(&context, RetryTurnItemStatus::Completed);
        assert!(lock(&context).provider_retry.is_none());
        let items: Vec<Value> = test
            .drain()
            .into_iter()
            .map(|event| {
                let item = &event["turnItem"];
                json!([
                    event["type"],
                    item["ordinal"],
                    item["status"],
                    item["retry"]["attempt"],
                    item["startedAt"],
                    item["updatedAt"],
                ])
            })
            .collect();
        let (start, later) = ("1970-01-01T00:00:00.000Z", "1970-01-01T00:00:00.001Z");
        assert_eq!(
            items,
            [
                json!(["turn_item.updated", 201, "running", 1, start, start]),
                json!(["turn_item.updated", 201, "running", 2, start, later]),
                json!(["turn_item.updated", 201, "completed", 2, start, later]),
            ]
        );
    }

    #[tokio::test]
    async fn captures_a_proposed_plan_once_per_change() {
        let mut test = TestSession::open(|_| {}).await;
        test.session.capture_proposed_plan("Plan");
        assert_eq!(test.session.last_proposed_plan_markdown(), None);
        let context = activate(&test);
        assert_eq!(test.session.last_proposed_plan_markdown(), None);
        test.session.capture_proposed_plan("  \n");
        assert_eq!(test.drain(), Vec::<Value>::new());

        test.session.capture_proposed_plan(" Plan \n");
        test.session.capture_proposed_plan("Plan");
        let events = test.drain();
        let time = "1970-01-01T00:00:00.000Z";
        let reference = json!({ "driver": "test", "nativeId": "native-turn:proposed-plan", "strength": "weak" });
        assert_eq!(
            events,
            [
                json!({
                    "type": "node.updated",
                    "driver": "test",
                    "node": {
                        "id": "node:native-turn:proposed-plan",
                        "threadId": "thread",
                        "runId": "run",
                        "parentNodeId": "root-node",
                        "rootNodeId": "root-node",
                        "kind": "plan",
                        "status": "completed",
                        "countsForRun": false,
                        "providerThreadId": "provider-thread",
                        "providerTurnId": "provider-turn",
                        "nativeItemRef": reference,
                        "runtimeRequestId": null,
                        "checkpointScopeId": null,
                        "startedAt": time,
                        "completedAt": time,
                    },
                }),
                json!({
                    "type": "plan.updated",
                    "driver": "test",
                    "plan": {
                        "id": "plan:run",
                        "threadId": "thread",
                        "runId": "run",
                        "nodeId": "node:native-turn:proposed-plan",
                        "kind": "proposed_plan",
                        "status": "completed",
                        "markdown": "Plan",
                    },
                }),
                json!({
                    "type": "turn_item.updated",
                    "driver": "test",
                    "turnItem": {
                        "id": "item:native-turn:proposed-plan",
                        "threadId": "thread",
                        "runId": "run",
                        "nodeId": "node:native-turn:proposed-plan",
                        "providerThreadId": "provider-thread",
                        "providerTurnId": "provider-turn",
                        "nativeItemRef": reference,
                        "parentItemId": null,
                        "ordinal": 201,
                        "status": "completed",
                        "title": null,
                        "startedAt": time,
                        "completedAt": time,
                        "updatedAt": time,
                        "type": "proposed_plan",
                        "planId": "plan:run",
                        "markdown": "Plan",
                        "streaming": false,
                    },
                }),
            ]
        );
        assert_eq!(
            test.session.last_proposed_plan_markdown().as_deref(),
            Some("Plan")
        );
        test.session.with_state(|state| {
            state.last_captured_proposed_plan.as_mut().unwrap().plan_id = "first".to_owned();
        });
        test.session.capture_proposed_plan("Changed");
        assert_eq!(test.drain()[1]["plan"]["id"], "first");
        lock(&context).native_turn_id = "next-turn".to_owned();
        assert_eq!(test.session.last_proposed_plan_markdown(), None);
        test.session.capture_proposed_plan("Changed");
        assert_eq!(test.drain()[1]["plan"]["id"], "plan:run");
    }

    fn segment(context: &AcpTurnRef, kind: AcpTextKind, text: &str) -> AcpTextSegmentRef {
        let segment = Arc::new(Mutex::new(ActiveTextSegment {
            native_item_id: format!("s-{}", kind.as_str()),
            started_at: "1970-01-01T00:00:00.000Z".to_owned(),
            source_message_id: None,
            text: text.to_owned(),
            emitted: false,
            dirty: false,
        }));
        text_stream_for(&mut lock(context), kind).current = Some(Arc::clone(&segment));
        segment
    }

    #[tokio::test]
    async fn emits_an_assistant_segment_and_remembers_the_finished_message() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        let emit = |completed, flush_of| {
            test.session
                .emit_text_segment(&context, AcpTextKind::Assistant, completed, flush_of)
        };
        emit(false, None).await;
        let current = segment(&context, AcpTextKind::Assistant, "Hi");
        let replaced = Arc::new(Mutex::new(lock(&current).clone()));
        emit(false, None).await;
        emit(false, Some(&current)).await;
        lock(&current).dirty = true;
        lock(&replaced).dirty = true;
        emit(false, Some(&replaced)).await;
        emit(false, Some(&current)).await;
        assert!(!lock(&current).dirty);
        assert!(
            test.session
                .with_state(|state| state.snapshot.order.is_empty())
        );
        test.host.advance(Duration::from_millis(1));
        emit(true, None).await;
        test.session.with_state(|state| {
            assert_eq!(state.snapshot.order, ["message:s-assistant"]);
            assert_eq!(
                state.snapshot.messages["message:s-assistant"]["streaming"],
                false
            );
        });
        let events = test.drain();
        assert_eq!(
            events
                .iter()
                .map(|event| event["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "node.updated",
                "message.updated",
                "turn_item.updated",
                "message.updated",
                "turn_item.updated",
                "node.updated",
                "message.updated",
                "turn_item.updated",
            ]
        );
        let (start, end) = ("1970-01-01T00:00:00.000Z", "1970-01-01T00:00:00.001Z");
        let reference = json!({ "driver": "test", "nativeId": "s-assistant", "strength": "weak" });
        assert_eq!(
            (
                &events[0]["node"]["status"],
                &events[0]["node"]["completedAt"]
            ),
            (&json!("running"), &Value::Null)
        );
        assert_eq!(
            events[5]["node"],
            json!({
                "id": "node:s-assistant",
                "threadId": "thread",
                "runId": "run",
                "parentNodeId": "root-node",
                "rootNodeId": "root-node",
                "kind": "assistant_message",
                "status": "completed",
                "countsForRun": false,
                "providerThreadId": "provider-thread",
                "providerTurnId": "provider-turn",
                "nativeItemRef": reference,
                "runtimeRequestId": null,
                "checkpointScopeId": null,
                "startedAt": start,
                "completedAt": end,
            })
        );
        assert_eq!(
            events[6]["message"],
            json!({
                "createdBy": "agent",
                "creationSource": "provider",
                "id": "message:s-assistant",
                "threadId": "thread",
                "runId": "run",
                "nodeId": "node:s-assistant",
                "role": "assistant",
                "text": "Hi",
                "attachments": [],
                "streaming": false,
                "createdAt": start,
                "updatedAt": end,
            })
        );
        assert_eq!(
            events[7]["turnItem"],
            json!({
                "id": "item:s-assistant",
                "threadId": "thread",
                "runId": "run",
                "nodeId": "node:s-assistant",
                "providerThreadId": "provider-thread",
                "providerTurnId": "provider-turn",
                "nativeItemRef": reference,
                "parentItemId": null,
                "ordinal": 201,
                "status": "completed",
                "title": null,
                "startedAt": start,
                "completedAt": end,
                "updatedAt": end,
                "type": "assistant_message",
                "messageId": "message:s-assistant",
                "text": "Hi",
                "streaming": false,
            })
        );
    }

    #[tokio::test]
    async fn a_user_segment_hangs_on_the_root_node_and_reasoning_has_no_message() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        segment(&context, AcpTextKind::User, "Go");
        test.session
            .emit_text_segment(&context, AcpTextKind::User, false, None)
            .await;
        let events = test.drain();
        assert_eq!(events.len(), 2);
        assert_eq!(
            (
                &events[0]["message"]["createdBy"],
                &events[0]["message"]["nodeId"]
            ),
            (&json!("user"), &json!("root-node"))
        );
        let item = &events[1]["turnItem"];
        assert_eq!(
            json!([
                item["type"],
                item["createdBy"],
                item["creationSource"],
                item["nodeId"],
                item["inputIntent"],
                item["attachments"],
                item["status"],
                item["completedAt"],
                item.get("streaming"),
            ]),
            json!([
                "user_message",
                "user",
                "provider",
                "root-node",
                "turn_start",
                [],
                "running",
                null,
                null,
            ])
        );

        segment(&context, AcpTextKind::Reasoning, "Hmm");
        test.session
            .emit_text_segment(&context, AcpTextKind::Reasoning, true, None)
            .await;
        let events = test.drain();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["node"]["kind"], "reasoning");
        let item = &events[1]["turnItem"];
        assert_eq!(
            json!([
                item["type"],
                item["text"],
                item["streaming"],
                item["ordinal"],
                item.get("messageId")
            ]),
            json!(["reasoning", "Hmm", false, 202, null])
        );
        assert!(
            test.session
                .with_state(|state| state.snapshot.order.is_empty())
        );
    }
}
