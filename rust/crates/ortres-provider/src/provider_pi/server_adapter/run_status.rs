//! Port of `packages/provider-pi/src/server/adapter.ts` lines 1704–2232: async subagent runs,
//! dialogs, notices and the end of a turn.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::emitted_at::utf16_prefix;
use super::{
    ActivePiTurn, PendingPiPrompt, PiFailure, PiPromptMethod, PiSession, PiThreadState,
    PiTurnTreeRefs, PumpEvent, epoch_ms, lock, now_iso, patched,
};
use crate::adapter_event::{
    FailedTurnStatus, NodeUpdated, OrchestrationV2ProviderFailure,
    OrchestrationV2ProviderFailureClass, ProviderAdapterV2Event, ProviderTurnUpdated,
    RuntimeRequestUpdated, SettledTurnStatus, SteerStatus, ThreadDisposition, TurnItemUpdated,
    TurnTerminal, TurnTerminalFailed, TurnTerminalSettled,
};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_core::server_id_allocator::{allocate, derive};
use crate::provider_failure::RetryTurnItemStatus;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::server_adapter_async::{PI_SUBAGENT_ASYNC_PREFIX, decode_pi_json};
use crate::server_adapter_discovery_fork::{PiSessionListing, pi_session_listing, walk_pi_branch};
use crate::server_adapter_extension_ui::{
    pi_approval_request_kind, pi_ask_user_single_select_question, pi_extension_display_name,
    pi_question,
};
use crate::server_rpc::{pi_record_field, pi_record_number, pi_record_string};

impl PiSession {
    /// `updateAsyncSubagents`.
    pub(super) fn update_async_subagents(&self, event: &Value) {
        let Some(lines) = pi_record_field(event, "widgetLines").and_then(Value::as_array) else {
            return;
        };
        for line in lines {
            let Some(encoded) = line
                .as_str()
                .and_then(|line| line.strip_prefix(PI_SUBAGENT_ASYNC_PREFIX))
            else {
                continue;
            };
            let Some(snapshot) = decode_pi_json(encoded) else {
                continue;
            };
            let Some(runs) = pi_record_field(&snapshot, "runs").and_then(Value::as_array) else {
                continue;
            };
            self.state().latest_async_snapshot_runs = runs.clone();
            for run in runs {
                if let Some(run_id) = pi_record_string(run, "id") {
                    self.update_async_run(run_id, run);
                }
            }
        }
    }

    /// `cancelPrompt`.
    pub(super) async fn cancel_prompt(&self, pending: &Arc<PendingPiPrompt>, resolved_at: &str) {
        pending.stop_expiration();
        let response = json!({
            "type": "extension_ui_response",
            "id": pending.native_request_id,
            "cancelled": true,
        });
        // Pi may already be gone; the request is resolved on this side either way.
        let _ = self.connection().send(&response).await;
        let runtime_request = {
            let mut request = lock(&pending.runtime_request);
            *request = patched(
                request.take(),
                json!({ "status": "cancelled", "resolvedAt": resolved_at }),
            );
            request.clone()
        };
        self.emit(ProviderAdapterV2Event::RuntimeRequestUpdated(
            RuntimeRequestUpdated {
                driver: self.driver.clone(),
                thread_id: pending.node["threadId"].as_str().map(str::to_owned),
                runtime_request,
            },
        ));
        self.emit(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
            driver: self.driver.clone(),
            node: patched(
                pending.node.clone(),
                json!({ "status": "cancelled", "completedAt": resolved_at }),
            ),
        }));
        self.emit_turn_item(patched(
            pending.turn_item.clone(),
            json!({ "status": "cancelled", "completedAt": resolved_at, "updatedAt": resolved_at }),
        ));
    }

    /// `cancelPendingPrompts`.
    pub(super) async fn cancel_pending_prompts(&self, resolved_at: &str) {
        let pending = {
            let mut state = self.state();
            state.custom_answer_follow_ups.clear();
            std::mem::take(&mut state.pending_prompts)
        };
        for (_, prompt) in pending {
            self.cancel_prompt(&prompt, resolved_at).await;
        }
    }

    /// `emitSystemNotice`.
    pub(super) fn emit_system_notice(
        &self,
        turn: &ActivePiTurn,
        native_item_id: &str,
        message: &str,
        level: Option<&str>,
    ) {
        let emitted_at = now_iso();
        let settled = self
            .active_turn()
            .is_none_or(|active| !std::ptr::eq(Arc::as_ptr(&active), turn));
        if !settled {
            self.emit_item_node(
                turn,
                native_item_id,
                "system",
                "completed",
                &emitted_at,
                Some(&emitted_at),
                None,
            );
        }
        let mut base = self.base_item_fields(turn, native_item_id, &emitted_at, &emitted_at, None);
        if settled {
            base["nodeId"] = Value::Null;
        }
        let mut item = json!({
            "status": "completed",
            "completedAt": emitted_at,
            "title": message,
            "type": "system_notice",
            "message": message,
        });
        if let Some(level) = level {
            item["level"] = json!(level);
        }
        self.emit(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
            driver: self.driver.clone(),
            turn_item: patched(base, item),
            session_scoped: settled.then_some(true),
        }));
    }

    /// `clearNativeQueue`. Abort leaves queued steers and follow-ups for Pi's next prompt, and Pi
    /// before 0.86 starts them as soon as abort lands, so Stop clears them first. Pi before 0.84.4
    /// rejects clear_queue.
    pub(super) async fn clear_native_queue(&self, turn: &Arc<ActivePiTurn>) {
        let data = self
            .request_within(
                json!({ "type": "clear_queue" }),
                self.services.timeouts.short_request,
            )
            .await;
        let Ok(data) = data else {
            return;
        };
        let cleared: Vec<&str> = ["steering", "followUp"]
            .iter()
            .filter_map(|key| pi_record_field(&data, key).and_then(Value::as_array))
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if cleared.is_empty() {
            return;
        }
        let _permit = self.session_event_permit.lock().await;
        if !self
            .thread_state()
            .is_some_and(|state| state.is_active(turn))
        {
            return;
        }
        let noun = if cleared.len() == 1 {
            "message"
        } else {
            "messages"
        };
        let heading = format!(
            "Stop cleared {} queued {noun} Pi had not read:",
            cleared.len()
        );
        let mut parts = vec![heading.as_str()];
        // Image-only messages come back as empty text.
        parts.extend(cleared.iter().copied().filter(|text| !text.is_empty()));
        let message = parts.join("\n\n");
        self.emit_system_notice(
            turn,
            &format!("queue-cleared:{}", turn.provider_turn_id()),
            utf16_prefix(&message, 2_000),
            None,
        );
    }

    /// `handleExtensionUiRequest`.
    pub(super) async fn handle_extension_ui_request(
        self: &Arc<Self>,
        event: &Value,
    ) -> Result<(), PiFailure> {
        let Some(method) = pi_record_string(event, "method") else {
            return Ok(());
        };
        let native_request_id = pi_record_string(event, "id");
        if method == "notify" {
            let message = pi_record_string(event, "message").unwrap_or_default();
            let Some(turn) = self
                .thread_state()
                .and_then(|state| state.extension_output_turn())
                .filter(|_| !message.is_empty())
            else {
                return Ok(());
            };
            let level = pi_record_string(event, "notifyType")
                .filter(|level| matches!(*level, "warning" | "error"))
                .unwrap_or("info");
            let ordinal = turn.fields().next_item_ordinal;
            self.emit_system_notice(
                &turn,
                &format!("notify:{}:{ordinal}", turn.provider_turn_id()),
                message,
                Some(level),
            );
            return Ok(());
        }
        if method == "setWidget" && pi_record_string(event, "widgetKey") == Some("subagent-async") {
            self.update_async_subagents(event);
            return Ok(());
        }
        // Every other method only updates the extension's own UI.
        let Some(prompt_method) = PiPromptMethod::from_name(method) else {
            return Ok(());
        };
        let Some(native_request_id) = native_request_id else {
            return Ok(());
        };
        let title_field = pi_record_string(event, "title");
        // The extension's follow-up input has an empty placeholder; its multi-select input does
        // not.
        let input_title = if prompt_method == PiPromptMethod::Input
            && pi_record_field(event, "placeholder").and_then(Value::as_str) == Some("")
        {
            title_field.unwrap_or_default()
        } else {
            ""
        };
        let follow_up = take_follow_up(&mut self.state().custom_answer_follow_ups, input_title);
        if let Some(value) = follow_up {
            let response = json!({
                "type": "extension_ui_response",
                "id": native_request_id,
                "value": value,
            });
            self.connection().send(&response).await?;
            return Ok(());
        }
        let approval_title = title_field.unwrap_or_default();
        let approval_key = format!(
            "{}:{approval_title}{}",
            approval_title.encode_utf16().count(),
            pi_record_string(event, "message").unwrap_or_default()
        );
        let approved = prompt_method == PiPromptMethod::Confirm
            && self.state().session_approvals.contains(&approval_key);
        if approved {
            let response = json!({
                "type": "extension_ui_response",
                "id": native_request_id,
                "confirmed": true,
            });
            self.connection().send(&response).await?;
            return Ok(());
        }
        self.open_prompt(event, prompt_method, native_request_id, approval_key);
        Ok(())
    }

    /// The rest of `handleExtensionUiRequest`: the dialog that waits for the user.
    fn open_prompt(
        self: &Arc<Self>,
        event: &Value,
        method: PiPromptMethod,
        native_request_id: &str,
        approval_key: String,
    ) {
        let state = self.thread_state();
        let turn = state.as_ref().and_then(|state| state.active_turn());
        let created_ms = epoch_ms();
        let created_at = iso_from_epoch_ms(created_ms);
        // Pi treats zero as no timeout and negative durations as immediate expiry.
        let expires_at = pi_record_number(event, "timeout")
            .filter(|timeout| *timeout != 0.0)
            .map(|timeout| created_ms.saturating_add(timeout.max(0.0) as i64));
        let provider_turn_id = turn.as_ref().map(|turn| turn.provider_turn_id().to_owned());
        let request_id = allocate::runtime_request(
            &self.driver,
            provider_turn_id.as_deref(),
            Some(native_request_id),
        );
        let node_id = derive::approval_node(&request_id);
        let title = pi_record_string(event, "title").unwrap_or(method.as_str());
        let thread_id = turn
            .as_ref()
            .map(|turn| turn.turn_input.thread_id.clone())
            .or_else(|| state.as_ref().and_then(|state| state.app_thread_id()))
            .unwrap_or_else(|| self.input.thread_id.clone());
        let provider_thread_id = state.as_ref().map(|state| state.provider_thread_id());
        let run_id = turn.as_ref().map(|turn| turn.turn_input.run_id.clone());
        let root_node_id = turn
            .as_ref()
            .map(|turn| turn.turn_input.root_node_id.clone());
        let confirm = method == PiPromptMethod::Confirm;
        let runtime_request = json!({
            "id": request_id,
            "nodeId": node_id,
            "providerTurnId": provider_turn_id,
            "nativeRequestRef": self.provider_ref(native_request_id),
            "kind": if confirm { "command" } else { "user_input" },
            "status": "pending",
            "responseCapability": {
                "type": "live",
                "providerSessionId": self.input.provider_session_id,
            },
            "createdAt": created_at,
            "resolvedAt": null,
        });
        let node = json!({
            "id": node_id,
            "threadId": thread_id,
            "runId": run_id,
            "parentNodeId": root_node_id,
            "rootNodeId": root_node_id.clone().unwrap_or_else(|| node_id.clone()),
            "kind": if confirm { "approval_request" } else { "user_input_request" },
            "status": "waiting",
            "countsForRun": false,
            "providerThreadId": provider_thread_id,
            "providerTurnId": provider_turn_id,
            "nativeItemRef": self.provider_ref(native_request_id),
            "runtimeRequestId": request_id,
            "checkpointScopeId": null,
            "startedAt": created_at,
            "completedAt": null,
        });
        let ordinal = turn
            .as_ref()
            .map_or(0, |turn| turn.item_ordinal(native_request_id));
        let mut turn_item = json!({
            "id": derive::approval_turn_item(&request_id),
            "threadId": thread_id,
            "runId": run_id,
            "nodeId": node_id,
            "providerThreadId": provider_thread_id,
            "providerTurnId": provider_turn_id,
            "nativeItemRef": self.provider_ref(native_request_id),
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "waiting",
            "title": title,
            "startedAt": created_at,
            "completedAt": null,
            "updatedAt": created_at,
        });
        let tool_args: Option<Map<String, Value>> = turn
            .as_ref()
            .filter(|_| method == PiPromptMethod::Select)
            .map(|turn| turn.fields().tool_args.clone());
        let ask_user = tool_args.and_then(|tool_args| {
            pi_ask_user_single_select_question(native_request_id, title, event, &tool_args)
        });
        let mut custom_answer_route = None;
        if confirm {
            turn_item = patched(
                turn_item,
                json!({
                    "type": "approval_request",
                    "requestId": request_id,
                    "requestKind": pi_approval_request_kind(title),
                    "prompt": pi_record_string(event, "message").unwrap_or(title),
                }),
            );
        } else {
            let question = match ask_user {
                Some((question, route)) => {
                    custom_answer_route = Some(route);
                    question
                }
                None => pi_question(native_request_id, method.as_str(), title, event),
            };
            turn_item = patched(
                turn_item,
                json!({
                    "type": "user_input_request",
                    "requestId": request_id,
                    "questions": [question],
                }),
            );
        }
        let pending = Arc::new(PendingPiPrompt {
            native_request_id: native_request_id.to_owned(),
            method,
            question_id: native_request_id.to_owned(),
            approval_key,
            expires_at,
            expiration_task: Mutex::new(None),
            runtime_request: Mutex::new(runtime_request.clone()),
            node: node.clone(),
            turn_item: turn_item.clone(),
            custom_answer_route,
        });
        {
            let mut state = self.state();
            match state
                .pending_prompts
                .iter_mut()
                .find(|(id, _)| *id == request_id)
            {
                Some(entry) => entry.1 = Arc::clone(&pending),
                None => state
                    .pending_prompts
                    .push((request_id.clone(), Arc::clone(&pending))),
            }
        }
        self.emit(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
            driver: self.driver.clone(),
            node,
        }));
        self.emit_turn_item(turn_item);
        // A response can commit as soon as the actionable request is published.
        self.emit(ProviderAdapterV2Event::RuntimeRequestUpdated(
            RuntimeRequestUpdated {
                driver: self.driver.clone(),
                thread_id: Some(thread_id),
                runtime_request,
            },
        ));
        if let Some(expires_at) = expires_at {
            let delay = u64::try_from(expires_at.saturating_sub(epoch_ms())).unwrap_or(0);
            let session = Arc::clone(self);
            let expiring = Arc::clone(&pending);
            let task = self.spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                session.offer_to_pump(PumpEvent::UiRequestExpired {
                    request_id,
                    pending: expiring,
                });
            });
            *lock(&pending.expiration_task) = task.map(|task| task.abort_handle());
        }
    }

    /// `emitExtensionError`.
    pub(super) fn emit_extension_error(&self, event: &Value) {
        let Some(turn) = self.active_turn() else {
            self.state()
                .out_of_turn_extension_errors
                .push(event.clone());
            return;
        };
        let emitted_at = now_iso();
        let ordinal = turn.fields().next_item_ordinal;
        let native_item_id = format!("extension-error:{}:{ordinal}", turn.provider_turn_id());
        let extension_name = pi_extension_display_name(pi_record_string(event, "extensionPath"));
        let during = pi_record_string(event, "event")
            .map(|event| format!(" during {event}"))
            .unwrap_or_default();
        let detail = pi_record_string(event, "error").map(str::trim);
        let mut message = format!("{extension_name} failed{during}.");
        if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
            message.push_str("\n\n");
            message.push_str(utf16_prefix(detail, 2_000));
        }
        let failure = make_provider_failure(&ProviderFailureInput {
            cause: None,
            message: Some(&message),
            code: None,
            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
            retryable: Some(false),
            reset_at: None,
        });
        self.emit_item_node(
            &turn,
            &native_item_id,
            "system",
            "failed",
            &emitted_at,
            Some(&emitted_at),
            None,
        );
        self.emit_error_item(
            &turn,
            &native_item_id,
            &Value::String(extension_name.to_string()),
            &emitted_at,
            &failure,
        );
    }

    fn emit_error_item(
        &self,
        turn: &ActivePiTurn,
        native_item_id: &str,
        title: &Value,
        at: &str,
        failure: &OrchestrationV2ProviderFailure,
    ) {
        let base = self.base_item_fields(turn, native_item_id, at, at, None);
        self.emit_turn_item(patched(
            base,
            json!({
                "status": "failed",
                "title": title,
                "completedAt": at,
                "type": "error",
                "failure": failure,
            }),
        ));
    }

    /// `listSessionEntries`.
    async fn list_session_entries(
        &self,
        since: Option<&str>,
        timeout: Duration,
    ) -> Option<PiSessionListing> {
        let mut record = json!({ "type": "get_entries" });
        if let Some(since) = since {
            record["since"] = json!(since);
        }
        let data = self.request_within(record, timeout).await.ok()?;
        pi_session_listing(&data)
    }

    /// `captureTurnTreeRefs`. get_entries includes abandoned branches in append order; follow leaf
    /// parentId ancestry instead.
    pub(super) async fn capture_turn_tree_refs(&self, timeout: Duration) -> Option<PiTurnTreeRefs> {
        let (cursor_was_stale, previous_leaf) = {
            let state = self.state();
            (state.leaf_cursor_stale, state.last_known_leaf.clone())
        };
        let previous_leaf = previous_leaf.as_deref();
        let full_listing = cursor_was_stale || previous_leaf.is_none();
        let since = previous_leaf.filter(|_| !full_listing);
        let listing = self.list_session_entries(since, timeout).await;
        let turn_walk = listing.as_ref().and_then(|listing| {
            walk_pi_branch(&listing.entries, listing.leaf_id.as_deref(), previous_leaf)
        });
        let rewound =
            previous_leaf.is_some() && turn_walk.as_ref().is_some_and(|walk| !walk.reached_stop);
        // since ends at the previous leaf; rewound ancestry requires the whole tree.
        let whole = if rewound && !full_listing {
            Some(self.list_session_entries(None, timeout).await)
        } else {
            None
        };
        let tree = match &whole {
            Some(whole) => whole.as_ref(),
            None => listing.as_ref(),
        };
        let (Some(listing), Some(turn_walk), Some(tree)) = (listing.as_ref(), turn_walk, tree)
        else {
            self.state().leaf_cursor_stale = true;
            return None;
        };
        {
            let mut state = self.state();
            state.last_known_leaf = listing.leaf_id.clone();
            state.leaf_cursor_stale = false;
        }
        // Only a complete acyclic root walk proves all survivors.
        // The old leaf must remain in this tree to prove rewind rather than session replacement.
        let branch = previous_leaf
            .filter(|leaf| rewound && tree.entries.contains_key(*leaf))
            .and_then(|_| walk_pi_branch(&tree.entries, listing.leaf_id.as_deref(), None));
        // Stale cursors span earlier turns; keep a synthetic ref to avoid rolling back too far.
        let native_turn_ref = if cursor_was_stale {
            None
        } else if let Some(entry) = turn_walk.user_entry_ids.last() {
            Some(Some(self.provider_ref(entry)))
        } else {
            (turn_walk.entry_count == 0).then_some(None)
        };
        Some(PiTurnTreeRefs {
            native_turn_ref,
            leaf_id: listing.leaf_id.clone(),
            retained_native_turn_ids: branch
                .filter(|branch| branch.reached_stop)
                .map(|branch| branch.user_entry_ids),
        })
    }

    /// `finalizeTurn`.
    pub(super) async fn finalize_turn(
        self: &Arc<Self>,
        state: &Arc<PiThreadState>,
        read_usage: bool,
    ) {
        Box::pin(self.settle_turn(state, read_usage)).await;
    }

    async fn settle_turn(self: &Arc<Self>, state: &Arc<PiThreadState>, read_usage: bool) {
        let turn = {
            let mut fields = state.fields();
            let Some(turn) = fields.active_turn.take() else {
                return;
            };
            fields.settled_turn = Some(Arc::clone(&turn));
            turn
        };
        let interrupted = {
            let fields = turn.fields();
            fields.interrupted || fields.native_aborted
        };
        let completed_at = now_iso();
        self.complete_open_stream_items(&turn);
        let (compaction, failed) = {
            let mut fields = turn.fields();
            let failed = fields.failure.is_some();
            (fields.active_compaction.take(), failed)
        };
        if let Some(compaction) = compaction {
            let status = if interrupted {
                crate::server_adapter_stream::PiCompactionStatus::Cancelled
            } else if failed {
                crate::server_adapter_stream::PiCompactionStatus::Failed
            } else {
                crate::server_adapter_stream::PiCompactionStatus::Completed
            };
            self.emit_compaction(&turn, &compaction, status, Map::new());
        }
        // A failed turn keeps its retry, which the failure below reports.
        let retry = {
            let mut fields = turn.fields();
            if interrupted || fields.failure.is_none() {
                fields.active_provider_retry.take()
            } else {
                None
            }
        };
        if let Some(retry) = retry {
            let status = if interrupted {
                RetryTurnItemStatus::Interrupted
            } else {
                RetryTurnItemStatus::Completed
            };
            self.emit_provider_retry(&turn, &retry, status, &completed_at);
        }
        self.cancel_pending_prompts(&completed_at).await;
        // Stop clears Pi's queue, so an unread steer was dropped; otherwise Pi read it before
        // settling.
        let unread: VecDeque<String> = std::mem::take(&mut turn.fields().unread_steers);
        for message_id in unread {
            let status = if interrupted {
                SteerStatus::Cancelled
            } else {
                SteerStatus::Completed
            };
            self.emit_steer_status(&turn, &message_id, status);
        }
        let stop_tree_refs = turn.fields().stop_tree_refs.clone();
        let tree_refs = match stop_tree_refs {
            Some(tree_refs) => tree_refs,
            None => {
                self.capture_turn_tree_refs(self.services.timeouts.request)
                    .await
            }
        };
        let token_usage = if read_usage {
            self.read_token_usage(&turn, &completed_at).await
        } else {
            None
        };
        let (failure, reported_model) = {
            let fields = turn.fields();
            let failure = fields
                .rejected_prompt_failure
                .clone()
                .or_else(|| fields.failure.clone())
                .filter(|_| !interrupted);
            (failure, fields.reported_model.clone())
        };
        let status = if interrupted {
            "interrupted"
        } else if failure.is_some() {
            "failed"
        } else {
            "completed"
        };
        let mut provider_turn = patched(
            turn.provider_turn.clone(),
            json!({ "status": status, "completedAt": completed_at }),
        );
        if let Some(native_turn_ref) = tree_refs
            .as_ref()
            .and_then(|refs| refs.native_turn_ref.clone())
        {
            provider_turn["nativeTurnRef"] = json!(native_turn_ref);
        }
        let native_thread_ref = state.fields().provider_thread["nativeThreadRef"].clone();
        if !native_thread_ref.is_null() {
            provider_turn["nativeThreadRef"] = native_thread_ref;
        }
        if let Some(token_usage) = token_usage {
            provider_turn["tokenUsage"] = token_usage;
        }
        if let Some(model) = reported_model {
            provider_turn["model"] = json!(model);
        }
        self.emit(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: self.driver.clone(),
                thread_id: Some(turn.turn_input.thread_id.clone()),
                provider_turn,
                retained_runtime_request_ids: None,
            },
        ));
        let mut patch = json!({ "status": "idle" });
        if let Some(refs) = &tree_refs {
            patch["nativeConversationHeadRef"] = refs
                .leaf_id
                .as_deref()
                .map_or(Value::Null, |leaf| self.provider_ref(leaf));
        }
        self.update_provider_thread(
            state,
            patch,
            tree_refs.and_then(|refs| refs.retained_native_turn_ids),
        );
        self.update_provider_session(
            if failure.is_some() { "error" } else { "ready" },
            failure.as_ref().map(|failure| failure.message.as_str()),
        );
        let provider_thread_id = state.provider_thread_id();
        let provider_turn_id = turn.provider_turn_id().to_owned();
        let terminal = match failure {
            Some(failure) => {
                let failure_item_id = format!("terminal-failure:{provider_turn_id}");
                let retry = turn.fields().active_provider_retry.clone();
                match &retry {
                    Some(retry) => {
                        let mut reported = retry.clone();
                        reported.failure = failure.clone();
                        self.emit_provider_retry(
                            &turn,
                            &reported,
                            RetryTurnItemStatus::Failed,
                            &completed_at,
                        );
                    }
                    None => self.emit_error_item(
                        &turn,
                        &failure_item_id,
                        &Value::Null,
                        &completed_at,
                        &failure,
                    ),
                }
                TurnTerminal::Failed(TurnTerminalFailed {
                    driver: self.driver.clone(),
                    provider_thread_id,
                    provider_turn_id,
                    run_ordinal: turn.turn_input.run_ordinal,
                    failure_item_ordinal: turn.item_ordinal(&failure_item_id),
                    failure_item_id: None,
                    status: FailedTurnStatus::Failed,
                    failure,
                    retry_started_at: retry.as_ref().map(|retry| retry.started_at.clone()),
                    retry: retry.map(|retry| retry.retry),
                    thread_disposition: ThreadDisposition::Reusable,
                    prompt_dropped: None,
                    child_turns_continue: None,
                    retained_runtime_request_ids: None,
                })
            }
            None => TurnTerminal::Settled(TurnTerminalSettled {
                driver: self.driver.clone(),
                provider_thread_id,
                provider_turn_id,
                run_ordinal: turn.turn_input.run_ordinal,
                status: if interrupted {
                    SettledTurnStatus::Interrupted
                } else {
                    SettledTurnStatus::Completed
                },
                failure: None,
                reason: None,
                thread_disposition: ThreadDisposition::Reusable,
                prompt_dropped: None,
                retained_runtime_request_ids: None,
            }),
        };
        self.emit(ProviderAdapterV2Event::TurnTerminal(terminal));
    }
}

/// The answer queued under the longest title prefix of `input_title`, when one waits.
fn take_follow_up(
    follow_ups: &mut Vec<(String, VecDeque<String>)>,
    input_title: &str,
) -> Option<String> {
    let mut found: Option<usize> = None;
    for (index, (prefix, _)) in follow_ups.iter().enumerate() {
        if input_title.starts_with(prefix.as_str())
            && found.is_none_or(|found| prefix.len() > follow_ups[found].0.len())
        {
            found = Some(index);
        }
    }
    let index = found?;
    let queued = &mut follow_ups[index].1;
    let value = queued.pop_front().unwrap_or_default();
    if queued.is_empty() {
        follow_ups.remove(index);
    }
    Some(value)
}
