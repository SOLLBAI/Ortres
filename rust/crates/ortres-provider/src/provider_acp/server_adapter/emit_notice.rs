#![allow(dead_code)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `emitNotice` to `bufferPostSettleWake`:
//! notices, plans, loaded history, and what happens to updates that arrive after a turn settled.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::AcpBackgroundTaskStatus;
use super::acp_completed_turn_should_terminalize_tool::AcpLoadingRole;
use super::acp_session::AcpSession;
use super::acp_session_parts::{
    AcpAdapterParts, AcpEmitNoticePart, AcpFinishedBackgroundTool, AcpLateBackgroundMutation,
    AcpNotice, AcpPostSettleWake, AcpSessionRef,
};
use super::acp_session_scope::lock;
use super::close_agent_request::resolve_item_ordinal;
use super::native_child::set_tool_output_text;
use super::node_status::{
    AcpActivePlan, AcpBackgroundCommandStatus, AcpPlanOrigin, AcpProjectedToolStatus, AcpTurnRef,
    acp_post_settle_continuation_offer_evidence, acp_post_settle_monitor_prompt_should_suppress,
    acp_post_settle_wake_evidence, acp_post_settle_wake_should_buffer, tool_status,
};
use crate::acp_session_update::{AcpParsedSessionEvent, AcpPlanUpdate, parse_session_update_event};
use crate::acp_tool_call::AcpToolCallStatus;
use crate::adapter_event::{PlanUpdated, ProviderAdapterV2Event};
use crate::codex_items::non_empty_text;
use crate::provider_core::server_provider_continuation_requests::{
    ClearIfCurrent, DispatchIfCurrent, ProviderContinuationRequest,
};
use crate::provider_failure::encode_uri_component;
use crate::server_notification::{BackgroundWorkReport, background_work_notification};

fn update_kind(notification: &Value) -> &str {
    notification["update"]["sessionUpdate"]
        .as_str()
        .unwrap_or_default()
}

fn is_tool_update(notification: &Value) -> bool {
    matches!(update_kind(notification), "tool_call" | "tool_call_update")
}

fn native_plan_id(update: &AcpPlanUpdate) -> &str {
    match update {
        AcpPlanUpdate::Items { native_plan_id, .. }
        | AcpPlanUpdate::Markdown { native_plan_id, .. }
        | AcpPlanUpdate::File { native_plan_id, .. }
        | AcpPlanUpdate::Unknown { native_plan_id, .. }
        | AcpPlanUpdate::Removed { native_plan_id } => native_plan_id,
    }
}

/// The status, kind and contents of an `OrchestrationV2PlanArtifact`; `None` for a removal, which
/// keeps the latest contents.
fn plan_contents(update: &AcpPlanUpdate) -> Option<Value> {
    let markdown = match update {
        AcpPlanUpdate::Removed { .. } => return None,
        AcpPlanUpdate::Items { plan, .. } => {
            // A cancelled entry is not outstanding work, and plan steps have no cancelled status,
            // so drop it rather than show it as pending.
            let steps: Vec<Value> = plan
                .iter()
                .enumerate()
                .filter(|(_, step)| step.status != "cancelled")
                .map(|(index, step)| {
                    let number = index + 1;
                    json!({
                        "id": format!("acp-step-{number}"),
                        "text": non_empty_text(Some(&step.step), &format!("Step {number}")),
                        "status": match step.status {
                            "inProgress" => "running",
                            "completed" => "completed",
                            _ => "pending",
                        },
                    })
                })
                .collect();
            let completed =
                !plan.is_empty() && steps.iter().all(|step| step["status"] == "completed");
            return Some(json!({
                "status": if completed { "completed" } else { "active" },
                "kind": "todo_list",
                "steps": steps,
            }));
        }
        AcpPlanUpdate::Markdown { markdown, .. } => markdown.clone(),
        AcpPlanUpdate::File { uri, .. } => format!("Plan file: {uri}"),
        AcpPlanUpdate::Unknown { content_type, .. } => {
            format!("[Unsupported ACP plan content: {content_type}]")
        }
    };
    Some(json!({ "status": "active", "kind": "proposed_plan", "markdown": markdown }))
}

impl AcpSession {
    /// `emitNotice`. Notices have no id; each is its own item, numbered by the turn's item count.
    /// A notice is not conversation content, so an open message keeps streaming across it.
    pub fn emit_notice(&self, context: &AcpTurnRef, notice: &AcpNotice) {
        let ids = self.item_ids();
        let now = self.now();
        let mut turn = lock(context);
        let native_item_id = format!(
            "{}:notice:{}",
            turn.native_turn_id,
            turn.item_ordinals.len()
        );
        let ordinal = resolve_item_ordinal(&mut turn, &native_item_id);
        let message = match &notice.description {
            None => notice.title.clone(),
            Some(description) => format!("{}\n\n{description}", notice.title),
        };
        self.emit_turn_item(json!({
            "id": ids.turn_item(&native_item_id),
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": turn.input.root_node_id,
            "providerThreadId": turn.input.provider_thread["id"],
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": {
                "driver": self.driver(),
                "nativeId": native_item_id,
                "strength": "weak",
            },
            "parentItemId": null,
            "ordinal": ordinal,
            "type": "system_notice",
            "status": "completed",
            "title": notice.title,
            "message": message,
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
        }));
    }

    /// `emitPlan`. A session-scoped plan stays on the turn that first reported it.
    pub async fn emit_plan(
        &self,
        context: &AcpTurnRef,
        update: &AcpPlanUpdate,
        session_scoped: bool,
    ) {
        self.close_text_streams(context).await;
        let plans = if session_scoped {
            let native_thread_id = lock(context).native_thread_id.clone();
            self.with_state(|state| {
                Arc::clone(
                    state
                        .plans_by_session_id
                        .entry(native_thread_id)
                        .or_default(),
                )
            })
        } else {
            Arc::clone(&lock(context).plans)
        };
        let ids = self.item_ids();
        let now = self.now();
        let driver = self.driver();
        let native_plan_id = native_plan_id(update);
        let contents = plan_contents(update);
        let mut turn = lock(context);
        let mut plans = lock(&plans);
        let mut state = match plans.get(native_plan_id) {
            Some(existing) => existing.clone(),
            None if contents.is_none() => return,
            None => {
                let native_item_id = format!(
                    "{}:plan:{}",
                    turn.native_turn_id,
                    encode_uri_component(native_plan_id)
                );
                AcpActivePlan {
                    id: self.id_allocator.allocate_plan(
                        &turn.input.thread_id,
                        &turn.input.run_id,
                        driver,
                    ),
                    started_at: now.clone(),
                    origin: AcpPlanOrigin {
                        run_id: turn.input.run_id.clone(),
                        root_node_id: turn.input.root_node_id.clone(),
                        provider_thread_id: turn.input.provider_thread["id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        provider_turn_id: turn.provider_turn_id.clone(),
                        ordinal: resolve_item_ordinal(&mut turn, &native_item_id),
                        native_item_id,
                    },
                    latest: None,
                }
            }
        };
        let origin = &state.origin;
        let node_id = ids.node(&origin.native_item_id);
        let thread_id = &turn.input.thread_id;
        let plan = match contents {
            Some(contents) => {
                let mut plan = json!({
                    "id": state.id,
                    "threadId": thread_id,
                    "runId": origin.run_id,
                    "nodeId": node_id,
                });
                if let (Value::Object(plan), Value::Object(contents)) = (&mut plan, contents) {
                    plan.extend(contents);
                }
                plan
            }
            None => {
                let Some(mut latest) = state.latest.take() else {
                    return;
                };
                latest["status"] = json!("superseded");
                latest
            }
        };
        let ended = plan["status"] == "completed" || plan["status"] == "superseded";
        let is_todo_list = plan["kind"] == "todo_list";
        let status = if ended { "completed" } else { "running" };
        let completed_at = ended.then_some(&now);
        let native_item_ref = json!({
            "driver": driver,
            "nativeId": origin.native_item_id,
            "strength": "weak",
        });
        self.emit_node(json!({
            "id": node_id,
            "threadId": thread_id,
            "runId": origin.run_id,
            "parentNodeId": origin.root_node_id,
            "rootNodeId": origin.root_node_id,
            "kind": if is_todo_list { "todo_list" } else { "plan" },
            "status": status,
            "countsForRun": false,
            "providerThreadId": origin.provider_thread_id,
            "providerTurnId": origin.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": state.started_at,
            "completedAt": completed_at,
        }));
        self.emit_provider_event(ProviderAdapterV2Event::PlanUpdated(PlanUpdated {
            driver: driver.to_owned(),
            plan: plan.clone(),
        }));
        let mut turn_item = json!({
            "id": ids.turn_item(&origin.native_item_id),
            "threadId": thread_id,
            "runId": origin.run_id,
            "nodeId": node_id,
            "providerThreadId": origin.provider_thread_id,
            "providerTurnId": origin.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "parentItemId": null,
            "ordinal": origin.ordinal,
            "status": status,
            "title": null,
            "startedAt": state.started_at,
            "completedAt": completed_at,
            "updatedAt": now,
            "type": plan["kind"],
            "planId": state.id,
        });
        if is_todo_list {
            turn_item["steps"] = plan["steps"].clone();
        } else {
            turn_item["markdown"] = plan["markdown"].clone();
            turn_item["streaming"] = json!(!ended);
        }
        self.emit_turn_item(turn_item);
        state.latest = Some(plan);
        plans.insert(native_plan_id.to_owned(), state);
    }

    /// `appendLoadedHistory`.
    pub fn append_loaded_history(
        &self,
        notification: &Value,
        role: AcpLoadingRole,
        text: &str,
        replace: bool,
    ) {
        if text.is_empty() && !replace {
            return;
        }
        let now = self.now();
        let ids = self.item_ids();
        let session_id = notification["sessionId"].as_str().unwrap_or_default();
        let source_message_id = notification["update"]["messageId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .filter(|_| {
                matches!(
                    update_kind(notification),
                    "user_message_chunk"
                        | "agent_message_chunk"
                        | "agent_thought_chunk"
                        | "user_message"
                        | "agent_message"
                        | "agent_thought"
                )
            });
        let role_name = match role {
            AcpLoadingRole::User => "user",
            AcpLoadingRole::Assistant => "assistant",
            AcpLoadingRole::Thought => "thought",
        };
        let is_user = role == AcpLoadingRole::User;
        self.with_state(|state| {
            let snapshot = &mut state.snapshot;
            let starts_new = snapshot.loading_role != Some(role)
                || (source_message_id.is_some()
                    && snapshot.loading_message_id.as_deref() != source_message_id);
            if starts_new {
                snapshot.loading_index += 1;
            }
            let native_item_id = match source_message_id {
                None => format!(
                    "{session_id}:history:{role_name}:{}",
                    snapshot.loading_index
                ),
                Some(id) => format!("{session_id}:history:{role_name}:message:{id}"),
            };
            let message_id = ids.message(&native_item_id);
            let previous = snapshot.messages.remove(&message_id);
            if previous.is_none() {
                snapshot.order.push(message_id.clone());
            }
            let kept = |key: &str| {
                previous
                    .as_ref()
                    .and_then(|message| message.get(key))
                    .filter(|value| !value.is_null())
                    .cloned()
            };
            let previous_text = previous
                .as_ref()
                .and_then(|message| message["text"].as_str())
                .filter(|_| !replace)
                .unwrap_or_default();
            let message = json!({
                "createdBy": kept("createdBy")
                    .unwrap_or_else(|| json!(if is_user { "user" } else { "agent" })),
                "creationSource": kept("creationSource").unwrap_or_else(|| json!("provider")),
                "id": message_id,
                "threadId": self.input.thread_id,
                "runId": null,
                "nodeId": null,
                "role": if is_user { "user" } else { "assistant" },
                "text": format!("{previous_text}{text}"),
                "attachments": [],
                "streaming": false,
                "createdAt": kept("createdAt").unwrap_or_else(|| json!(now)),
                "updatedAt": now,
            });
            snapshot.messages.insert(message_id.clone(), message);
            if role == AcpLoadingRole::Thought {
                snapshot.reasoning_ids.insert(message_id);
            }
            snapshot.loading_role = Some(role);
            if starts_new || source_message_id.is_some() {
                snapshot.loading_message_id = source_message_id.map(str::to_owned);
            }
        });
    }

    fn clear_continuation(&self, generation: u64) {
        self.with_state(|state| {
            if state.continuation_generation == generation {
                state.continuation_requested = false;
            }
        });
    }

    /// `offerContinuationRun`: asks the orchestrator for a run that ingests the buffered wake.
    pub async fn offer_continuation_run(self: &Arc<Self>) -> bool {
        let Some(offer) = &self.options.continuation_requests else {
            return false;
        };
        let pending = {
            let _permit = self.continuation_permit.take().await;
            self.with_state(|state| {
                if state.continuation_closed
                    || state.stopped_run_quarantine
                    || state.continuation_requested
                {
                    return None;
                }
                let route = state.last_turn_route.clone()?;
                state.continuation_requested = true;
                state.continuation_generation += 1;
                let reports = &mut state.wake_reports;
                reports.offered = reports.reports.keys().map(str::to_owned).collect();
                let reports: Vec<BackgroundWorkReport> =
                    reports.reports.values().cloned().collect();
                Some((route, state.continuation_generation, reports))
            })
        };
        let Some((route, generation, reports)) = pending else {
            return false;
        };
        self.host.log_info(
            "orchestration-v2.acp-wake-turn-detected",
            json!({
                "driver": self.driver(),
                "providerSessionId": self.input.provider_session_id,
                "threadId": route.thread_id,
                "providerThreadId": route.provider_thread_id,
            }),
        );
        let mut request = ProviderContinuationRequest::new(
            route.thread_id,
            route.provider_thread_id,
            self.driver(),
            None,
        );
        request.notification = background_work_notification(&reports);
        request.clear_if_current = Some(self.clear_if_current(generation));
        request.dispatch_if_current = Some(self.dispatch_if_current(generation));
        offer(request).await;
        true
    }

    // The request outlives the session in the queue, so its callbacks hold the session weakly.
    fn clear_if_current(self: &Arc<Self>, generation: u64) -> ClearIfCurrent {
        let session = Arc::downgrade(self);
        Arc::new(move || {
            let session = session.upgrade();
            Box::pin(async move {
                if let Some(session) = session {
                    let _permit = session.continuation_permit.take().await;
                    session.clear_continuation(generation);
                }
            })
        })
    }

    fn dispatch_if_current(self: &Arc<Self>, generation: u64) -> DispatchIfCurrent {
        let session = Arc::downgrade(self);
        Arc::new(move |effect| {
            let session = session.upgrade();
            Box::pin(async move {
                let session = session?;
                let _permit = session.continuation_permit.take().await;
                let (quarantined, current) = session.with_state(|state| {
                    (
                        state.stopped_run_quarantine,
                        state.continuation_requested && state.continuation_generation == generation,
                    )
                });
                if quarantined {
                    session.clear_continuation(generation);
                    return None;
                }
                if !current {
                    return None;
                }
                // Retain the dispatch flag until continuation starts so late frames cannot
                // enqueue duplicates.
                let exit = effect.await;
                if exit.is_err() {
                    session.clear_continuation(generation);
                }
                Some(exit)
            })
        })
    }

    fn offers_continuation(&self, notification: &Value) -> bool {
        let flavor = self.flavor();
        acp_post_settle_continuation_offer_evidence(
            notification,
            flavor.extract_background_tool_mutation.as_ref(),
            flavor.normalize_tool_call.as_ref(),
        )
    }

    /// `applyLateBackgroundMutation`.
    pub async fn apply_late_background_mutation(
        self: &Arc<Self>,
        session_id: &str,
        mutation: &AcpLateBackgroundMutation,
    ) {
        let task_id = mutation.task_id.as_str();
        let already_ended =
            self.with_state(|state| state.ended_background_task_ids.contains_key(task_id));
        self.apply_background_task_mutation_running(task_id, mutation.status);
        if mutation.status == AcpBackgroundTaskStatus::Running {
            if already_ended
                && acp_post_settle_monitor_prompt_should_suppress(Some(mutation.status))
            {
                self.with_state(|state| state.suppress_post_settle_monitor_prompt = true);
            }
            return;
        }
        let wakes = self.with_state(|state| {
            // Only a new terminal may un-suppress output; re-delivery must not revive monitor ACK
            // chatter.
            if !already_ended {
                state.suppress_post_settle_monitor_prompt = false;
            }
            if let Some(turn) = &state.active_turn {
                let turn = lock(turn);
                if !turn.finalized {
                    if !turn.prompt_settled
                        && !state
                            .handled_background_task_ids_in_active_turn
                            .contains(task_id)
                        && turn
                            .tool_call_ids_by_background_task_id
                            .contains_key(task_id)
                    {
                        state
                            .mid_turn_unreported_completed_task_ids
                            .insert(task_id.to_owned());
                    }
                    return Vec::new();
                }
            }
            if state.post_settle_continuation_enabled
                && state.active_session_id.as_deref() == Some(session_id)
                && state.running_background_task_ids.is_empty()
            {
                state.wake_buffer.clone()
            } else {
                Vec::new()
            }
        });
        if wakes.iter().any(|wake| self.offers_continuation(wake)) {
            self.offer_continuation_run().await;
        }
    }

    /// `finishRegisteredBackgroundTool`. Structured task ends are authoritative, but emitting
    /// before prompt settlement marks the result handled and suppresses its continuation.
    pub async fn finish_registered_background_tool(
        self: &Arc<Self>,
        mutation: &AcpFinishedBackgroundTool,
    ) {
        let task_id = mutation.task_id.as_str();
        let Some(context) = self.background_command_turn(task_id) else {
            return;
        };
        let mut tool = {
            let mut turn = lock(&context);
            if !turn.prompt_settled {
                return;
            }
            let tool = turn
                .tool_call_ids_by_background_task_id
                .get(task_id)
                .and_then(|tool_call_id| turn.tool_state.tools.get(tool_call_id));
            let Some(tool) = tool.map(|tool| tool.call.clone()) else {
                return;
            };
            let is_open = matches!(
                tool_status(tool.status),
                AcpProjectedToolStatus::Pending | AcpProjectedToolStatus::Running
            );
            if !is_open && !turn.background_commands.contains_key(task_id) {
                return;
            }
            turn.awaiting_background_hydration.remove(task_id);
            tool
        };
        let (status, projected) = match mutation.status {
            AcpBackgroundCommandStatus::Completed => (
                AcpToolCallStatus::Completed,
                AcpProjectedToolStatus::Completed,
            ),
            AcpBackgroundCommandStatus::Failed => {
                (AcpToolCallStatus::Failed, AcpProjectedToolStatus::Failed)
            }
        };
        tool.status = Some(status);
        if let Some(output) = &mutation.output {
            tool = set_tool_output_text(&tool, output);
        }
        self.parts
            .emit_tool(self, &context, tool, Some(projected), None)
            .await;
        self.parts.rearm_deferred_finalize(self, &context).await;
    }

    /// `projectDetachedBackgroundCommand`: output and replays for a detached command land on its
    /// row, not in the wake buffer.
    pub async fn project_detached_background_command(
        self: &Arc<Self>,
        notification: &Value,
        active: Option<&AcpTurnRef>,
    ) -> bool {
        if !is_tool_update(notification) {
            return false;
        }
        let tool_call_id = notification["update"]["toolCallId"]
            .as_str()
            .unwrap_or_default();
        let in_active_turn = active.is_some_and(|turn| {
            let turn = lock(turn);
            !turn.finalized && turn.tool_state.tools.contains_key(tool_call_id)
        });
        if in_active_turn {
            return false;
        }
        let owner = self.with_state(|state| {
            if notification["sessionId"].as_str() != state.active_session_id.as_deref() {
                return None;
            }
            state
                .detached_background_commands
                .values()
                .find(|turn| {
                    lock(turn)
                        .tool_state
                        .tools
                        .get(tool_call_id)
                        .is_some_and(|tool| tool.background_command_task_id.is_some())
                })
                .cloned()
        });
        let Some(owner) = owner else {
            return false;
        };
        for event in parse_session_update_event(notification).events {
            if let AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. } = event {
                self.parts
                    .emit_tool(self, &owner, tool_call, None, None)
                    .await;
            }
        }
        true
    }

    fn is_task_handled(&self, task_id: &str) -> bool {
        self.with_state(|state| {
            state
                .handled_background_task_ids_in_active_turn
                .contains(task_id)
        })
    }

    /// Applies what a buffered tool update says about background tasks; `true` when the active
    /// turn already handled one of them.
    fn track_wake_tools(&self, notification: &Value) -> bool {
        self.track_running_background_tools(notification);
        let flavor = self.flavor();
        let mut already_handled = false;
        // Long-timeout get_command_or_subagent_output consumption ends with TaskOutput alone.
        for event in parse_session_update_event(notification).events {
            let AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. } = event else {
                continue;
            };
            let tool_call = match &flavor.normalize_tool_call {
                Some(normalize) => normalize(&tool_call),
                None => tool_call,
            };
            let plan = flavor
                .extract_proposed_plan_markdown
                .as_ref()
                .and_then(|extract| extract(&tool_call));
            if let Some(plan) = plan.filter(|plan| !plan.is_empty()) {
                self.capture_proposed_plan(&plan);
            }
            let task_id = flavor
                .extract_background_task_id
                .as_ref()
                .and_then(|extract| extract(&tool_call));
            already_handled |= task_id.is_some_and(|task_id| self.is_task_handled(&task_id));
            if let Some(extract) = &flavor.extract_background_task_completion {
                for completion in extract(&tool_call) {
                    already_handled |= self.is_task_handled(&completion.task_id);
                    self.apply_background_task_mutation_running(
                        &completion.task_id,
                        completion.status,
                    );
                }
            }
        }
        already_handled
    }

    /// `bufferPostSettleWake`.
    pub fn buffer_post_settle_wake(&self, notification: &Value) -> AcpPostSettleWake {
        let ignored = AcpPostSettleWake::default();
        if self.options.continuation_requests.is_none() {
            return ignored;
        }
        let (enabled, quarantined, is_root) = self.with_state(|state| {
            (
                state.post_settle_continuation_enabled,
                state.stopped_run_quarantine,
                state.active_session_id.is_some()
                    && notification["sessionId"].as_str() == state.active_session_id.as_deref(),
            )
        });
        if !enabled {
            return ignored;
        }
        if quarantined {
            return AcpPostSettleWake {
                stop_processing: true,
                ..ignored
            };
        }
        let flavor = self.flavor();
        if !is_root
            || !acp_post_settle_wake_evidence(
                notification,
                flavor.extract_background_tool_mutation.as_ref(),
            )
        {
            return ignored;
        }
        let already_handled = is_tool_update(notification) && self.track_wake_tools(notification);
        let offers = self.offers_continuation(notification);
        self.with_state(|state| {
            let work_running = !state.running_background_task_ids.is_empty();
            // Chunks carry no task id: while an unpolled completion awaits its report, keep them.
            let is_handled_chatter = !state.handled_background_task_ids_in_active_turn.is_empty()
                && state.mid_turn_unreported_completed_task_ids.is_empty()
                && matches!(
                    update_kind(notification),
                    "agent_message_chunk" | "agent_thought_chunk"
                );
            // Grok re-prompts for each post-settle monitor event; retaining them would replay the
            // whole burst.
            let buffered = !already_handled
                && !is_handled_chatter
                && acp_post_settle_wake_should_buffer(notification, work_running);
            if buffered {
                state.wake_buffer.push(notification.clone());
            }
            let ends = offers && !work_running;
            if ends && already_handled && !state.continuation_requested {
                state.wake_buffer.clear();
            }
            AcpPostSettleWake {
                buffered,
                // Preserve wake frames for other tasks until their completion offers.
                offer_continuation: ends && !already_handled && !is_handled_chatter,
                stop_processing: true,
            }
        })
    }
}

impl AcpEmitNoticePart for AcpAdapterParts {
    fn emit_notice<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        notice: AcpNotice,
    ) -> BoxFuture<'a, ()> {
        session.emit_notice(context, &notice);
        Box::pin(std::future::ready(()))
    }
    fn emit_plan<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        update: AcpPlanUpdate,
        session_scoped: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { session.emit_plan(context, &update, session_scoped).await })
    }
    fn append_loaded_history<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        role: AcpLoadingRole,
        text: &'a str,
        replace: bool,
    ) -> BoxFuture<'a, ()> {
        session.append_loaded_history(notification, role, text, replace);
        Box::pin(std::future::ready(()))
    }
    /// TypeScript ignores the session id too.
    fn offer_continuation_run<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        _session_id: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(session.offer_continuation_run())
    }
    fn apply_late_background_mutation<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        session_id: &'a str,
        mutation: AcpLateBackgroundMutation,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            session
                .apply_late_background_mutation(session_id, &mutation)
                .await;
        })
    }
    fn finish_registered_background_tool<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        mutation: AcpFinishedBackgroundTool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { session.finish_registered_background_tool(&mutation).await })
    }
    fn project_detached_background_command<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        active: Option<&'a AcpTurnRef>,
    ) -> BoxFuture<'a, bool> {
        Box::pin(session.project_detached_background_command(notification, active))
    }
    fn buffer_post_settle_wake<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, AcpPostSettleWake> {
        Box::pin(std::future::ready(
            session.buffer_post_settle_wake(notification),
        ))
    }
}

#[cfg(test)]
#[path = "emit_notice_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
