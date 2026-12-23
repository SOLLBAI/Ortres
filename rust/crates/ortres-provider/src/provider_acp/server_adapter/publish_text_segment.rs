#![allow(dead_code)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `publishTextSegment` to `emitSubagent`:
//! streamed text of a turn, and the messages, tools and task of a subagent.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    AcpSubagentRef, ActiveAcpSubagent, acp_subagent_status_is_terminal, should_persist_tool_update,
};
use super::acp_mcp_call_launcher::{
    AcpProviderThreadInput, append_tool_content_text, make_provider_thread,
};
use super::acp_negotiated_flag::{AcpAdapterV2SubagentUpdate, AcpSubagentUpdateStatus};
use super::acp_session::AcpSession;
use super::acp_session_scope::lock;
use super::close_agent_request::{
    AcpTextKind, resolve_item_ordinal, resolve_subagent_child_ordinal, text_stream_for,
};
use super::node_status::{
    AcpOrderedMap, AcpProjectedToolStatus, AcpTextSegmentRef, AcpToolState, AcpTurnRef,
    AcpTurnTool, ActiveTextSegment, completed_at_for_status, stopped_tool_status, tool_status,
};
use super::{ACP_SUBAGENT_TEXT_FLUSH_INTERVAL, PENDING_ACP_TEXT_FLUSHES};
use crate::acp_content::acp_content_block_display_text;
use crate::acp_mcp_identity::extract_mcp_tool_call_identity;
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus, merge_tool_call_state};
use crate::adapter_event::{
    AppThreadCreated, ProviderAdapterV2Event, ProviderThreadUpdated, SubagentUpdated,
};
use crate::mcp_tool_presentation::{McpToolPresentationInput, mcp_tool_presentation};
use crate::provider_core::server_subagent_projection::{
    ConversationRole, MakeSubagentChildThreadInput, MakeSubagentConversationArtifactsInput,
    SubagentThreadTitleInput, make_subagent_child_thread, make_subagent_conversation_artifacts,
    subagent_thread_title,
};
use crate::server_text_flush_interval::acp_text_flush_interval_ms;
use ortres_shared::js_text::js_trim;

const TEXT_KINDS: [AcpTextKind; 3] = [
    AcpTextKind::User,
    AcpTextKind::Reasoning,
    AcpTextKind::Assistant,
];

/// `emitSubagentAssistant`'s `mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpSubagentTextMode {
    Append,
    Replace,
}

/// `projectSubagentTool`'s `toolCall`.
#[derive(Debug, Clone, PartialEq)]
pub enum AcpSubagentToolUpdate {
    Call(AcpToolCallState),
    /// A `tool_call_content_chunk` session update.
    ContentChunk(Value),
}

/// One flush counted in `pendingAcpTextFlushes` until its fiber ends or is interrupted.
struct PendingFlush;

impl Drop for PendingFlush {
    fn drop(&mut self) {
        PENDING_ACP_TEXT_FLUSHES.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `subagent.task.nativeTaskRef?.nativeId ?? subagent.task.id`.
pub fn subagent_native_task_id(subagent: &ActiveAcpSubagent) -> String {
    subagent
        .task
        .pointer("/nativeTaskRef/nativeId")
        .and_then(Value::as_str)
        .or_else(|| subagent.task["id"].as_str())
        .unwrap_or_default()
        .to_owned()
}

fn task_status(subagent: &ActiveAcpSubagent) -> &str {
    subagent.task["status"].as_str().unwrap_or_default()
}

fn non_null<'a>(data: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|value| !value.is_null())
}

fn owned_string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

impl AcpSession {
    fn current_segment(context: &AcpTurnRef, kind: AcpTextKind) -> Option<AcpTextSegmentRef> {
        text_stream_for(&mut lock(context), kind).current.clone()
    }

    /// `publishTextSegment`: a segment's first text emits at once; later changes coalesce into one
    /// snapshot per flush interval. Closing the segment makes a pending flush a no-op.
    pub async fn publish_text_segment(self: &Arc<Self>, context: &AcpTurnRef, kind: AcpTextKind) {
        let Some(segment) = Self::current_segment(context, kind) else {
            return;
        };
        let first = {
            let mut current = lock(&segment);
            if current.emitted {
                if current.dirty {
                    return;
                }
                current.dirty = true;
            }
            !current.emitted
        };
        if first {
            self.emit_text_segment(context, kind, false, None).await;
            return;
        }
        let pending = PENDING_ACP_TEXT_FLUSHES.fetch_add(1, Ordering::Relaxed) as u64 + 1;
        let flush = PendingFlush;
        let delay = Duration::from_millis(acp_text_flush_interval_ms(pending));
        let (session, context) = (Arc::clone(self), Arc::clone(context));
        self.session_scope.fork_in(async move {
            let _flush = flush;
            session.host.sleep(delay).await;
            session
                .emit_text_segment(&context, kind, false, Some(&segment))
                .await;
        });
    }

    /// `closeTextStream`.
    pub async fn close_text_stream(&self, context: &AcpTurnRef, kind: AcpTextKind) {
        let Some(segment) = Self::current_segment(context, kind) else {
            return;
        };
        self.emit_text_segment(context, kind, true, None).await;
        let mut turn = lock(context);
        let stream = text_stream_for(&mut turn, kind);
        let source_message_id = lock(&segment).source_message_id.clone();
        if let Some(source_message_id) = source_message_id {
            stream
                .closed_named_segments
                .insert(source_message_id, segment);
        }
        stream.current = None;
    }

    /// `closeTextStreams`.
    pub async fn close_text_streams(&self, context: &AcpTurnRef) {
        for kind in TEXT_KINDS {
            self.close_text_stream(context, kind).await;
        }
    }

    async fn close_other_text_streams(&self, context: &AcpTurnRef, kind: AcpTextKind) {
        for other in TEXT_KINDS {
            if other != kind {
                self.close_text_stream(context, other).await;
            }
        }
    }

    /// `openTextSegment`.
    pub fn open_text_segment(
        &self,
        context: &AcpTurnRef,
        kind: AcpTextKind,
        source_message_id: Option<&str>,
    ) -> AcpTextSegmentRef {
        let now = self.now();
        let mut turn = lock(context);
        let native_turn_id = turn.native_turn_id.clone();
        let stream = text_stream_for(&mut turn, kind);
        let closed = source_message_id.and_then(|id| stream.closed_named_segments.get(id));
        // A new object, so a flush scheduled before the close stays a no-op.
        let segment = match closed {
            Some(closed) => ActiveTextSegment {
                emitted: false,
                dirty: false,
                ..lock(closed).clone()
            },
            None => {
                let kind = kind.as_str();
                let native_item_id = match source_message_id {
                    None => format!("{native_turn_id}:{kind}:{}", stream.next_segment),
                    Some(id) => format!("{native_turn_id}:{kind}:message:{id}"),
                };
                stream.next_segment += 1;
                ActiveTextSegment {
                    native_item_id,
                    started_at: now,
                    source_message_id: source_message_id.map(str::to_owned),
                    text: String::new(),
                    emitted: false,
                    dirty: false,
                }
            }
        };
        let segment = Arc::new(Mutex::new(segment));
        stream.current = Some(Arc::clone(&segment));
        segment
    }

    /// `appendText`.
    pub async fn append_text(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        kind: AcpTextKind,
        text: &str,
        message_id: Option<&str>,
    ) {
        if text.is_empty() {
            return;
        }
        self.close_other_text_streams(context, kind).await;
        let source_message_id = message_id.filter(|id| !id.is_empty());
        let other_message = Self::current_segment(context, kind).is_some_and(|segment| {
            let segment = lock(&segment);
            matches!(
                (source_message_id, segment.source_message_id.as_deref()),
                (Some(next), Some(current)) if next != current
            )
        });
        if other_message {
            self.close_text_stream(context, kind).await;
        }
        let segment = match Self::current_segment(context, kind) {
            None => self.open_text_segment(context, kind, source_message_id),
            Some(segment) => {
                // Agents may omit the first messageId; retain projected identity until the first
                // later id.
                let mut current = lock(&segment);
                if current.source_message_id.is_none() {
                    current.source_message_id = source_message_id.map(str::to_owned);
                }
                drop(current);
                segment
            }
        };
        lock(&segment).text.push_str(text);
        self.publish_text_segment(context, kind).await;
    }

    /// `replaceText`.
    pub async fn replace_text(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        kind: AcpTextKind,
        text: &str,
        message_id: &str,
    ) {
        self.close_other_text_streams(context, kind).await;
        let current = Self::current_segment(context, kind)
            .filter(|segment| lock(segment).source_message_id.as_deref() == Some(message_id));
        let segment = match current {
            Some(segment) => segment,
            None => {
                self.close_text_stream(context, kind).await;
                self.open_text_segment(context, kind, Some(message_id))
            }
        };
        text.clone_into(&mut lock(&segment).text);
        self.publish_text_segment(context, kind).await;
    }

    /// `emitSubagentAssistant`.
    pub async fn emit_subagent_assistant(
        self: &Arc<Self>,
        subagent: &AcpSubagentRef,
        text: &str,
        mode: AcpSubagentTextMode,
        message_id: Option<&str>,
    ) {
        if text.is_empty() && mode == AcpSubagentTextMode::Append {
            return;
        }
        let (native_item_id, delayed) = {
            let mut current = lock(subagent);
            let native_item_id = format!(
                "{}:message:{}",
                subagent_native_task_id(&current),
                message_id.unwrap_or("result")
            );
            let previous = current.assistant_messages.get(&native_item_id).cloned();
            let delayed = mode == AcpSubagentTextMode::Append && previous.is_some();
            let message_text = match mode {
                AcpSubagentTextMode::Replace => text.to_owned(),
                AcpSubagentTextMode::Append => previous.unwrap_or_default() + text,
            };
            current
                .assistant_messages
                .insert(native_item_id.clone(), message_text.clone());
            current.assistant_text = message_text;
            if delayed {
                if current
                    .pending_assistant_messages
                    .contains_key(&native_item_id)
                {
                    return;
                }
                current
                    .pending_assistant_messages
                    .insert(native_item_id.clone(), ());
            } else {
                current.pending_assistant_messages.remove(&native_item_id);
            }
            (native_item_id, delayed)
        };
        if !delayed {
            self.write_subagent_assistant(subagent, &native_item_id, false)
                .await;
            return;
        }
        let (session, subagent) = (Arc::clone(self), Arc::clone(subagent));
        self.session_scope.fork_in(async move {
            session.host.sleep(ACP_SUBAGENT_TEXT_FLUSH_INTERVAL).await;
            session
                .write_subagent_assistant(&subagent, &native_item_id, true)
                .await;
        });
    }

    /// `flushPendingSubagentAssistant`. The caller holds `text_emission_permit`, so this also
    /// waited for a write in progress.
    pub fn flush_pending_subagent_assistant(&self, subagent: &AcpSubagentRef) {
        let pending: Vec<String> = lock(subagent)
            .pending_assistant_messages
            .keys()
            .map(str::to_owned)
            .collect();
        for native_item_id in pending {
            self.write_subagent_assistant_unlocked(subagent, &native_item_id, true);
        }
    }

    /// `flushSubagentAssistant`.
    pub async fn flush_subagent_assistant(&self, subagent: &AcpSubagentRef) {
        let _permit = self.text_emission_permit.take().await;
        self.flush_pending_subagent_assistant(subagent);
    }

    /// `writeSubagentAssistant`.
    pub async fn write_subagent_assistant(
        &self,
        subagent: &AcpSubagentRef,
        native_item_id: &str,
        only_if_pending: bool,
    ) {
        let _permit = self.text_emission_permit.take().await;
        self.write_subagent_assistant_unlocked(subagent, native_item_id, only_if_pending);
    }

    /// `writeSubagentAssistantUnlocked`. The caller holds `text_emission_permit`.
    pub fn write_subagent_assistant_unlocked(
        &self,
        subagent: &AcpSubagentRef,
        native_item_id: &str,
        only_if_pending: bool,
    ) {
        let ids = self.item_ids();
        let now = self.now();
        let mut current = lock(subagent);
        if only_if_pending
            && current
                .pending_assistant_messages
                .remove(native_item_id)
                .is_none()
        {
            return;
        }
        let Some(text) = current.assistant_messages.get(native_item_id).cloned() else {
            return;
        };
        let ordinal = resolve_subagent_child_ordinal(&mut current, native_item_id);
        let artifacts =
            make_subagent_conversation_artifacts(&MakeSubagentConversationArtifactsInput {
                message_id: ids.message(native_item_id),
                sender_thread_id: None,
                turn_item_id: ids.turn_item(native_item_id),
                thread_id: current.child_thread_id.clone(),
                root_node_id: current.child_root_node_id.clone(),
                provider_thread_id: owned_string(&current.task["providerThreadId"]),
                provider_turn_id: None,
                native_item_ref: Some(json!({
                    "driver": self.driver(),
                    "nativeId": native_item_id,
                    "strength": "weak",
                })),
                role: ConversationRole::Assistant,
                text,
                workflow_script: None,
                ordinal: i64::try_from(ordinal).unwrap_or(i64::MAX),
                now: json!(now),
            });
        self.emit_message(artifacts.message);
        self.emit_turn_item(artifacts.turn_item);
    }

    /// `projectSubagentNotification`; `notification` is a `SessionNotification`.
    pub async fn project_subagent_notification(
        self: &Arc<Self>,
        subagent: &AcpSubagentRef,
        notification: &Value,
        owner: &AcpTurnRef,
    ) {
        let update = &notification["update"];
        let message_id = update["messageId"].as_str();
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                if let Some(text) = acp_content_block_display_text(&update["content"]) {
                    self.emit_subagent_assistant(
                        subagent,
                        &text,
                        AcpSubagentTextMode::Append,
                        message_id,
                    )
                    .await;
                }
            }
            Some("tool_call_content_chunk") => self.project_subagent_tool(
                subagent,
                notification["sessionId"].as_str().unwrap_or_default(),
                AcpSubagentToolUpdate::ContentChunk(update.clone()),
                None,
                Some(owner),
            ),
            Some("agent_message") => {
                let Some(content) = update.get("content") else {
                    return;
                };
                let text = content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(acp_content_block_display_text)
                    .collect::<Vec<_>>()
                    .join("\n");
                self.emit_subagent_assistant(
                    subagent,
                    &text,
                    AcpSubagentTextMode::Replace,
                    message_id,
                )
                .await;
            }
            _ => {}
        }
    }

    /// `projectSubagentTool`.
    pub fn project_subagent_tool(
        &self,
        subagent: &AcpSubagentRef,
        session_id: &str,
        tool_call: AcpSubagentToolUpdate,
        projected_status: Option<AcpProjectedToolStatus>,
        owner: Option<&AcpTurnRef>,
    ) {
        let tool_call_id = match &tool_call {
            AcpSubagentToolUpdate::Call(tool) => tool.tool_call_id.clone(),
            AcpSubagentToolUpdate::ContentChunk(update) => {
                update["toolCallId"].as_str().unwrap_or_default().to_owned()
            }
        };
        // Everything below runs under the subagent's lock, so the outer locks are read first.
        let owner_interrupted = owner.map(|owner| lock(owner).interrupted);
        let root_session_id = self.with_state(|state| state.active_session_id.clone());
        let mut commands = self.embedded_terminal_commands(session_id, &tool_call_id);
        if let Some(root_session_id) = root_session_id {
            commands.extend(self.embedded_terminal_commands(&root_session_id, &tool_call_id));
        }
        let ids = self.item_ids();
        let now = self.now();
        let mut current = lock(subagent);
        let native_task_id = subagent_native_task_id(&current);
        let key = if current.child_session_id.as_deref() == Some(session_id) {
            format!("{native_task_id}:tool:{tool_call_id}")
        } else {
            format!("{native_task_id}:session:{session_id}:tool:{tool_call_id}")
        };
        current
            .tool_session_ids
            .insert(key.clone(), session_id.to_owned());
        let previous = current
            .tool_state
            .tools
            .get(&key)
            .map(|tool| tool.call.clone());
        let tool_call = match tool_call {
            AcpSubagentToolUpdate::Call(tool) => tool,
            AcpSubagentToolUpdate::ContentChunk(update) => {
                if update["content"]["type"].as_str() != Some("content") {
                    return;
                }
                let text = acp_content_block_display_text(&update["content"]["content"]);
                let Some(text) = text.filter(|text| !text.is_empty()) else {
                    return;
                };
                let content = append_tool_content_text(
                    previous.as_ref().and_then(|tool| tool.data.get("content")),
                    &text,
                );
                AcpToolCallState {
                    tool_call_id,
                    kind: None,
                    title: None,
                    status: None,
                    command: None,
                    detail: None,
                    data: Map::from_iter([("content".to_owned(), Value::Array(content))]),
                }
            }
        };
        let merged = merge_tool_call_state(previous.as_ref(), &tool_call);
        let mut projected_status = projected_status.or_else(|| {
            owner_interrupted.and_then(|interrupted| stopped_tool_status(interrupted, &merged))
        });
        if merged.status != Some(AcpToolCallStatus::Failed) {
            current.interrupted_tool_ids.remove(&key);
        }
        if projected_status == Some(AcpProjectedToolStatus::Interrupted) {
            current.interrupted_tool_ids.insert(key.clone());
        }
        if merged.status == Some(AcpToolCallStatus::Failed)
            && current.interrupted_tool_ids.contains(&key)
        {
            projected_status = Some(AcpProjectedToolStatus::Interrupted);
        }
        current.tool_state.tools.insert(
            key.clone(),
            AcpTurnTool {
                call: merged.clone(),
                background_command_task_id: None,
            },
        );
        if projected_status.is_none()
            && !should_persist_tool_update(
                &mut current.tool_state.tool_updates_skipped,
                &key,
                previous.as_ref(),
                &merged,
                merged.status,
            )
        {
            return;
        }
        let identity = extract_mcp_tool_call_identity(&merged, &commands);
        let status = projected_status.unwrap_or_else(|| tool_status(merged.status));
        let started_at = current
            .tool_state
            .tool_started_at
            .entry(key.clone())
            .or_insert_with(|| now.clone())
            .clone();
        let ordinal = resolve_subagent_child_ordinal(&mut current, &key);
        let title = merged
            .title
            .clone()
            .or_else(|| merged.kind.clone())
            .unwrap_or_else(|| "Tool".to_owned());
        let raw_output = non_null(&merged.data, "rawOutput");
        let mut turn_item = json!({
            "id": ids.turn_item(&key),
            "threadId": current.child_thread_id,
            "runId": null,
            "nodeId": current.child_root_node_id,
            "providerThreadId": current.task["providerThreadId"],
            "providerTurnId": null,
            "nativeItemRef": { "driver": self.driver(), "nativeId": key, "strength": "strong" },
            "parentItemId": null,
            "ordinal": ordinal,
            "status": status.as_str(),
            "title": title,
            "startedAt": started_at,
            "completedAt": completed_at_for_status(status, &now),
            "updatedAt": now,
            "type": "dynamic_tool",
        });
        let tool_name = match &identity {
            None => title,
            Some(identity) => {
                let (server, tool) = (json!(identity.server), json!(identity.tool));
                let output = raw_output.and_then(Value::as_object);
                let source = output
                    .and_then(|output| output.get("result"))
                    .and_then(Value::as_object)
                    .or(output)
                    .and_then(|output| output.get("_meta"))
                    .and_then(|meta| meta.get("source"));
                let presentation = mcp_tool_presentation(
                    McpToolPresentationInput {
                        server_name: Some(&server),
                        tool_name: Some(&tool),
                        source,
                        ..McpToolPresentationInput::default()
                    },
                    &|url| self.host.href(url),
                );
                if let (Some(item), Ok(Value::Object(presentation))) = (
                    turn_item.as_object_mut(),
                    serde_json::to_value(presentation),
                ) {
                    item.extend(presentation);
                }
                format!("{}.{}", identity.server, identity.tool)
            }
        };
        turn_item["toolName"] = json!(tool_name);
        turn_item["input"] = json!(non_null(&merged.data, "rawInput"));
        turn_item["output"] = json!(raw_output.or_else(|| non_null(&merged.data, "content")));
        self.emit_turn_item(turn_item);
    }

    /// `terminalizeSubagentTools`.
    pub fn terminalize_subagent_tools(&self, subagent: &AcpSubagentRef) {
        let open: Vec<(String, AcpToolCallState)> = {
            let current = lock(subagent);
            current
                .tool_state
                .tools
                .iter()
                .filter(|(_, tool)| {
                    matches!(
                        tool_status(tool.call.status),
                        AcpProjectedToolStatus::Running
                            | AcpProjectedToolStatus::Pending
                            | AcpProjectedToolStatus::Waiting
                    )
                })
                .filter_map(|(key, tool)| {
                    let session_id = current.tool_session_ids.get(key)?;
                    Some((session_id.clone(), tool.call.clone()))
                })
                .collect()
        };
        for (session_id, tool) in open {
            self.project_subagent_tool(
                subagent,
                &session_id,
                AcpSubagentToolUpdate::Call(AcpToolCallState {
                    status: Some(AcpToolCallStatus::Failed),
                    ..tool
                }),
                Some(AcpProjectedToolStatus::Interrupted),
                None,
            );
        }
    }

    /// `emitSubagent`. In `reported`, an omitted `suppressNormalTool` is `true`: TypeScript only
    /// ever compares it with `false`.
    pub async fn emit_subagent(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        reported: &AcpAdapterV2SubagentUpdate,
    ) {
        let driver = self.driver().to_owned();
        let ids = self.item_ids();
        let now = self.now();
        // A block, not `drop`: a guard still in scope at an await makes the future `!Send`.
        let (
            status,
            status_name,
            terminal,
            selection,
            completed_at,
            subagent,
            native_task_id,
            adopted,
            parent_thread_id,
            turn_provider_thread_id,
        ) = {
            let mut turn = lock(context);
            // Providers with cancellation detection already classify their subagent failures.
            let status = if self.flavor().is_cancelled_tool_call.is_none()
                && turn.interrupted
                && reported.status == AcpSubagentUpdateStatus::Failed
            {
                AcpSubagentUpdateStatus::Interrupted
            } else {
                reported.status
            };
            let status_name = status.as_str();
            let terminal = acp_subagent_status_is_terminal(status_name);
            // Hydration uses a new toolCallId but references the original child by subagent_id or task
            // id.
            let existing = turn
                .subagents
                .get(&reported.native_task_id)
                .or_else(|| {
                    turn.subagents_by_session_id
                        .get(reported.child_session_id.as_deref()?)
                })
                .cloned();
            match &existing {
                Some(existing) => {
                    let existing = lock(existing);
                    let current = task_status(&existing);
                    if acp_subagent_status_is_terminal(current) && !terminal {
                        return;
                    }
                    if current == status_name && terminal && existing.terminal_status_projected {
                        return;
                    }
                }
                // Empty-prompt hydration must match existing lineage; only spawn ACKs can create it.
                None => {
                    let hydration_only = reported.prompt.is_empty() && reported.title.is_none();
                    if hydration_only || !reported.suppress_normal_tool {
                        return;
                    }
                }
            }

            let selection = turn.input.model_selection.clone();
            let parent_provider_thread_id = turn.input.provider_thread["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let is_new = existing.is_none();
            let completed_at = terminal.then(|| now.clone());
            let subagent = existing.unwrap_or_else(|| {
                let native_task_id = &reported.native_task_id;
                let child_thread_id = self.id_allocator.subagent_thread(
                    &driver,
                    &selection.instance_id,
                    &format!("{}:task:{native_task_id}", turn.native_thread_id),
                );
                let turn_item_ordinal = resolve_item_ordinal(&mut turn, native_task_id);
                Arc::new(Mutex::new(ActiveAcpSubagent {
                    task: json!({
                        "id": ids.node(native_task_id),
                        "threadId": turn.input.thread_id,
                        "runId": turn.input.run_id,
                        "parentNodeId": turn.input.root_node_id,
                        "origin": "provider_native",
                        "createdBy": "agent",
                        "driver": driver,
                        "providerInstanceId": selection.instance_id,
                        "providerThreadId": null,
                        "childThreadId": child_thread_id,
                        "nativeTaskRef": {
                            "driver": driver,
                            "nativeId": native_task_id,
                            "strength": "strong",
                        },
                        "prompt": reported.prompt,
                        "title": reported.title,
                        "result": null,
                        "startedAt": now,
                    }),
                    child_thread_id,
                    child_root_node_id: ids.node(&format!("{native_task_id}:child-root")),
                    turn_item_id: ids.turn_item(native_task_id),
                    turn_item_ordinal,
                    provider_turn_id: turn.provider_turn_id.clone(),
                    parent_provider_thread_id: parent_provider_thread_id.clone(),
                    child_session_id: None,
                    assistant_text: String::new(),
                    assistant_messages: AcpOrderedMap::default(),
                    pending_assistant_messages: AcpOrderedMap::default(),
                    child_item_ordinals: HashMap::new(),
                    next_child_ordinal: 101,
                    terminal_status_projected: false,
                    tool_state: AcpToolState::default(),
                    interrupted_tool_ids: HashSet::new(),
                    tool_session_ids: HashMap::new(),
                }))
            });
            let mut current = lock(&subagent);
            let native_task_id = current
                .task
                .pointer("/nativeTaskRef/nativeId")
                .and_then(Value::as_str)
                .unwrap_or(&reported.native_task_id)
                .to_owned();
            let model = reported
                .model
                .as_deref()
                .map(js_trim)
                .filter(|model| !model.is_empty())
                .map(str::to_owned)
                .or_else(|| owned_string(&current.task["model"]).filter(|model| !model.is_empty()));
            current.task["model"] = json!(model);
            current.task["status"] = json!(status_name);
            if let Some(result) = &reported.result {
                current.task["result"] = json!(result);
            }
            current.task["completedAt"] = json!(completed_at);
            current.task["updatedAt"] = json!(now);
            turn.subagents
                .insert(native_task_id.clone(), Arc::clone(&subagent));

            if is_new {
                let mut child_selection = selection.clone();
                if let Some(model) = &model {
                    child_selection.model.clone_from(model);
                }
                let app_thread = make_subagent_child_thread(&MakeSubagentChildThreadInput {
                    parent_thread: turn.input.app_thread.clone(),
                    child_thread_id: current.child_thread_id.clone(),
                    parent_node_id: owned_string(&current.task["id"]).unwrap_or_default(),
                    active_provider_thread_id: None,
                    provider_instance_id: selection.instance_id.clone(),
                    model_selection: json!(child_selection),
                    title: subagent_thread_title(&SubagentThreadTitleInput {
                        parent_title: owned_string(&turn.input.app_thread["title"])
                            .unwrap_or_default(),
                        title: reported.title.clone(),
                        prompt: reported.prompt.clone(),
                        ordinal: i64::try_from(turn.subagents.len()).unwrap_or(i64::MAX),
                    }),
                    now: json!(now),
                    created_by: json!("agent"),
                    creation_source: json!("provider"),
                });
                self.emit_provider_event(ProviderAdapterV2Event::AppThreadCreated(
                    AppThreadCreated {
                        driver: driver.clone(),
                        app_thread,
                        create_only: None,
                    },
                ));
                let prompt_item_id = format!("{native_task_id}:prompt");
                let prompt =
                    make_subagent_conversation_artifacts(&MakeSubagentConversationArtifactsInput {
                        message_id: ids.message(&prompt_item_id),
                        sender_thread_id: Some(turn.input.thread_id.clone()),
                        turn_item_id: ids.turn_item(&prompt_item_id),
                        thread_id: current.child_thread_id.clone(),
                        root_node_id: current.child_root_node_id.clone(),
                        provider_thread_id: None,
                        provider_turn_id: None,
                        native_item_ref: Some(json!({
                            "driver": driver,
                            "nativeId": prompt_item_id,
                            "strength": "weak",
                        })),
                        role: ConversationRole::User,
                        text: reported.prompt.clone(),
                        workflow_script: None,
                        ordinal: 100,
                        now: json!(now),
                    });
                self.emit_message(prompt.message);
                self.emit_turn_item(prompt.turn_item);
            }

            let adopted = reported
                .child_session_id
                .clone()
                .filter(|_| current.child_session_id.is_none());
            let adopted = adopted.map(|child_session_id| {
                current.child_session_id = Some(child_session_id.clone());
                turn.subagents_by_session_id
                    .insert(child_session_id.clone(), Arc::clone(&subagent));
                let provider_thread = make_provider_thread(
                    AcpProviderThreadInput {
                        driver: &driver,
                        provider_instance_id: &selection.instance_id,
                        app_thread_id: json!(current.child_thread_id),
                        provider_session_id: json!(self.input.provider_session_id),
                        native_thread_id: &child_session_id,
                        owner_node_id: None,
                        forked_from: Some(json!({
                            "providerThreadId": parent_provider_thread_id,
                            "providerTurnId": turn.provider_turn_id,
                        })),
                        item_identity_version: ids.item_identity_version(),
                        now: &now,
                    },
                    |driver, instance_id, native_thread_id| {
                        self.id_allocator
                            .provider_thread(driver, instance_id, native_thread_id)
                    },
                );
                current.task["providerThreadId"] = provider_thread["id"].clone();
                let buffered = turn
                    .pending_subagent_notifications
                    .remove(&child_session_id)
                    .unwrap_or_default();
                (child_session_id, provider_thread, buffered)
            });
            let parent_thread_id = turn.input.thread_id.clone();
            drop(current);
            (
                status,
                status_name,
                terminal,
                selection,
                completed_at,
                subagent,
                native_task_id,
                adopted,
                parent_thread_id,
                parent_provider_thread_id,
            )
        };

        if let Some((child_session_id, provider_thread, buffered)) = adopted {
            self.with_state(|state| {
                state
                    .provider_thread_by_native_session_id
                    .insert(child_session_id, provider_thread.clone());
            });
            self.emit_provider_event(ProviderAdapterV2Event::ProviderThreadUpdated(
                ProviderThreadUpdated {
                    driver: driver.clone(),
                    provider_thread,
                    pending_background_work: None,
                    session_scoped: None,
                    retained_native_turn_ids: None,
                },
            ));
            for notification in &buffered {
                self.project_subagent_notification(&subagent, notification, context)
                    .await;
            }
        }

        self.flush_subagent_assistant(&subagent).await;
        // A failed child's result explains the failure; it is not the child's reply.
        if status != AcpSubagentUpdateStatus::Running
            && reported.status != AcpSubagentUpdateStatus::Failed
            && let Some(result) = &reported.result
            && lock(&subagent).assistant_text.is_empty()
        {
            self.emit_subagent_assistant(&subagent, result, AcpSubagentTextMode::Append, None)
                .await;
        }

        let mut current = lock(&subagent);
        let result = reported
            .result
            .clone()
            .or_else(|| owned_string(&current.task["result"]))
            .or_else(|| {
                (!current.assistant_text.is_empty()).then(|| current.assistant_text.clone())
            });
        current.task["status"] = json!(status_name);
        current.task["result"] = json!(result);
        current.task["completedAt"] = json!(completed_at);
        current.task["updatedAt"] = json!(now);
        let native_item_ref =
            json!({ "driver": driver, "nativeId": native_task_id, "strength": "strong" });
        let task = &current.task;
        self.emit_node(json!({
            "id": task["id"],
            "threadId": parent_thread_id,
            "runId": task["runId"],
            "parentNodeId": task["parentNodeId"],
            "rootNodeId": task["parentNodeId"],
            "kind": "subagent",
            "status": status_name,
            "countsForRun": false,
            "providerThreadId": turn_provider_thread_id,
            "providerTurnId": current.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": task["startedAt"],
            "completedAt": completed_at,
        }));
        self.emit_node(json!({
            "id": current.child_root_node_id,
            "threadId": current.child_thread_id,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": current.child_root_node_id,
            "kind": "root_turn",
            "status": status_name,
            "countsForRun": false,
            "providerThreadId": task["providerThreadId"],
            "providerTurnId": null,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": task["startedAt"],
            "completedAt": completed_at,
        }));
        self.emit_provider_event(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
            driver: driver.clone(),
            subagent: task.clone(),
        }));
        self.emit_turn_item(json!({
            "id": current.turn_item_id,
            "threadId": parent_thread_id,
            "runId": task["runId"],
            "nodeId": task["id"],
            "providerThreadId": turn_provider_thread_id,
            "providerTurnId": current.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "parentItemId": null,
            "ordinal": current.turn_item_ordinal,
            "status": status_name,
            "title": task["title"],
            "startedAt": task["startedAt"],
            "completedAt": completed_at,
            "updatedAt": now,
            "type": "subagent",
            "subagentId": task["id"],
            "origin": "provider_native",
            "driver": driver,
            "providerInstanceId": selection.instance_id,
            "childThreadId": current.child_thread_id,
            "prompt": task["prompt"],
            "result": result,
        }));
        if terminal {
            current.terminal_status_projected = true;
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::acp_session_test_support::{TestSession, subagent, turn};
    use super::*;

    const START: &str = "1970-01-01T00:00:00.000Z";

    fn types(events: &[Value]) -> Vec<&str> {
        events
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect()
    }

    /// `[role or type, text, streaming]` of every message.
    fn messages(events: &[Value]) -> Vec<Value> {
        events
            .iter()
            .filter(|event| event["type"] == "message.updated")
            .map(|event| {
                let message = &event["message"];
                json!([message["id"], message["text"], message["streaming"]])
            })
            .collect()
    }

    fn texts(turn: &AcpTurnRef, kind: AcpTextKind) -> Option<(String, Option<String>, String)> {
        AcpSession::current_segment(turn, kind).map(|segment| {
            let segment = lock(&segment);
            (
                segment.native_item_id.clone(),
                segment.source_message_id.clone(),
                segment.text.clone(),
            )
        })
    }

    fn assert_send(_: impl Send) {}

    /// The parts box these futures as `BoxFuture`. None of them runs here.
    #[tokio::test]
    async fn the_session_futures_are_send() {
        let test = TestSession::open(|_| {}).await;
        let (session, context, child) = (&test.session, turn(), subagent());
        let (kind, mode) = (AcpTextKind::Assistant, AcpSubagentTextMode::Append);
        let reported = update(AcpSubagentUpdateStatus::Running);
        assert_send(session.publish_text_segment(&context, kind));
        assert_send(session.close_text_stream(&context, kind));
        assert_send(session.close_text_streams(&context));
        assert_send(session.append_text(&context, kind, "", None));
        assert_send(session.replace_text(&context, kind, "", ""));
        assert_send(session.emit_subagent_assistant(&child, "", mode, None));
        assert_send(session.flush_subagent_assistant(&child));
        assert_send(session.write_subagent_assistant(&child, "", false));
        assert_send(session.project_subagent_notification(&child, &Value::Null, &context));
        assert_send(session.emit_subagent(&context, &reported));
        assert_send(session.emit_text_segment(&context, kind, false, None));
        assert_send(session.handle_runtime_termination_at_generation(0));
        assert_send(session.add_runtime_scope_finalizer());
        assert_send(session.read_modes());
        assert_send(session.emit_native_response_lifecycle("", None, None));
        assert_send(session.await_runtime_teardown());
        assert_send(session.run_runtime_callback_at_generation(0, async {}));
        assert_send(session.acknowledge_native_response(0, ""));
        assert_send(session.register_native_response_acknowledgement(
            0,
            "",
            super::super::node_status::AcpDeferred::new(),
        ));
        assert_send(session.await_native_response_acknowledgements(Vec::new()));
        assert_send(session.await_admitted_native_responses());
        assert_send(session.close_native_transport());
    }

    #[tokio::test]
    async fn later_text_waits_for_one_flush() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        let kind = AcpTextKind::Assistant;
        test.session.publish_text_segment(&context, kind).await;
        test.session.append_text(&context, kind, "a", None).await;
        assert_eq!(
            messages(&test.drain()),
            [json!(["message:native-turn:assistant:0", "a", true])]
        );
        test.session.append_text(&context, kind, "b", None).await;
        test.session.append_text(&context, kind, "c", None).await;
        test.settle().await;
        assert_eq!(lock(&test.host.sleeps).len(), 1);
        assert_eq!(test.drain(), Vec::<Value>::new());
        test.host.advance(Duration::from_secs(1));
        test.settle().await;
        assert_eq!(
            messages(&test.drain()),
            [json!(["message:native-turn:assistant:0", "abc", true])]
        );
    }

    #[tokio::test]
    async fn a_flush_after_the_close_or_a_reopen_does_nothing() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        let kind = AcpTextKind::Assistant;
        test.session
            .append_text(&context, kind, "a", Some("m"))
            .await;
        test.session
            .append_text(&context, kind, "b", Some("m"))
            .await;
        test.settle().await;
        test.session.close_text_stream(&context, kind).await;
        test.session.close_text_stream(&context, kind).await;
        assert_eq!(texts(&context, kind), None);
        test.session
            .append_text(&context, kind, "c", Some("m"))
            .await;
        let id = "message:native-turn:assistant:message:m";
        assert_eq!(
            messages(&test.drain()),
            [
                json!([id, "a", true]),
                json!([id, "ab", false]),
                json!([id, "abc", true]),
            ]
        );
        test.host.advance(Duration::from_secs(1));
        test.settle().await;
        assert_eq!(test.drain(), Vec::<Value>::new());
        assert_eq!(lock(&context).assistant.next_segment, 1);
    }

    #[tokio::test]
    async fn closing_the_session_drops_a_waiting_flush() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        for text in ["a", "b"] {
            test.session
                .append_text(&context, AcpTextKind::Assistant, text, None)
                .await;
        }
        test.settle().await;
        test.drain();
        test.session.session_scope.close().await;
        test.host.advance(Duration::from_secs(1));
        test.settle().await;
        assert_eq!(test.drain(), Vec::<Value>::new());
    }

    #[tokio::test]
    async fn text_of_another_kind_or_message_closes_the_segment() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        let (assistant, reasoning) = (AcpTextKind::Assistant, AcpTextKind::Reasoning);
        test.session
            .append_text(&context, assistant, "", None)
            .await;
        assert_eq!(texts(&context, assistant), None);
        test.session
            .append_text(&context, assistant, "a", Some(""))
            .await;
        test.session
            .append_text(&context, assistant, "b", Some("m1"))
            .await;
        assert_eq!(
            texts(&context, assistant),
            Some((
                "native-turn:assistant:0".to_owned(),
                Some("m1".to_owned()),
                "ab".to_owned()
            ))
        );
        test.session
            .append_text(&context, assistant, "c", None)
            .await;
        test.session
            .append_text(&context, assistant, "d", Some("m2"))
            .await;
        assert_eq!(
            texts(&context, assistant),
            Some((
                "native-turn:assistant:message:m2".to_owned(),
                Some("m2".to_owned()),
                "d".to_owned()
            ))
        );
        test.session
            .append_text(&context, reasoning, "e", None)
            .await;
        assert_eq!(texts(&context, assistant), None);
        test.session.close_text_streams(&context).await;
        assert_eq!(texts(&context, reasoning), None);
        let closed: Vec<Value> = messages(&test.drain())
            .into_iter()
            .filter(|message| message[2] == false)
            .collect();
        assert_eq!(
            closed,
            [
                json!(["message:native-turn:assistant:0", "abc", false]),
                json!(["message:native-turn:assistant:message:m2", "d", false]),
            ]
        );
    }

    #[tokio::test]
    async fn replaces_the_text_of_one_message() {
        let test = TestSession::open(|_| {}).await;
        let context = turn();
        let kind = AcpTextKind::Assistant;
        let text = || texts(&context, kind).unwrap().2;
        test.session
            .append_text(&context, AcpTextKind::User, "u", None)
            .await;
        test.session.replace_text(&context, kind, "one", "m1").await;
        assert_eq!(texts(&context, AcpTextKind::User), None);
        test.session.replace_text(&context, kind, "two", "m1").await;
        assert_eq!(text(), "two");
        assert!(lock(&context).assistant.closed_named_segments.is_empty());
        test.session.replace_text(&context, kind, "", "m2").await;
        assert_eq!(text(), "");
        assert_eq!(lock(&context).assistant.closed_named_segments.len(), 1);
    }

    #[tokio::test]
    async fn subagent_text_emits_first_then_waits() {
        let mut test = TestSession::open(|_| {}).await;
        let child = subagent();
        let (append, replace) = (AcpSubagentTextMode::Append, AcpSubagentTextMode::Replace);
        let emit = async |text: &str, mode, id| {
            test.session
                .emit_subagent_assistant(&child, text, mode, id)
                .await;
        };
        emit("", append, None).await;
        emit("a", append, None).await;
        emit("b", append, None).await;
        emit("c", append, None).await;
        test.settle().await;
        assert_eq!(*lock(&test.host.sleeps), [Duration::from_millis(400)]);
        test.host.advance(Duration::from_millis(400));
        test.settle().await;
        emit("d", append, None).await;
        emit("z", replace, None).await;
        emit("", replace, Some("m")).await;
        test.settle().await;
        test.host.advance(Duration::from_millis(400));
        test.settle().await;
        assert_eq!(lock(&child).assistant_text, "");
        let events = test.drain();
        let message =
            |id: &str, text: &str| json!([format!("message:task:message:{id}"), text, false]);
        assert_eq!(
            messages(&events),
            [
                message("result", "a"),
                message("result", "abc"),
                message("result", "z"),
                message("m", ""),
            ]
        );
        let ordinals: Vec<&Value> = events
            .iter()
            .filter(|event| event["type"] == "turn_item.updated")
            .map(|event| &event["turnItem"]["ordinal"])
            .collect();
        assert_eq!(ordinals, [101, 101, 101, 102]);
        assert_eq!(events[0]["message"]["threadId"], "child-thread");
        assert_eq!(
            events[1]["turnItem"]["providerThreadId"],
            "provider-thread:child"
        );
    }

    #[tokio::test]
    async fn flushes_waiting_subagent_text_at_once() {
        let mut test = TestSession::open(|_| {}).await;
        let child = subagent();
        for text in ["a", "b"] {
            test.session
                .emit_subagent_assistant(&child, text, AcpSubagentTextMode::Append, None)
                .await;
        }
        test.drain();
        test.session.flush_subagent_assistant(&child).await;
        test.session.flush_subagent_assistant(&child).await;
        test.session
            .write_subagent_assistant(&child, "unknown", false)
            .await;
        assert_eq!(
            messages(&test.drain()),
            [json!(["message:task:message:result", "ab", false])]
        );
    }

    #[tokio::test]
    async fn projects_the_notifications_of_a_subagent() {
        let mut test = TestSession::open(|_| {}).await;
        let (child, owner) = (subagent(), turn());
        let text = |text: &str| json!({ "type": "text", "text": text });
        for update in [
            json!({"sessionUpdate": "agent_message_chunk", "content": text("a"), "messageId": "m"}),
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "unknown"}}),
            json!({"sessionUpdate": "agent_message", "messageId": "m"}),
            json!({"sessionUpdate": "agent_message", "content": [text("b"), text("c")], "messageId": "m"}),
            json!({"sessionUpdate": "agent_message", "content": null, "messageId": "n"}),
            json!({"sessionUpdate": "plan"}),
            json!({"sessionUpdate": "tool_call_content_chunk", "toolCallId": "t",
                "content": {"type": "content", "content": text("out")}}),
        ] {
            test.session
                .project_subagent_notification(
                    &child,
                    &json!({ "sessionId": "child", "update": update }),
                    &owner,
                )
                .await;
        }
        let events = test.drain();
        assert_eq!(
            messages(&events),
            [
                json!(["message:task:message:m", "a", false]),
                json!(["message:task:message:m", "b\nc", false]),
                json!(["message:task:message:n", "", false]),
            ]
        );
        let item = &events.last().unwrap()["turnItem"];
        assert_eq!(item["id"], "item:task:tool:t");
        assert_eq!(
            item["output"],
            json!([{"type": "content", "content": text("out")}])
        );
    }

    fn call(status: Option<AcpToolCallStatus>, data: Value) -> AcpToolCallState {
        AcpToolCallState {
            tool_call_id: "t".to_owned(),
            kind: Some("execute".to_owned()),
            title: Some("Run".to_owned()),
            status,
            command: None,
            detail: None,
            data: data.as_object().cloned().unwrap(),
        }
    }

    #[tokio::test]
    async fn projects_a_subagent_tool() {
        let mut test = TestSession::open(|_| {}).await;
        let child = subagent();
        let project = |tool: AcpToolCallState, session_id: &str| {
            test.session.project_subagent_tool(
                &child,
                session_id,
                AcpSubagentToolUpdate::Call(tool),
                None,
                None,
            );
        };
        let running = || {
            call(
                Some(AcpToolCallStatus::InProgress),
                json!({"rawInput": {"a": 1}}),
            )
        };
        project(running(), "child");
        project(running(), "child");
        test.host.advance(Duration::from_millis(1));
        project(
            call(
                Some(AcpToolCallStatus::Completed),
                json!({"rawOutput": "ok"}),
            ),
            "child",
        );
        project(running(), "nested");
        let events = test.drain();
        assert_eq!(events.len(), 3);
        let end = "1970-01-01T00:00:00.001Z";
        assert_eq!(
            events[1],
            json!({
                "type": "turn_item.updated",
                "driver": "test",
                "turnItem": {
                    "id": "item:task:tool:t",
                    "threadId": "child-thread",
                    "runId": null,
                    "nodeId": "child-root",
                    "providerThreadId": "provider-thread:child",
                    "providerTurnId": null,
                    "nativeItemRef": { "driver": "test", "nativeId": "task:tool:t", "strength": "strong" },
                    "parentItemId": null,
                    "ordinal": 101,
                    "status": "completed",
                    "title": "Run",
                    "startedAt": START,
                    "completedAt": end,
                    "updatedAt": end,
                    "type": "dynamic_tool",
                    "toolName": "Run",
                    "input": { "a": 1 },
                    "output": "ok",
                },
            })
        );
        let nested = &events[2]["turnItem"];
        assert_eq!(
            json!([
                nested["id"],
                nested["ordinal"],
                nested["status"],
                nested["completedAt"]
            ]),
            json!(["item:task:session:nested:tool:t", 102, "running", null])
        );
    }

    #[tokio::test]
    async fn names_a_subagent_tool_without_title_and_ignores_empty_chunks() {
        let mut test = TestSession::open(|_| {}).await;
        let child = subagent();
        let chunk = |id: &str, content: Value| {
            test.session.project_subagent_tool(
                &child,
                "child",
                AcpSubagentToolUpdate::ContentChunk(
                    json!({ "toolCallId": id, "content": content }),
                ),
                None,
                None,
            );
        };
        chunk("t", json!({ "type": "diff" }));
        chunk(
            "t",
            json!({ "type": "content", "content": { "type": "text", "text": "" } }),
        );
        chunk(
            "t",
            json!({ "type": "content", "content": { "type": "text", "text": "x" } }),
        );
        test.session.project_subagent_tool(
            &child,
            "child",
            AcpSubagentToolUpdate::Call(AcpToolCallState {
                tool_call_id: "k".to_owned(),
                title: None,
                ..call(None, json!({}))
            }),
            None,
            None,
        );
        let events = test.drain();
        let named: Vec<Value> = events
            .iter()
            .map(|event| {
                let item = &event["turnItem"];
                json!([
                    item["title"],
                    item["toolName"],
                    item["status"],
                    item["input"]
                ])
            })
            .collect();
        assert_eq!(
            named,
            [
                json!(["Tool", "Tool", "running", null]),
                json!(["execute", "execute", "running", null]),
            ]
        );
    }

    #[tokio::test]
    async fn an_mcp_tool_carries_its_server_and_tool() {
        let mut test = TestSession::open(|_| {}).await;
        let tool = call(
            Some(AcpToolCallStatus::Completed),
            json!({"rawInput": {"ServerName": "files", "ToolName": "read"}}),
        );
        let identity = extract_mcp_tool_call_identity(&tool, &[]).unwrap();
        test.session.project_subagent_tool(
            &subagent(),
            "child",
            AcpSubagentToolUpdate::Call(tool),
            None,
            None,
        );
        let item = &test.drain()[0]["turnItem"];
        assert_eq!(
            item["toolName"],
            format!("{}.{}", identity.server, identity.tool)
        );
        assert_eq!(item["title"], "read");
    }

    #[tokio::test]
    async fn a_stopped_subagent_tool_stays_interrupted() {
        let mut test = TestSession::open(|_| {}).await;
        let (child, owner) = (subagent(), turn());
        let project = |status, projected, owner: Option<&AcpTurnRef>| {
            test.session.project_subagent_tool(
                &child,
                "child",
                AcpSubagentToolUpdate::Call(call(Some(status), json!({}))),
                projected,
                owner,
            );
        };
        project(AcpToolCallStatus::InProgress, None, Some(&owner));
        test.session.terminalize_subagent_tools(&child);
        test.session.terminalize_subagent_tools(&child);
        project(AcpToolCallStatus::Failed, None, None);
        project(AcpToolCallStatus::Completed, None, None);
        project(AcpToolCallStatus::Failed, None, Some(&owner));
        lock(&owner).interrupted = true;
        project(AcpToolCallStatus::Failed, None, Some(&owner));
        let statuses: Vec<Value> = test
            .drain()
            .into_iter()
            .map(|event| event["turnItem"]["status"].clone())
            .collect();
        assert_eq!(
            statuses,
            [
                "running",
                "interrupted",
                "interrupted",
                "completed",
                "failed",
                "interrupted"
            ]
        );
    }

    fn update(status: AcpSubagentUpdateStatus) -> AcpAdapterV2SubagentUpdate {
        AcpAdapterV2SubagentUpdate {
            native_task_id: "task".to_owned(),
            prompt: "Look".to_owned(),
            title: Some("Finder".to_owned()),
            model: Some(" small ".to_owned()),
            status,
            child_session_id: None,
            result: None,
            suppress_normal_tool: true,
        }
    }

    #[tokio::test]
    async fn creates_a_subagent_with_its_thread_and_prompt() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        test.session
            .emit_subagent(&context, &update(AcpSubagentUpdateStatus::Running))
            .await;
        let events = test.drain();
        assert_eq!(
            types(&events),
            [
                "app_thread.created",
                "message.updated",
                "turn_item.updated",
                "node.updated",
                "node.updated",
                "subagent.updated",
                "turn_item.updated",
            ]
        );
        let thread = &events[0]["appThread"];
        assert_eq!(
            json!([
                thread["id"],
                thread["title"],
                thread["modelSelection"]["model"]
            ]),
            json!(["child-thread:root:task:task", "Finder", "small"])
        );
        assert_eq!(
            json!([
                events[1]["message"]["role"],
                events[1]["message"]["text"],
                events[2]["turnItem"]["ordinal"]
            ]),
            json!(["user", "Look", 100])
        );
        let reference = json!({ "driver": "test", "nativeId": "task", "strength": "strong" });
        assert_eq!(
            events[3]["node"],
            json!({
                "id": "node:task",
                "threadId": "thread",
                "runId": "run",
                "parentNodeId": "root-node",
                "rootNodeId": "root-node",
                "kind": "subagent",
                "status": "running",
                "countsForRun": false,
                "providerThreadId": "provider-thread",
                "providerTurnId": "provider-turn",
                "nativeItemRef": reference,
                "runtimeRequestId": null,
                "checkpointScopeId": null,
                "startedAt": START,
                "completedAt": null,
            })
        );
        assert_eq!(
            events[4]["node"],
            json!({
                "id": "node:task:child-root",
                "threadId": "child-thread:root:task:task",
                "runId": null,
                "parentNodeId": null,
                "rootNodeId": "node:task:child-root",
                "kind": "root_turn",
                "status": "running",
                "countsForRun": false,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": reference,
                "runtimeRequestId": null,
                "checkpointScopeId": null,
                "startedAt": START,
                "completedAt": null,
            })
        );
        assert_eq!(
            events[5]["subagent"],
            json!({
                "id": "node:task",
                "threadId": "thread",
                "runId": "run",
                "parentNodeId": "root-node",
                "origin": "provider_native",
                "createdBy": "agent",
                "driver": "test",
                "providerInstanceId": "instance",
                "providerThreadId": null,
                "childThreadId": "child-thread:root:task:task",
                "nativeTaskRef": reference,
                "prompt": "Look",
                "title": "Finder",
                "result": null,
                "startedAt": START,
                "model": "small",
                "status": "running",
                "completedAt": null,
                "updatedAt": START,
            })
        );
        assert_eq!(
            events[6]["turnItem"],
            json!({
                "id": "item:task",
                "threadId": "thread",
                "runId": "run",
                "nodeId": "node:task",
                "providerThreadId": "provider-thread",
                "providerTurnId": "provider-turn",
                "nativeItemRef": reference,
                "parentItemId": null,
                "ordinal": 201,
                "status": "running",
                "title": "Finder",
                "startedAt": START,
                "completedAt": null,
                "updatedAt": START,
                "type": "subagent",
                "subagentId": "node:task",
                "origin": "provider_native",
                "driver": "test",
                "providerInstanceId": "instance",
                "childThreadId": "child-thread:root:task:task",
                "prompt": "Look",
                "result": null,
            })
        );
    }

    #[tokio::test]
    async fn hydration_alone_creates_no_subagent() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        let running = || update(AcpSubagentUpdateStatus::Running);
        for ignored in [
            AcpAdapterV2SubagentUpdate {
                prompt: String::new(),
                title: None,
                ..running()
            },
            AcpAdapterV2SubagentUpdate {
                suppress_normal_tool: false,
                ..running()
            },
        ] {
            test.session.emit_subagent(&context, &ignored).await;
        }
        assert_eq!(test.drain(), Vec::<Value>::new());
        assert!(lock(&context).subagents.is_empty());
    }

    #[tokio::test]
    async fn adopts_the_child_session_and_replays_its_updates() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        lock(&context).pending_subagent_notifications.insert(
            "child".to_owned(),
            vec![json!({
                "sessionId": "child",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "early" },
                },
            })],
        );
        let mut started = update(AcpSubagentUpdateStatus::Running);
        started.child_session_id = Some("child".to_owned());
        test.session.emit_subagent(&context, &started).await;
        let events = test.drain();
        assert_eq!(
            types(&events)[3..6],
            [
                "provider_thread.updated",
                "message.updated",
                "turn_item.updated"
            ]
        );
        let thread = &events[3]["providerThread"];
        assert_eq!(
            json!([
                thread["id"],
                thread["status"],
                thread["appThreadId"],
                thread["providerSessionId"],
                thread["forkedFrom"],
                thread["nativeMetadata"],
            ]),
            json!([
                "provider-thread:child", "idle", "child-thread:root:task:task", "provider-session",
                {"providerThreadId": "provider-thread", "providerTurnId": "provider-turn"}, null,
            ])
        );
        assert_eq!(events[4]["message"]["text"], "early");
        assert_eq!(
            events[7]["node"]["providerThreadId"],
            "provider-thread:child"
        );
        assert!(test.session.with_state(|state| {
            state
                .provider_thread_by_native_session_id
                .contains_key("child")
        }));
        assert!(lock(&context).pending_subagent_notifications.is_empty());

        // A new tool call id finds the same subagent by its session.
        let mut hydrated = update(AcpSubagentUpdateStatus::Completed);
        hydrated.native_task_id = "hydration".to_owned();
        hydrated.child_session_id = Some("child".to_owned());
        hydrated.prompt = String::new();
        hydrated.title = None;
        hydrated.model = None;
        test.session.emit_subagent(&context, &hydrated).await;
        let events = test.drain();
        assert_eq!(
            types(&events),
            [
                "node.updated",
                "node.updated",
                "subagent.updated",
                "turn_item.updated"
            ]
        );
        let task = &events[2]["subagent"];
        assert_eq!(
            json!([
                task["id"],
                task["prompt"],
                task["model"],
                task["status"],
                task["result"]
            ]),
            json!(["node:task", "Look", "small", "completed", "early"])
        );
        assert_eq!(lock(&context).subagents.len(), 1);
    }

    #[tokio::test]
    async fn a_result_becomes_the_reply_unless_the_child_failed_or_spoke() {
        for (status, result, spoken, expected) in [
            (AcpSubagentUpdateStatus::Completed, Some("done"), "", 1),
            (AcpSubagentUpdateStatus::Completed, None, "", 0),
            (AcpSubagentUpdateStatus::Completed, Some("done"), "said", 0),
            (AcpSubagentUpdateStatus::Failed, Some("boom"), "", 0),
            (AcpSubagentUpdateStatus::Running, Some("part"), "", 0),
        ] {
            let mut test = TestSession::open(|_| {}).await;
            let context = turn();
            test.session
                .emit_subagent(&context, &update(AcpSubagentUpdateStatus::Running))
                .await;
            let child = lock(&context).subagents.get("task").unwrap().clone();
            lock(&child).assistant_text = spoken.to_owned();
            test.drain();
            let mut ended = update(status);
            ended.result = result.map(str::to_owned);
            test.session.emit_subagent(&context, &ended).await;
            assert_eq!(messages(&test.drain()).len(), expected);
        }
    }

    #[tokio::test]
    async fn a_projected_terminal_status_is_final() {
        let mut test = TestSession::open(|_| {}).await;
        let context = turn();
        let session = Arc::clone(&test.session);
        let emit = async |status| {
            session.emit_subagent(&context, &update(status)).await;
        };
        emit(AcpSubagentUpdateStatus::Completed).await;
        test.drain();
        emit(AcpSubagentUpdateStatus::Running).await;
        emit(AcpSubagentUpdateStatus::Completed).await;
        assert_eq!(test.drain(), Vec::<Value>::new());
        emit(AcpSubagentUpdateStatus::Failed).await;
        assert_eq!(test.drain()[0]["node"]["status"], "failed");
        let child = lock(&context).subagents.get("task").unwrap().clone();
        lock(&child).terminal_status_projected = false;
        emit(AcpSubagentUpdateStatus::Failed).await;
        assert_eq!(test.drain().len(), 4);
        assert!(lock(&child).terminal_status_projected);
    }

    #[tokio::test]
    async fn a_failure_after_stop_is_an_interruption() {
        let status = async |detects: bool| {
            let mut test = TestSession::open(|flavor| {
                if detects {
                    flavor.is_cancelled_tool_call = Some(Arc::new(|_| false));
                }
            })
            .await;
            let context = turn();
            lock(&context).interrupted = true;
            test.session
                .emit_subagent(&context, &update(AcpSubagentUpdateStatus::Failed))
                .await;
            test.drain().last().unwrap()["turnItem"]["status"].clone()
        };
        assert_eq!(status(false).await, "interrupted");
        assert_eq!(status(true).await, "failed");
    }
}
