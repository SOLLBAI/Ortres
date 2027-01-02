#![allow(dead_code)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `markPendingInjectedReport` to
//! `emitTool`: one tool update of a turn, projected to its node and turn item.

use std::sync::{Arc, MutexGuard};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::AcpBackgroundTaskStatus;
use super::acp_completed_turn_should_terminalize_tool::should_persist_tool_update;
use super::acp_mcp_call_launcher::{acp_mcp_tool_call_output, non_empty_text, text_from_unknown};
use super::acp_model_selection_error::AcpBackgroundToolMutation;
use super::acp_negotiated_flag::AcpSubagentUpdateStatus;
use super::acp_session::AcpSession;
use super::acp_session_parts::{AcpAdapterParts, AcpEmitToolPart, AcpSessionRef};
use super::acp_session_scope::lock;
use super::close_agent_request::{AcpTextKind, resolve_item_ordinal, text_stream_for};
use super::command_exit_code::{
    acp_backend_web_search, acp_projected_command_exit_code, acp_tool_call_diff_patch,
    acp_tool_call_diff_unpreviewable, acp_tool_call_snippet_edit, command_exit_code,
    path_from_tool_call, resolved_path_info, structured_file_changes,
};
use super::compact_tool_output::{
    HTML_RENDER_TOOL_NAME, compact_t3_mcp_tool_output, html_render_from_tool_item,
    html_render_reference_json, tool_output_is_error,
};
use super::native_child::{
    append_tool_output_text, is_monitor_end_notice_text, set_tool_output_text, tool_output_text,
};
use super::node_status::{
    AcpBackgroundCommandResult, AcpBackgroundCommandStatus, AcpProjectedToolStatus, AcpTurnRef,
    AcpTurnTool, ActiveAcpTurn, completed_at_for_status, node_status, stopped_tool_status,
    tool_status,
};
use crate::acp_mcp_identity::{AcpMcpToolCallIdentity, extract_mcp_tool_call_identity};
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus, merge_tool_call_state};
use crate::mcp_tool_presentation::{McpToolPresentationInput, mcp_tool_presentation};
use crate::server_client_policy::unknown_record;
use crate::server_mcp_provider_sessions::{PageInput, hash_tool_input};
use crate::t3_mcp_tools::resolve_t3_mcp_tool_id;
use crate::tool_activity_presentation::{
    format_read_tool_label, format_search_tool_label, search_tool_label_parts,
};
use ortres_shared::grep_output::parse_grep_output;
use ortres_shared::js_json::number_text;
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::media_preview::is_workspace_image_preview_path;

const INJECTED_REPORT_TIMEOUT: Duration = Duration::from_millis(25_000);
const COMPACTION_TOOL_PREFIX: &str = "acp-compaction:";
const VIEWED_IMAGE_PATH_LIMIT: usize = 4096;

/// What the second half of `emitTool` works with.
struct AcpToolProjection<'a> {
    previous: Option<&'a AcpToolCallState>,
    tool_call: &'a AcpToolCallState,
    projected_status: Option<AcpProjectedToolStatus>,
    status: AcpProjectedToolStatus,
}

impl AcpToolProjection<'_> {
    fn data(&self, key: &str) -> Option<&Value> {
        self.tool_call.data.get(key)
    }

    /// `rawInput` when it is a record.
    fn raw_input(&self) -> Option<&Map<String, Value>> {
        self.data("rawInput").and_then(unknown_record)
    }

    /// `toolCall.data.rawOutput ?? toolCall.data.content`.
    fn raw_output(&self) -> Option<&Value> {
        reported_output(self.tool_call)
    }
}

fn reported_output(tool_call: &AcpToolCallState) -> Option<&Value> {
    tool_call
        .data
        .get("rawOutput")
        .filter(|output| !output.is_null())
        .or_else(|| tool_call.data.get("content"))
}

fn trimmed<'a>(record: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a str> {
    record?
        .get(key)?
        .as_str()
        .map(js_trim)
        .filter(|text| !text.is_empty())
}

fn is_open(status: AcpProjectedToolStatus) -> bool {
    matches!(
        status,
        AcpProjectedToolStatus::Pending | AcpProjectedToolStatus::Running
    )
}

fn page_input(input: &Map<String, Value>) -> PageInput {
    let field = |key: &str| input.get(key).cloned();
    PageInput {
        html: field("html"),
        path: field("path"),
        title: field("title"),
        height: field("height"),
    }
}

/// `String(output)` of a value that is neither an object nor an array.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number
            .as_f64()
            .map_or_else(|| number.to_string(), number_text),
        other => other.to_string(),
    }
}

/// The output of a failed MCP call that keeps the error flag its unwrapping dropped.
fn error_envelope(output: Option<Value>, raw_result: Option<&Value>) -> Value {
    if let Some(raw_result) =
        raw_result.filter(|result| result.is_object() && tool_output_is_error(Some(result)))
    {
        return raw_result.clone();
    }
    match output {
        None => json!({ "isError": true }),
        Some(content @ Value::Array(_)) => json!({ "isError": true, "content": content }),
        Some(Value::Object(mut output)) => {
            output.insert("isError".to_owned(), json!(true));
            Value::Object(output)
        }
        Some(other) => json!({
            "isError": true,
            "content": [{ "type": "text", "text": js_string(&other) }],
        }),
    }
}

/// The label of a web search: its title without a trailing colon, and without the tool name
/// Antigravity uses ("Running search_web").
fn web_search_label(title: Option<&Value>, fallback: &str) -> String {
    let label = non_empty_text(title, fallback);
    let label = label
        .trim_end_matches(is_js_space)
        .strip_suffix(':')
        .unwrap_or(&label);
    let lower = js_trim(label).to_lowercase();
    let name = ["running", "run"]
        .into_iter()
        .find_map(|verb| {
            lower
                .strip_prefix(verb)
                .filter(|rest| rest.starts_with(is_js_space))
        })
        .map_or(lower.as_str(), js_trim);
    if matches!(name, "web_search" | "search_web") {
        "Web search".to_owned()
    } else {
        label.to_owned()
    }
}

fn set(item: &mut Map<String, Value>, fields: Value) {
    if let Value::Object(fields) = fields {
        item.extend(fields);
    }
}

fn set_some(item: &mut Map<String, Value>, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        item.insert(key.to_owned(), value.into());
    }
}

impl AcpSession {
    /// `markPendingInjectedReport`: a settled turn waits up to 25 seconds for the agent's report.
    pub fn mark_pending_injected_report(self: &Arc<Self>, context: &AcpTurnRef, task_id: &str) {
        {
            let mut turn = lock(context);
            if !turn.prompt_settled || !turn.pending_injected_report.insert(task_id.to_owned()) {
                return;
            }
        }
        let (session, context, task_id) =
            (Arc::clone(self), Arc::clone(context), task_id.to_owned());
        self.session_scope.fork_in(async move {
            session.host.sleep(INJECTED_REPORT_TIMEOUT).await;
            {
                let mut turn = lock(&context);
                if turn.finalized || !turn.pending_injected_report.remove(&task_id) {
                    return;
                }
            }
            session
                .parts
                .rearm_deferred_finalize(&session, &context)
                .await;
        });
    }

    /// `clearMidTurnUnreportedTaskIds`.
    pub fn clear_mid_turn_unreported_task_ids(&self, task_ids: &[String]) {
        self.with_state(|state| {
            for task_id in task_ids {
                state.mid_turn_unreported_completed_task_ids.remove(task_id);
            }
        });
    }

    fn mark_background_task_handled(&self, task_id: &str) {
        self.with_state(|state| {
            state
                .handled_background_task_ids_in_active_turn
                .insert(task_id.to_owned());
            state.mid_turn_unreported_completed_task_ids.remove(task_id);
        });
    }

    /// Merges `incoming` into the turn's tool. Returns the tool before and after, the merged
    /// status before normalization, and the background task id.
    fn merge_turn_tool(
        &self,
        context: &AcpTurnRef,
        incoming: &AcpToolCallState,
    ) -> (
        Option<AcpTurnTool>,
        AcpToolCallState,
        Option<AcpToolCallStatus>,
        Option<String>,
    ) {
        let flavor = self.flavor();
        loop {
            let previous = lock(context)
                .tool_state
                .tools
                .get(&incoming.tool_call_id)
                .cloned();
            let merged = merge_tool_call_state(previous.as_ref().map(|tool| &tool.call), incoming);
            let merged_status = merged.status;
            let normalized = match &flavor.normalize_tool_call {
                Some(normalize) => normalize(&merged),
                None => merged,
            };
            let background_task_id = flavor
                .extract_background_task_id
                .as_ref()
                .and_then(|extract| extract(&normalized));
            let is_command = flavor
                .is_background_command_tool
                .as_ref()
                .is_some_and(|is_command| is_command(&normalized));
            let command_task_id = if is_command {
                background_task_id.clone()
            } else {
                previous
                    .as_ref()
                    .and_then(|tool| tool.background_command_task_id.clone())
            };

            let mut turn = lock(context);
            // The flavor ran without the turn's lock; start over if another update came between.
            if turn.tool_state.tools.get(&incoming.tool_call_id) != previous.as_ref() {
                continue;
            }
            let mut tool_call = normalized;
            if let Some(command_task_id) = &command_task_id {
                match turn.background_commands.get(command_task_id).cloned() {
                    None => turn
                        .background_commands
                        .insert(command_task_id.clone(), None),
                    Some(Some(completion)) if turn.prompt_settled => {
                        // Preserve hydrated output; only a replayed start ACK needs its output
                        // restored.
                        if let Some(output) =
                            completion.output.filter(|_| background_task_id.is_some())
                        {
                            tool_call = set_tool_output_text(&tool_call, &output);
                        }
                        tool_call.status = Some(match completion.status {
                            AcpBackgroundCommandStatus::Completed => AcpToolCallStatus::Completed,
                            AcpBackgroundCommandStatus::Failed => AcpToolCallStatus::Failed,
                        });
                    }
                    Some(_) => {}
                }
            }
            turn.tool_state.tools.insert(
                tool_call.tool_call_id.clone(),
                AcpTurnTool {
                    call: tool_call.clone(),
                    background_command_task_id: command_task_id,
                },
            );
            return (previous, tool_call, merged_status, background_task_id);
        }
    }

    /// `stoppedStatus`: a failure racing Stop needs the provider's cancellation signal before it
    /// is relabeled.
    fn stopped_status(
        &self,
        context: &AcpTurnRef,
        previous: Option<&AcpToolCallState>,
        tool_call: &AcpToolCallState,
        raw_payload: Option<&Value>,
    ) -> Option<AcpProjectedToolStatus> {
        if tool_call.status != Some(AcpToolCallStatus::Failed) {
            return None;
        }
        let was_open = previous.is_none_or(|previous| {
            let status = tool_status(previous.status);
            is_open(status) || status == AcpProjectedToolStatus::Waiting
        });
        let cancelled = was_open
            && self
                .flavor()
                .is_cancelled_tool_call
                .as_ref()
                .is_some_and(|is_cancelled| is_cancelled(raw_payload.unwrap_or(&Value::Null)));
        let mut turn = lock(context);
        if cancelled && turn.interrupted {
            turn.stopped_tool_call_ids
                .insert(tool_call.tool_call_id.clone());
        }
        turn.stopped_tool_call_ids
            .contains(&tool_call.tool_call_id)
            .then_some(AcpProjectedToolStatus::Interrupted)
    }

    /// Registers the tool under its background task.
    fn track_background_tool(
        &self,
        context: &AcpTurnRef,
        task_id: &str,
        tool_call: &AcpToolCallState,
        status: AcpProjectedToolStatus,
    ) {
        let persistent = self
            .flavor()
            .is_persistent_background_tool
            .as_ref()
            .is_some_and(|is_persistent| is_persistent(tool_call));
        let prompt_settled = {
            let mut turn = lock(context);
            turn.tool_call_ids_by_background_task_id
                .insert(task_id.to_owned(), tool_call.tool_call_id.clone());
            if persistent {
                turn.persistent_background_task_ids
                    .insert(task_id.to_owned());
            }
            turn.prompt_settled
        };
        self.set_background_task_running(task_id, is_open(status));
        if !prompt_settled && !is_open(status) {
            self.mark_background_task_handled(task_id);
        }
    }

    /// Hydrates the tool a completion belongs to; `true` when the task is registered.
    async fn hydrate_background_tool(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        tool_call_id: &str,
        completion: &AcpBackgroundToolMutation,
    ) -> bool {
        let task_id = completion.task_id.as_str();
        self.apply_background_task_mutation_running(task_id, completion.status);
        let result_status = match completion.status {
            AcpBackgroundTaskStatus::Running => None,
            AcpBackgroundTaskStatus::Completed => Some(AcpBackgroundCommandStatus::Completed),
            AcpBackgroundTaskStatus::Failed => Some(AcpBackgroundCommandStatus::Failed),
        };
        if result_status.is_some() {
            self.mark_background_task_handled(task_id);
        }
        let registered = {
            let mut turn = lock(context);
            if result_status.is_some() {
                turn.awaiting_background_hydration.remove(task_id);
            }
            turn.tool_call_ids_by_background_task_id
                .contains_key(task_id)
        };
        let detached = if registered {
            None
        } else {
            self.detached_background_command_turn(task_id)
        };
        let owner = detached.unwrap_or_else(|| Arc::clone(context));
        let hydrated = {
            let mut turn = lock(&owner);
            let Some(target_id) = turn.tool_call_ids_by_background_task_id.get(task_id) else {
                return false;
            };
            let target = turn
                .tool_state
                .tools
                .get(target_id)
                .filter(|target| target.call.tool_call_id != tool_call_id);
            let Some(target) = target else {
                return true;
            };
            let next = AcpToolCallState {
                status: Some(match result_status {
                    None => AcpToolCallStatus::InProgress,
                    Some(AcpBackgroundCommandStatus::Failed) => AcpToolCallStatus::Failed,
                    Some(AcpBackgroundCommandStatus::Completed) => AcpToolCallStatus::Completed,
                }),
                ..target.call.clone()
            };
            let hydrated = if completion.append_output.is_empty() {
                next
            } else {
                let text = tool_output_text(&next);
                if is_monitor_end_notice_text(&text) || js_trim(&text).is_empty() {
                    set_tool_output_text(&next, &completion.append_output)
                } else {
                    append_tool_output_text(&next, &completion.append_output)
                }
            };
            // BackgroundTaskStarted normalization can reopen this row, so keep the completion
            // for settlement when no task_completed recorded one.
            if let Some(status) = result_status
                && let Some(result @ None) = turn.background_commands.get_mut(task_id)
            {
                *result = Some(AcpBackgroundCommandResult {
                    status,
                    output: Some(tool_output_text(&hydrated)),
                });
            }
            hydrated
        };
        self.parts
            .emit_tool(self, &owner, hydrated, None, None)
            .await;
        true
    }

    /// `emitTool`.
    pub async fn emit_tool(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        incoming: AcpToolCallState,
        projected_status: Option<AcpProjectedToolStatus>,
        raw_payload: Option<&Value>,
    ) {
        for kind in [AcpTextKind::Assistant, AcpTextKind::Reasoning] {
            // A message with an id keeps streaming across the tool.
            let named = text_stream_for(&mut lock(context), kind)
                .current
                .as_ref()
                .is_some_and(|segment| lock(segment).source_message_id.is_some());
            if !named {
                self.close_text_stream(context, kind).await;
            }
        }
        self.close_text_stream(context, AcpTextKind::User).await;

        let flavor = self.flavor();
        let (previous, tool_call, merged_status, background_task_id) =
            self.merge_turn_tool(context, &incoming);
        let previous = previous.map(|tool| tool.call);
        let stopped = self.stopped_status(context, previous.as_ref(), &tool_call, raw_payload);
        let stopped_status = projected_status.or(stopped);
        let follows = self.with_state(|state| state.follows_agent_work_state);
        if follows
            && projected_status.is_none()
            && flavor
                .is_provisional_subagent_tool
                .as_ref()
                .is_some_and(|is_provisional| is_provisional(&tool_call))
        {
            self.parts.rearm_deferred_finalize(self, context).await;
            return;
        }
        if let Some(task_id) = &background_task_id {
            let status = projected_status.unwrap_or_else(|| tool_status(tool_call.status));
            self.track_background_tool(context, task_id, &tool_call, status);
        }

        let completions = match &flavor.extract_background_task_completion {
            Some(extract) if projected_status.is_none() => extract(&tool_call),
            _ => Vec::new(),
        };
        let mut hydrated_registered_monitor = false;
        for completion in &completions {
            hydrated_registered_monitor |= self
                .hydrate_background_tool(context, &tool_call.tool_call_id, completion)
                .await;
        }

        // Monitor TaskOutput resembles subagent hydration; do not invent a subagent.
        let subagent_update = if hydrated_registered_monitor {
            None
        } else {
            self.extract_subagent_update(&tool_call)
        };
        if let Some(mut update) = subagent_update {
            if stopped_status == Some(AcpProjectedToolStatus::Interrupted)
                && update.status == AcpSubagentUpdateStatus::Failed
            {
                update.status = AcpSubagentUpdateStatus::Interrupted;
            }
            self.emit_subagent(context, &update).await;
            if self.with_state(|state| state.follows_agent_work_state) {
                self.parts.sync_native_children(self, context).await;
            }
            if update.suppress_normal_tool {
                self.parts.rearm_deferred_finalize(self, context).await;
                return;
            }
        }
        let persists = stopped_status.is_some()
            || should_persist_tool_update(
                &mut lock(context).tool_state.tool_updates_skipped,
                &tool_call.tool_call_id,
                previous.as_ref(),
                &tool_call,
                merged_status,
            );
        if persists {
            let interrupted = lock(context).interrupted;
            let status = stopped_status
                .or_else(|| {
                    flavor
                        .is_cancelled_tool_call
                        .is_none()
                        .then(|| stopped_tool_status(interrupted, &tool_call))
                        .flatten()
                })
                .unwrap_or_else(|| tool_status(tool_call.status));
            self.project_tool(
                context,
                &AcpToolProjection {
                    previous: previous.as_ref(),
                    tool_call: &tool_call,
                    projected_status,
                    status,
                },
            );
        }
        self.parts.rearm_deferred_finalize(self, context).await;
    }

    /// The second half of `emitTool`: the tool's node and turn item.
    fn project_tool(&self, context: &AcpTurnRef, tool: &AcpToolProjection<'_>) {
        let tool_call = tool.tool_call;
        let native_thread_id = lock(context).native_thread_id.clone();
        let commands = self.embedded_terminal_commands(&native_thread_id, &tool_call.tool_call_id);
        let identity = extract_mcp_tool_call_identity(tool_call, &commands);
        let (mut turn, mut item) = self.begin_tool_item(context, tool);
        if let Some(compaction_id) = tool_call.tool_call_id.strip_prefix(COMPACTION_TOOL_PREFIX) {
            compaction_item(&mut item, self.driver(), &turn, tool);
            if tool.status == AcpProjectedToolStatus::Completed {
                turn.context_usage = None;
                drop(turn);
                self.with_state(|state| {
                    state.context_usage_by_session_id.remove(&native_thread_id);
                });
                // A completion projected at turn end must not swallow the agent's later real one.
                self.mark_session_compacted(
                    &native_thread_id,
                    tool.projected_status.is_none().then_some(compaction_id),
                );
            }
        } else if let Some(identity) = &identity {
            self.mcp_item(&mut item, &mut turn, tool, identity);
        } else {
            tool_item(&mut item, tool);
        }
        self.emit_turn_item(Value::Object(item));
    }

    /// Emits the tool's node, and starts its turn item with what every kind of item has.
    fn begin_tool_item<'a>(
        &self,
        context: &'a AcpTurnRef,
        tool: &AcpToolProjection<'_>,
    ) -> (MutexGuard<'a, ActiveAcpTurn>, Map<String, Value>) {
        let tool_call = tool.tool_call;
        let ids = self.item_ids();
        let now = self.now();
        let mut turn = lock(context);
        let native_item_id = format!("{}:tool:{}", turn.native_thread_id, tool_call.tool_call_id);
        let ordinal = resolve_item_ordinal(&mut turn, &native_item_id);
        let node_id = ids.node(&native_item_id);
        let native_item_ref = json!({
            "driver": self.driver(),
            "nativeId": tool_call.tool_call_id,
            "strength": "strong",
        });
        let started_at = turn
            .tool_state
            .tool_started_at
            .entry(tool_call.tool_call_id.clone())
            .or_insert_with(|| now.clone())
            .clone();
        let completed_at = completed_at_for_status(tool.status, &now);
        self.emit_node(json!({
            "id": node_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "parentNodeId": turn.input.root_node_id,
            "rootNodeId": turn.input.root_node_id,
            "kind": "tool_call",
            "status": node_status(tool.status),
            "countsForRun": true,
            "providerThreadId": turn.input.provider_thread["id"],
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": started_at,
            "completedAt": completed_at,
        }));
        let mut item = Map::new();
        set(
            &mut item,
            json!({
                "id": ids.turn_item(&native_item_id),
                "threadId": turn.input.thread_id,
                "runId": turn.input.run_id,
                "nodeId": node_id,
                "providerThreadId": turn.input.provider_thread["id"],
                "providerTurnId": turn.provider_turn_id,
                "nativeItemRef": native_item_ref,
                "parentItemId": null,
                "ordinal": ordinal,
                "status": tool.status.as_str(),
                "title": tool_call.title,
                "startedAt": started_at,
                "completedAt": completed_at,
                "updatedAt": now,
            }),
        );
        (turn, item)
    }

    /// The turn item of an MCP tool call.
    fn mcp_item(
        &self,
        item: &mut Map<String, Value>,
        turn: &mut ActiveAcpTurn,
        tool: &AcpToolProjection<'_>,
        identity: &AcpMcpToolCallIdentity,
    ) {
        let raw_input = tool.raw_input();
        let raw_output = tool.raw_output();
        let output_record = raw_output.and_then(unknown_record);
        let result = output_record.and_then(|record| record.get("result"));
        let tool_name = format!("{}.{}", identity.server, identity.tool);
        let input = identity
            .input
            .as_ref()
            .or_else(|| raw_input?.get("arguments").and_then(unknown_record))
            .or(raw_input)
            .cloned()
            .unwrap_or_default();
        let output = self.mcp_output(turn, tool, &tool_name, &input);

        item.insert("title".to_owned(), Value::Null);
        let (server, tool_id) = (json!(identity.server), json!(identity.tool));
        let presentation = mcp_tool_presentation(
            McpToolPresentationInput {
                server_name: Some(&server),
                tool_name: Some(&tool_id),
                source: result
                    .and_then(unknown_record)
                    .or(output_record)
                    .and_then(|output| output.get("_meta"))
                    .and_then(unknown_record)
                    .and_then(|meta| meta.get("source")),
                ..McpToolPresentationInput::default()
            },
            &|url| self.host.href(url),
        );
        set(item, serde_json::to_value(presentation).unwrap_or_default());
        set(
            item,
            json!({ "type": "dynamic_tool", "toolName": tool_name, "input": input }),
        );
        set_some(item, "output", output);
    }

    /// The output of an MCP tool call. Agents drop or summarize the results of T3's own tools, so
    /// those are completed from what T3's MCP server recorded.
    fn mcp_output(
        &self,
        turn: &mut ActiveAcpTurn,
        tool: &AcpToolProjection<'_>,
        tool_name: &str,
        input: &Map<String, Value>,
    ) -> Option<Value> {
        let tool_call = tool.tool_call;
        let raw_output = tool.raw_output();
        let mut output = acp_mcp_tool_call_output(raw_output);
        let result = raw_output
            .and_then(unknown_record)
            .and_then(|record| record.get("result"));
        let Some(resolved) = resolve_t3_mcp_tool_id(Some(tool_name)) else {
            return output;
        };
        let completed = tool.status == AcpProjectedToolStatus::Completed;
        let is_error = tool_output_is_error(output.as_ref()) || tool_output_is_error(result);
        let failed = tool.status == AcpProjectedToolStatus::Failed || (completed && is_error);
        let thread_id = turn.input.thread_id.clone();

        if resolved == HTML_RENDER_TOOL_NAME {
            let page = page_input(input);
            let reported = html_render_from_tool_item(Some(tool_name), output.as_ref());
            let take = |reported| {
                self.mcp_sessions
                    .take_html_render(&thread_id, &page, reported)
            };
            if failed {
                let already_ended = tool.previous.is_some_and(|previous| {
                    matches!(
                        previous.status,
                        Some(AcpToolCallStatus::Failed | AcpToolCallStatus::Completed)
                    )
                });
                // A failed call may have completed on T3's MCP server before the provider lost
                // its result.
                if !already_ended {
                    take(reported.as_ref());
                }
            } else if completed {
                if reported.is_some() {
                    take(reported.as_ref());
                    return output;
                }
                // Antigravity replaces MCP results with summaries, including on repeated
                // completions.
                let previous_output = tool.previous.and_then(reported_output);
                let page = html_render_from_tool_item(
                    Some(tool_name),
                    acp_mcp_tool_call_output(previous_output).as_ref(),
                )
                .or_else(|| take(None));
                if let Some(page) = page {
                    let recovered = json!({ "htmlRender": html_render_reference_json(&page) });
                    let mut call = tool_call.clone();
                    call.data.insert("rawOutput".to_owned(), recovered.clone());
                    turn.tool_state.tools.insert(
                        tool_call.tool_call_id.clone(),
                        AcpTurnTool {
                            call,
                            background_command_task_id: None,
                        },
                    );
                    return Some(recovered);
                }
            }
            return output;
        }

        let input = Value::Object(input.clone());
        let key = format!(
            "{}\0{resolved}\0{}",
            tool_call.tool_call_id,
            hash_tool_input(&input)
        );
        let take = |reported: Option<&Value>| {
            self.mcp_sessions
                .take_tool_result(&thread_id, &resolved, &input, reported)
        };
        if completed && is_error {
            // Unwrapping `{ result: { isError: true, content/structuredContent } }` drops the
            // error flag (and diagnostic content when structuredContent is also present); keep
            // the diagnostic error envelope and remember it across summary replays.
            let envelope = match output {
                Some(output) if tool_output_is_error(Some(&output)) => output,
                output => error_envelope(output, result),
            };
            turn.claimed_tool_results
                .insert(key.clone(), envelope.clone());
            output = Some(envelope);
        }
        if !failed && !completed {
            return output;
        }
        let compact = compact_t3_mcp_tool_output(Some(&resolved), output.as_ref());
        let reported = compact.map(Value::Object);
        if failed {
            turn.blocked_input_recovery_keys.insert(key.clone());
        } else if let Some(reported) = &reported {
            turn.claimed_tool_results
                .insert(key.clone(), reported.clone());
        }
        if let Some(reported) = &reported {
            // Only drain when the call reported an explicit output to match; a bare failure
            // without output must not consume a sibling's cached record.
            if !turn.drained_tool_result_keys.contains(&key) && take(Some(reported)).is_some() {
                turn.drained_tool_result_keys.insert(key);
            }
            return output;
        }
        if failed {
            return output;
        }
        // ACP runtimes may omit or summarize MCP results, including across repeated or
        // interleaved in_progress updates. Claims are keyed by (callId, tool, inputHash).
        let mut recovered = turn.claimed_tool_results.get(&key).cloned();
        if recovered.is_none()
            && tool.projected_status.is_none()
            && !turn.blocked_input_recovery_keys.contains(&key)
            && turn.attempted_input_recovery_keys.insert(key.clone())
        {
            recovered = take(None);
            if recovered.is_some() {
                turn.drained_tool_result_keys.insert(key.clone());
            }
        }
        if let Some(recovered) = &recovered {
            turn.claimed_tool_results.insert(key, recovered.clone());
        }
        recovered.or(output)
    }
}

fn compaction_item(
    item: &mut Map<String, Value>,
    driver: &str,
    turn: &ActiveAcpTurn,
    tool: &AcpToolProjection<'_>,
) {
    let error = tool
        .data("compactionError")
        .filter(|_| tool.status == AcpProjectedToolStatus::Failed)
        .and_then(text_from_unknown)
        .filter(|text| !text.is_empty());
    let summary = error.or_else(|| tool.raw_output().and_then(text_from_unknown));
    set(item, json!({ "type": "compaction", "driver": driver }));
    set_some(item, "summary", summary);
    let used_tokens = turn
        .context_usage
        .as_ref()
        .and_then(|usage| usage.get("usedTokens"));
    set_some(item, "beforeTokenCount", used_tokens.cloned());
}

/// The turn item of a tool that is neither a compaction nor an MCP call.
fn tool_item(item: &mut Map<String, Value>, tool: &AcpToolProjection<'_>) {
    let tool_call = tool.tool_call;
    let content = tool.data("content");
    let raw_output = tool.raw_output();
    let output_text = raw_output.and_then(text_from_unknown);
    let changes = structured_file_changes(tool_call);
    let diff_text = || acp_tool_call_diff_patch(content).or_else(|| output_text.clone());
    if let Some(first) = changes.first() {
        let file_name = first["path"].clone();
        set(
            item,
            json!({ "type": "file_change", "fileName": file_name, "changes": changes }),
        );
        set_some(item, "diffStr", diff_text());
        return;
    }
    let path = path_from_tool_call(tool_call);
    match tool_call.kind.as_deref() {
        Some("read") => read_item(item, tool, path),
        Some("search") => search_item(item, tool, path, output_text),
        Some("execute") => command_item(item, tool, output_text),
        Some("edit" | "delete" | "move") => {
            let file_name = path
                .or_else(|| tool_call.title.clone())
                .unwrap_or_else(|| "File change".to_owned());
            set(
                item,
                json!({ "type": "file_change", "fileName": file_name }),
            );
            let unpreviewable = content
                .and_then(Value::as_array)
                .is_some_and(|content| acp_tool_call_diff_unpreviewable(content));
            if let Some(snippet) = acp_tool_call_snippet_edit(content) {
                set(item, snippet);
            } else if !unpreviewable {
                set_some(item, "diffStr", diff_text());
            }
        }
        Some("fetch") => {
            set(item, json!({ "type": "web_search" }));
            if let Some(url) = path {
                // Grok rawOutput.Content is unreadable by textFromUnknown; bounded content blocks
                // duplicate it.
                let snippet = content.and_then(text_from_unknown).or(output_text);
                let mut result = Map::new();
                result.insert("url".to_owned(), json!(url));
                set_some(&mut result, "snippet", snippet);
                set(item, json!({ "patterns": [url], "results": [result] }));
            }
        }
        _ => {
            let is_monitor = trimmed(tool.raw_input(), "variant")
                .is_some_and(|variant| variant.to_lowercase() == "monitor");
            let is_bash_result = trimmed(raw_output.and_then(unknown_record), "type")
                .is_some_and(|kind| kind.to_lowercase() == "bash")
                && command_exit_code(raw_output).is_some();
            if is_monitor || is_bash_result {
                command_item(item, tool, output_text);
                set_some(item, "monitor", is_monitor.then_some(true));
                return;
            }
            let input = tool.data("rawInput").filter(|input| !input.is_null());
            set(
                item,
                json!({
                    "type": "dynamic_tool",
                    "toolName": tool_call.title.as_ref().or(tool_call.kind.as_ref()),
                    "input": input.cloned().unwrap_or_else(|| json!({})),
                }),
            );
            set_some(item, "output", raw_output.cloned());
        }
    }
}

fn command_item(
    item: &mut Map<String, Value>,
    tool: &AcpToolProjection<'_>,
    output_text: Option<String>,
) {
    let raw_output = tool.raw_output();
    let input = tool
        .tool_call
        .command
        .as_deref()
        .or_else(|| trimmed(tool.raw_input(), "command"))
        .or_else(|| trimmed(raw_output.and_then(unknown_record), "command"))
        .unwrap_or_default();
    set(item, json!({ "type": "command_execution", "input": input }));
    set_some(item, "output", output_text);
    set_some(
        item,
        "exitCode",
        acp_projected_command_exit_code(tool.status, raw_output),
    );
}

fn read_item(item: &mut Map<String, Value>, tool: &AcpToolProjection<'_>, path: Option<String>) {
    let mut input = tool.raw_input().cloned().unwrap_or_default();
    let title = match &path {
        Some(path) => format_read_tool_label(path, 0),
        None => tool
            .tool_call
            .title
            .clone()
            .unwrap_or_else(|| "Read file".to_owned()),
    };
    set(
        item,
        json!({ "title": title, "type": "dynamic_tool", "toolName": "Read" }),
    );
    if let Some(path) = path {
        if path.encode_utf16().count() <= VIEWED_IMAGE_PATH_LIMIT
            && !path.contains(['\r', '\n'])
            && is_workspace_image_preview_path(&path)
        {
            item.insert("viewedImagePath".to_owned(), json!(path));
        }
        let names_path = ["path", "filePath", "file_path"]
            .into_iter()
            .any(|key| input.get(key).is_some_and(|value| *value == path));
        if !names_path {
            input.insert("path".to_owned(), json!(path));
        }
    }
    item.insert("input".to_owned(), Value::Object(input));
    set_some(item, "output", tool.raw_output().cloned());
}

fn search_item(
    item: &mut Map<String, Value>,
    tool: &AcpToolProjection<'_>,
    path: Option<String>,
    output_text: Option<String>,
) {
    let title = tool.tool_call.title.as_deref();
    let data_title = tool.data("title");
    let backend = acp_backend_web_search(
        tool.raw_input(),
        tool.raw_output(),
        data_title.and_then(Value::as_str).or(title),
    );
    if let Some(backend) = backend {
        let label = web_search_label(data_title, title.unwrap_or("Web search"));
        let title = match &backend.query {
            Some(query) => format!("{label}: {query}"),
            None => label,
        };
        set(item, json!({ "title": title, "type": "web_search" }));
        set_some(item, "patterns", backend.query.map(|query| json!([query])));
        if !backend.results.is_empty() {
            item.insert("results".to_owned(), Value::Array(backend.results));
        }
        return;
    }
    let path_is_query = resolved_path_info(tool.tool_call).is_some_and(|info| info.from_query);
    let mut label_data = Map::new();
    if let Some(input) = tool.raw_input() {
        label_data.insert("input".to_owned(), json!(input));
    }
    let query = search_tool_label_parts(Some(&label_data)).query;
    set_some(&mut label_data, "pattern", path.clone());
    let label = format_search_tool_label(Some(&label_data));
    set_some(item, "title", label);
    item.insert("type".to_owned(), json!("file_search"));
    set_some(item, "pattern", query.or_else(|| path.clone()));
    let Some(path) = path.filter(|_| !path_is_query || output_text.is_some()) else {
        return;
    };
    let grep_results = output_text
        .as_deref()
        .and_then(|output| parse_grep_output(output, &path, std::path::Path::new(&path).is_file()));
    let results = match grep_results {
        Some(results) => results.iter().map(|result| result.to_json()).collect(),
        None => {
            let mut result = Map::new();
            result.insert("fileName".to_owned(), json!(path));
            set_some(&mut result, "preview", output_text);
            vec![Value::Object(result)]
        }
    };
    item.insert("results".to_owned(), Value::Array(results));
}

impl AcpEmitToolPart for AcpAdapterParts {
    fn mark_pending_injected_report<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()> {
        session.mark_pending_injected_report(context, task_id);
        Box::pin(std::future::ready(()))
    }
    fn clear_mid_turn_unreported_task_ids(&self, session: &AcpSessionRef, task_ids: &[String]) {
        session.clear_mid_turn_unreported_task_ids(task_ids);
    }
    fn emit_tool<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        incoming: AcpToolCallState,
        projected_status: Option<AcpProjectedToolStatus>,
        raw_payload: Option<Value>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            session
                .emit_tool(context, incoming, projected_status, raw_payload.as_ref())
                .await;
        })
    }
}

#[cfg(test)]
#[path = "mark_pending_injected_report_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
