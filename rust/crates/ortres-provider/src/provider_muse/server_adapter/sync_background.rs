#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/adapter.ts` lines 790–1240 (part 3): publishing
//! items and workflow agents, settling requests and turns, host failure, and approvals.

use std::sync::Arc;

use serde_json::{Value, json};

use super::tools_with_native_rows::{
    MuseBaseItem, MuseFailure, MuseSession, MuseSessionState, TurnKey, id_allocator, id_of,
    is_settled, item_status, non_empty_field, now_iso, protocol_error, spread, str_field,
};
use super::{
    ActiveTurn, MUSE_PROVIDER, MuseNativeRequest, MuseRequestResponse, PendingRequest,
    TOOLS_WITH_NATIVE_ROWS, background_task_id, native_ref,
};
use crate::adapter_event::{
    FailedTurnStatus, OrchestrationV2ProviderFailureClass, ProviderAdapterV2Event,
    SettledTurnStatus, ThreadDisposition, TurnTerminal, TurnTerminalFailed, TurnTerminalSettled,
};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::muse::{MuseApprovalChoice, muse_approval_choices};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_failure::RetryTurnItemStatus;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_muse::server_usage_limits::{
    MuseUsageLimitQuota, MuseUsageLimitRefusal, is_muse_usage_limit_failure,
    muse_usage_limit_reset_at,
};
use crate::server_item_presentation::muse_tool_presentation;
use crate::server_notification::{BackgroundWorkReport, NotificationOutcome};

/// `finish`'s `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuseTurnStatus {
    Completed,
    Cancelled,
    Interrupted,
    Failed,
}

impl MuseTurnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
        }
    }
}

/// The choices Muse offers for an approval.
pub fn available_choices(approval: &Value) -> Vec<MuseApprovalChoice> {
    approval
        .get("availableChoices")
        .and_then(|choices| serde_json::from_value(choices.clone()).ok())
        .unwrap_or_default()
}

/// `owns`.
pub fn owns(turn: &ActiveTurn, turn_id: &str) -> bool {
    turn_id == turn.native_id || turn.joined.iter().any(|joined| joined == turn_id)
}

/// The kind of a roster entry or background report.
fn background_kind(item: Option<&Value>) -> &'static str {
    if item.and_then(|item| str_field(item, "kind")) == Some("subagent") {
        "subagent"
    } else {
        "background_task"
    }
}

fn background_label(item: &Value) -> Option<&str> {
    str_field(item, "objective")
        .or_else(|| str_field(item, "entryId"))
        .or_else(|| str_field(item, "fallbackText"))
}

/// `item.text ?? item.summary?.join("\n") ?? item.fallbackText ?? ""`.
fn item_text(item: &Value) -> String {
    if let Some(text) = str_field(item, "text") {
        return text.to_owned();
    }
    if let Some(summary) = item.get("summary").and_then(Value::as_array) {
        return summary
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
    }
    str_field(item, "fallbackText")
        .unwrap_or_default()
        .to_owned()
}

impl MuseSession {
    /// `syncBackground`.
    pub fn sync_background(&self, state: &mut MuseSessionState) {
        let tasks: Vec<Value> = state
            .observed_children
            .iter()
            .map(|(item_id, owner)| {
                let item = state
                    .turns
                    .get(owner)
                    .and_then(|turn| turn.items.get(item_id));
                let mut task = json!({
                    "taskId": item.map_or(item_id.as_str(), background_task_id),
                    "kind": background_kind(item),
                });
                if let Some(description) = item
                    .and_then(background_label)
                    .filter(|text| !text.is_empty())
                {
                    task["description"] = json!(description);
                }
                task
            })
            .collect();
        self.update_thread(state, json!({ "pendingBackgroundTasks": tasks }));
    }

    /// `publishItem`.
    pub fn publish_item(
        &self,
        state: &mut MuseSessionState,
        key: TurnKey,
        item: &Value,
        terminal: Option<&str>,
    ) {
        let kind = str_field(item, "kind").unwrap_or_default();
        let tool = str_field(item, "tool");
        // Muse's skill-reminder child runs on every model step; it is housekeeping, not work.
        if kind == "userMessage" || kind == "reminderChild" {
            return;
        }
        if kind == "toolCall"
            && tool.is_some_and(|tool| TOOLS_WITH_NATIVE_ROWS.contains(&tool))
            && str_field(item, "status") != Some("failed")
        {
            return;
        }
        let item_id = str_field(item, "itemId").unwrap_or_default();
        let time = now_iso();
        let status = terminal.unwrap_or_else(|| item_status(item));
        if kind == "subagent" || kind == "workflow" {
            self.observe_child(state, key, item, item_id, status);
        }
        let streaming = status == "running";
        let Some(turn) = state.turns.get_mut(&key) else {
            return;
        };
        let base = self.base_item(turn, item_id, &time);
        if kind == "subagent" {
            self.publish_native_subagent(state, key, item, &base, status, &time);
            return;
        }
        let completed_at = (!streaming).then_some(time.as_str());
        let shared = json!({ "status": status, "completedAt": completed_at, "title": tool });
        let text = item_text(item);
        let (node_kind, fields) = match kind {
            "agentMessage" => {
                let message_id = id_allocator::message(&self.item_identity(turn, item_id));
                self.events.message(json!({
                    "id": message_id,
                    "threadId": turn.input.thread_id,
                    "runId": turn.input.run_id,
                    "nodeId": base.node_id,
                    "role": "assistant",
                    "text": text,
                    "attachments": [],
                    "streaming": streaming,
                    "createdBy": "agent",
                    "creationSource": "provider",
                    "createdAt": base.started_at,
                    "updatedAt": time,
                }));
                let fields = json!({
                    "type": "assistant_message",
                    "messageId": message_id,
                    "text": text,
                    "streaming": streaming,
                });
                ("assistant_message", fields)
            }
            "reasoning" => (
                "reasoning",
                json!({ "type": "reasoning", "text": text, "streaming": streaming }),
            ),
            "compaction" => {
                let mut fields = json!({ "type": "compaction", "driver": MUSE_PROVIDER });
                let summary = if text.is_empty() {
                    str_field(item, "reason").map(str::to_owned)
                } else {
                    Some(text)
                };
                if let Some(summary) = summary {
                    fields["summary"] = json!(summary);
                }
                ("tool_call", fields)
            }
            _ => ("tool_call", muse_tool_presentation(item, Some(status))),
        };
        let root_node_id = turn.input.root_node_id.clone();
        self.events.node(base.node(
            &root_node_id,
            &root_node_id,
            node_kind,
            status,
            &base.native_item_ref,
            completed_at,
        ));
        self.events
            .turn_item(base.turn_item(spread(&shared, fields)));
        if kind == "workflow" {
            self.publish_workflow_agents(turn_and_ended(state, key), item, &base, status);
        }
    }

    /// Keeps the roster and the finished-work reports of `publishItem` current.
    fn observe_child(
        &self,
        state: &mut MuseSessionState,
        key: TurnKey,
        item: &Value,
        item_id: &str,
        status: &str,
    ) {
        let position = state
            .observed_children
            .iter()
            .position(|(id, _)| id == item_id);
        let running = status == "running";
        match position {
            Some(index) if running => state.observed_children[index].1 = key,
            None if running => state.observed_children.push((item_id.to_owned(), key)),
            Some(index) => {
                state.observed_children.remove(index);
                if state.active != Some(key) {
                    state.finished_background.push(BackgroundWorkReport {
                        kind: background_kind(Some(item)).to_owned(),
                        label: background_label(item).map(str::to_owned),
                        child_thread_id: None,
                        exit_code: None,
                        outcome: match status {
                            "completed" => NotificationOutcome::Completed,
                            "cancelled" => NotificationOutcome::Cancelled,
                            _ => NotificationOutcome::Failed,
                        },
                    });
                }
            }
            None => {}
        }
        // Muse reveals a subagent's ids over several revisions, so a running child is
        // relisted whenever the id its turn item carries moves.
        let listed = state
            .thread
            .as_ref()
            .and_then(|thread| thread.get("pendingBackgroundTasks"))
            .and_then(Value::as_array)
            .is_some_and(|tasks| {
                tasks
                    .iter()
                    .any(|task| str_field(task, "taskId") == Some(background_task_id(item)))
            });
        if position.is_some() != running || (running && !listed) {
            self.sync_background(state);
        }
    }

    /// `publishWorkflowAgents`.
    fn publish_workflow_agents(
        &self,
        state: Option<WorkflowState<'_>>,
        item: &Value,
        workflow: &MuseBaseItem,
        workflow_status: &str,
    ) {
        let Some(WorkflowState {
            turn,
            agent_ended_at,
            agent_titles,
        }) = state
        else {
            return;
        };
        let item_id = str_field(item, "itemId").unwrap_or_default();
        // One entry per child: its first position with its last value.
        let mut latest: Vec<(&str, &Value)> = Vec::new();
        for child in item
            .get("children")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let child_id = str_field(child, "childId").unwrap_or_default();
            match latest.iter_mut().find(|(id, _)| *id == child_id) {
                Some(entry) => entry.1 = child,
                None => latest.push((child_id, child)),
            }
        }
        for (index, (child_id, child)) in latest.into_iter().enumerate() {
            let time = now_iso();
            let base = self.base_item(turn, &format!("{item_id}:agent:{child_id}"), &time);
            let failure_kind = str_field(child, "failureKind");
            // Muse marks a failed attempt with `failureKind`, even when its terminal is `completed`.
            let status = match str_field(child, "terminal") {
                Some("completed") if failure_kind.is_none() => "completed",
                Some("cancelled") => "cancelled",
                Some(_) => "failed",
                None if workflow_status != "running" => workflow_status,
                None if str_field(child, "status") == Some("scheduled") => "pending",
                None => "running",
            };
            // Children are re-sent on every workflow change; keep each one's first end time.
            let attempt = child.get("attempt").and_then(Value::as_i64).unwrap_or(0);
            let end_key = format!("{item_id}:{child_id}:{attempt}");
            let completed_at = is_settled(status).then(|| {
                agent_ended_at
                    .entry(end_key.clone())
                    .or_insert_with(|| time.clone())
                    .clone()
            });
            // Later revisions drop the label; keep the last one seen.
            if let Some(label) = str_field(child, "label")
                .map(str::trim)
                .filter(|label| !label.is_empty())
            {
                agent_titles.insert(end_key.clone(), label.to_owned());
            }
            let title = agent_titles
                .get(&end_key)
                .cloned()
                .unwrap_or_else(|| format!("Agent {}", index + 1));
            let result = str_field(child, "failureReason").or(failure_kind);
            let native_task_ref = native_ref(child_id);
            self.events.subagent(json!({
                "id": base.node_id,
                "threadId": base.thread_id,
                "runId": base.run_id,
                "parentNodeId": workflow.node_id,
                "origin": "provider_native",
                "createdBy": "agent",
                "driver": MUSE_PROVIDER,
                "providerInstanceId": self.options.instance_id,
                "providerThreadId": base.provider_thread_id,
                "childThreadId": null,
                "nativeTaskRef": native_task_ref,
                "prompt": title,
                "title": title,
                "model": null,
                "status": status,
                "result": result,
                "startedAt": base.started_at,
                "completedAt": completed_at,
                "updatedAt": time,
            }));
            self.events.node(base.node(
                &workflow.node_id,
                &turn.input.root_node_id,
                "subagent",
                status,
                &native_task_ref,
                completed_at.as_deref(),
            ));
            self.events.turn_item(base.turn_item(json!({
                "nativeItemRef": native_task_ref,
                "parentItemId": workflow.id,
                "type": "subagent",
                "status": status,
                "title": title,
                "completedAt": completed_at,
                "subagentId": base.node_id,
                "origin": "provider_native",
                "driver": MUSE_PROVIDER,
                "providerInstanceId": self.options.instance_id,
                "childThreadId": null,
                "prompt": title,
                "result": result,
            })));
        }
    }

    /// `settleObservedChildren`.
    pub fn settle_observed_children(&self, state: &mut MuseSessionState, status: MuseTurnStatus) {
        for (item_id, owner) in state.observed_children.clone() {
            let item = state
                .turns
                .get(&owner)
                .and_then(|turn| turn.items.get(&item_id))
                .cloned();
            if let Some(item) = item {
                self.publish_item(state, owner, &item, Some(status.as_str()));
            }
        }
        state.observed_children.clear();
        let listed = state
            .thread
            .as_ref()
            .and_then(|thread| thread.get("pendingBackgroundTasks"))
            .and_then(Value::as_array)
            .is_some_and(|tasks| !tasks.is_empty());
        if listed {
            self.sync_background(state);
        }
        for entry in std::mem::take(&mut state.pending) {
            self.settle_entry(entry, "cancelled");
        }
    }

    /// `resolvePending`, for the entry with this request id.
    pub fn resolve_pending(&self, state: &mut MuseSessionState, request_id: &str, status: &str) {
        if let Some(index) = state
            .pending
            .iter()
            .position(|entry| id_of(&entry.request) == request_id)
        {
            let entry = state.pending.remove(index);
            self.settle_entry(entry, status);
        }
    }

    fn settle_entry(&self, entry: PendingRequest, status: &str) {
        let time = now_iso();
        let resolved = status == "resolved";
        let mut request = entry.request;
        if resolved && let Some(response) = entry.response {
            if let Some(decision) = response.decision {
                request["decision"] = decision;
            }
            if let Some(answers) = response.answers {
                request["answers"] = answers;
            }
        }
        let request = spread(
            &request,
            json!({
                "status": status,
                "resolvedAt": time,
                "responseCapability": {
                    "type": "not_resumable",
                    "reason": "This Muse request has ended.",
                },
            }),
        );
        let settled = if resolved { "completed" } else { "cancelled" };
        self.events.runtime_request(&self.input.thread_id, request);
        self.events.node(spread(
            &entry.node,
            json!({ "status": settled, "completedAt": time }),
        ));
        self.events.turn_item(spread(
            &entry.item,
            json!({ "status": settled, "completedAt": time, "updatedAt": time }),
        ));
    }

    /// `finish`.
    pub fn finish(
        &self,
        state: &mut MuseSessionState,
        key: TurnKey,
        status: MuseTurnStatus,
        detail: Option<&str>,
        disposition: ThreadDisposition,
        quota: Option<MuseUsageLimitQuota>,
    ) {
        if state.active != Some(key) {
            return;
        }
        let Some(turn) = state.turns.get(&key) else {
            return;
        };
        if !state.seen_terminals.insert(turn.native_id.clone()) {
            return;
        }
        let completed_ms = (self.services.now_ms)();
        let completed_at = iso_from_epoch_ms(completed_ms);
        let reusable = disposition == ThreadDisposition::Reusable;
        let unsettled: Vec<(Value, bool)> = turn
            .items
            .values()
            .filter_map(|item| {
                let kind = str_field(item, "kind");
                let in_progress = str_field(item, "status") == Some("inProgress");
                // Background work outlives a turn that ended well.
                let outlives = matches!(kind, Some("subagent" | "workflow"))
                    && status == MuseTurnStatus::Completed
                    && reusable;
                let dirty = str_field(item, "itemId")
                    .is_some_and(|id| turn.dirty.iter().any(|dirty| dirty == id));
                ((dirty || in_progress) && !(in_progress && outlives))
                    .then(|| (item.clone(), in_progress))
            })
            .collect();
        for (item, in_progress) in unsettled {
            self.publish_item(state, key, &item, in_progress.then_some(status.as_str()));
        }
        if let Some(turn) = state.turns.get_mut(&key) {
            turn.dirty.clear();
            // A failed turn has its own failure row; its retry rows only record that retrying stopped.
            let retries = if status == MuseTurnStatus::Completed {
                RetryTurnItemStatus::Completed
            } else {
                RetryTurnItemStatus::Interrupted
            };
            self.settle_retries(turn, retries);
        }
        let (runless, owned): (Vec<_>, Vec<_>) = std::mem::take(&mut state.pending)
            .into_iter()
            .partition(|entry| entry.request.get("providerTurnId") == Some(&Value::Null));
        state.pending = runless;
        for entry in owned {
            self.settle_entry(entry, "cancelled");
        }
        let Some(turn) = state.turns.get_mut(&key) else {
            return;
        };
        turn.provider_turn = spread(
            &turn.provider_turn,
            json!({ "status": status.as_str(), "completedAt": completed_at }),
        );
        let provider_turn = turn.provider_turn.clone();
        let thread_id = turn.input.thread_id.clone();
        let run_ordinal = turn.input.run_ordinal;
        let mut thread_patch = json!({ "status": if reusable { "idle" } else { "error" } });
        if !turn.compact && status == MuseTurnStatus::Completed {
            thread_patch["nativeConversationHeadRef"] = native_ref(&turn.native_id);
        }
        state.last_provider_turn = Some(provider_turn.clone());
        self.events.turn(Some(&thread_id), provider_turn.clone());
        self.update_thread(state, thread_patch);
        self.update_session(state, if reusable { "ready" } else { "error" }, detail);
        state.active = None;
        let provider_thread_id = str_field(&provider_turn, "providerThreadId")
            .unwrap_or_default()
            .to_owned();
        let provider_turn_id = id_of(&provider_turn).to_owned();
        let settled = match status {
            MuseTurnStatus::Completed => Some(SettledTurnStatus::Completed),
            MuseTurnStatus::Cancelled => Some(SettledTurnStatus::Cancelled),
            MuseTurnStatus::Interrupted => Some(SettledTurnStatus::Interrupted),
            MuseTurnStatus::Failed => None,
        };
        let terminal = if let Some(status) = settled {
            TurnTerminal::Settled(TurnTerminalSettled {
                driver: MUSE_PROVIDER.to_owned(),
                provider_thread_id,
                provider_turn_id,
                run_ordinal,
                status,
                failure: None,
                reason: None,
                thread_disposition: disposition,
                prompt_dropped: None,
                retained_runtime_request_ids: None,
            })
        } else {
            let usage_limited =
                reusable && (quota.is_some() || is_muse_usage_limit_failure(detail));
            let reset_at = if usage_limited {
                muse_usage_limit_reset_at(
                    state.latest_subscription_usage.as_ref(),
                    completed_ms as f64,
                    Some(&MuseUsageLimitRefusal {
                        quota,
                        message: detail.map(str::to_owned),
                    }),
                )
            } else {
                None
            };
            let failure = make_provider_failure(&ProviderFailureInput {
                cause: None,
                message: Some(detail.unwrap_or("Muse turn failed.")),
                code: None,
                class: Some(if !reusable {
                    OrchestrationV2ProviderFailureClass::TransportError
                } else if usage_limited {
                    OrchestrationV2ProviderFailureClass::UsageLimit
                } else {
                    OrchestrationV2ProviderFailureClass::ProviderError
                }),
                retryable: None,
                reset_at: reset_at.as_deref(),
            });
            let Some(turn) = state.turns.get_mut(&key) else {
                return;
            };
            let native_id = format!("failure:{}", turn.native_id);
            let base = self.base_item(turn, &native_id, &completed_at);
            self.events.turn_item(base.turn_item(json!({
                "type": "error",
                "status": "failed",
                "title": usage_limited.then_some("Usage limit reached"),
                "completedAt": completed_at,
                "failure": failure,
            })));
            TurnTerminal::Failed(TurnTerminalFailed {
                driver: MUSE_PROVIDER.to_owned(),
                provider_thread_id,
                provider_turn_id,
                run_ordinal,
                failure_item_ordinal: base.ordinal,
                failure_item_id: None,
                status: FailedTurnStatus::Failed,
                failure,
                retry: None,
                retry_started_at: None,
                thread_disposition: disposition,
                prompt_dropped: None,
                child_turns_continue: None,
                retained_runtime_request_ids: None,
            })
        };
        self.events
            .emit(ProviderAdapterV2Event::TurnTerminal(terminal));
        if let Some(turn) = state.turns.get(&key) {
            turn.done.send_replace(true);
        }
    }

    /// `failHost`.
    pub fn fail_host(&self, state: &mut MuseSessionState, cause: &MuseFailure) {
        if state.closed || state.broken {
            return;
        }
        state.host_epoch += 1;
        // Registration can replace the host while failure events are consumed.
        let failed = state.host.clone();
        let turn = state.active;
        state.broken = true;
        state.relaunchable = turn.is_none();
        state.wake = None;
        let (detail, payload) = match cause {
            MuseFailure::Adapter(error) => {
                let detail = match error {
                    ProviderAdapterV2Error::Protocol { detail, .. } => detail.as_str(),
                    _ => "Muse transport failed.",
                };
                (detail, serde_json::to_value(error).ok())
            }
            MuseFailure::Message(message) => (message.as_str(), Some(json!(message))),
        };
        match turn {
            Some(turn) => self.finish(
                state,
                turn,
                MuseTurnStatus::Failed,
                Some(detail),
                ThreadDisposition::Broken,
                None,
            ),
            None => {
                self.update_thread(state, json!({ "status": "error" }));
                self.update_session(state, "error", Some(detail));
            }
        }
        self.settle_observed_children(state, MuseTurnStatus::Failed);
        if turn.is_some() {
            self.events.fail(protocol_error(detail, payload));
        }
        // Not a scope task: ending the session must not cut the shutdown short.
        if let Some(failed) = failed {
            tokio::spawn(async move {
                let _ = failed.close().await;
            });
        }
    }

    /// `decideApproval`.
    pub async fn decide_approval(
        self: &Arc<Self>,
        entry: &PendingRequest,
        decision: Option<&str>,
    ) -> Result<(), ProviderAdapterV2Error> {
        let MuseNativeRequest::Approval(approval) = &entry.native else {
            return Ok(());
        };
        let chosen = decision.and_then(|decision| {
            muse_approval_choices(&available_choices(approval))
                .into_iter()
                .find(|(offered, _)| *offered == decision)
        });
        let Some((decision, choice)) = chosen else {
            return Err(protocol_error(
                "Muse did not offer this approval decision",
                None,
            ));
        };
        let request_id = id_of(&entry.request);
        // Recorded first: Muse can settle the approval before it acknowledges the command.
        self.set_response(
            request_id,
            entry.revision,
            Some(MuseRequestResponse {
                decision: Some(json!(decision)),
                answers: None,
            }),
        );
        let answer = self
            .command(
                "approval/decide",
                json!({
                    "approvalId": approval.get("approvalId"),
                    "requirementId": approval.get("currentRequirementId"),
                    "choiceId": choice.choice_id,
                }),
                None,
            )
            .await;
        if answer.is_err() {
            self.set_response(request_id, entry.revision, None);
        }
        answer.map(|_| ())
    }

    /// `showRequest`.
    pub fn show_request(&self, state: &mut MuseSessionState, request_id: &str) {
        let Some(entry) = state
            .pending
            .iter_mut()
            .find(|entry| id_of(&entry.request) == request_id)
        else {
            return;
        };
        entry.shown = true;
        self.events.node(entry.node.clone());
        self.events.turn_item(entry.item.clone());
        // A response can commit as soon as the actionable request is published.
        self.events.runtime_request(
            str_field(&entry.node, "threadId").unwrap_or_default(),
            entry.request.clone(),
        );
        self.update_session(state, "waiting", None);
    }

    /// `publishRequest`.
    ///
    /// A workflow child's approval is runless: the turn that started the workflow may end long
    /// before the child asks, and T3 keeps a runless request on the thread until Muse settles it.
    pub fn publish_request(
        self: &Arc<Self>,
        state: &mut MuseSessionState,
        native: MuseNativeRequest,
    ) {
        let (value, id_key, settled_prefix) = match &native {
            MuseNativeRequest::Approval(value) => (value, "approvalId", "approval"),
            MuseNativeRequest::Question(value) => (value, "userInputId", "question"),
        };
        let child = matches!(native, MuseNativeRequest::Approval(_))
            && value.get("subagentOrigin").is_some();
        let turn = if child { None } else { state.active_turn() };
        if state.thread.is_none()
            || (!child && turn.is_none())
            || str_field(value, "sessionId") != state.native_session_id.as_deref()
        {
            return;
        }
        let native_id = str_field(value, id_key).unwrap_or_default().to_owned();
        if let Some(turn) = turn
            && (non_empty_field(value, "turnId").is_some_and(|turn_id| !owns(turn, turn_id))
                || turn
                    .settled_requests
                    .contains(&format!("{settled_prefix}:{native_id}")))
        {
            return;
        }
        let key = if child { None } else { state.active };
        self.register_request(state, native, key, &native_id);
    }
}

/// The parts of the session state that `publishWorkflowAgents` changes.
struct WorkflowState<'a> {
    turn: &'a mut ActiveTurn,
    agent_ended_at: &'a mut std::collections::HashMap<String, String>,
    agent_titles: &'a mut std::collections::HashMap<String, String>,
}

fn turn_and_ended(state: &mut MuseSessionState, key: TurnKey) -> Option<WorkflowState<'_>> {
    Some(WorkflowState {
        turn: state.turns.get_mut(&key)?,
        agent_ended_at: &mut state.agent_ended_at,
        agent_titles: &mut state.agent_titles,
    })
}
