//! Port of `packages/provider-pi/src/server/adapter.ts` lines 1239–1703: streamed items, tool
//! items and subagents.
//!
//! `emit_compaction` (from line 1229) is ported with the lines before these.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};

use super::{ActivePiTurn, PiAsyncRun, PiSession, now_iso, patched};
use crate::adapter_event::{
    BackgroundWorkUpdated, CommandOutputDelta, MessageUpdated, ProviderAdapterV2Event,
    SubagentUpdated,
};
use crate::mcp_tool_presentation::{McpToolPresentationInput, mcp_tool_presentation};
use crate::provider_core::server_id_allocator::derive;
use crate::server_adapter_async::pi_async_subagent_status;
use crate::server_adapter_driver::{PiToolPhase, pi_subagent_output};
use crate::server_adapter_stream::{PiStreamItemKind, PiStreamItemState};
use crate::server_adapter_tool_output::{content_text, pi_tool_output};
use crate::server_rpc::{pi_record_field, pi_record_number, pi_record_string};
use ortres_shared::media_preview::is_workspace_image_preview_path;

/// `value.slice(0, max)`, keeping whole characters.
pub(super) fn utf16_prefix(text: &str, max_units: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > max_units {
            return &text[..index];
        }
    }
    text
}

/// A JavaScript number as JSON writes it.
fn json_number(number: f64) -> Value {
    if number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0 {
        json!(number as i64)
    } else {
        json!(number)
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    pi_record_field(value, key).unwrap_or(&Value::Null)
}

/// The text of one OMP `SingleResult`: its `output`, or the failure reason when it failed.
fn omp_subagent_output(result: &Value, failed: bool) -> String {
    if failed
        && let Some(failure) = ["error", "abortReason", "stderr"]
            .into_iter()
            .filter_map(|key| pi_record_string(result, key))
            .find(|value| !value.is_empty())
    {
        return failure.to_owned();
    }
    ["output", "stderr"]
        .into_iter()
        .filter_map(|key| pi_record_string(result, key))
        .find(|value| !value.trim().is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// What `emitSubagent` is told about one subagent.
pub(super) struct SubagentTask {
    pub agent: String,
    pub task: String,
    pub model: Option<String>,
    pub status: &'static str,
    pub progress: Option<String>,
    pub result: Option<String>,
}

impl PiSession {
    /// `emitStreamItem`. Provider events include streaming deltas.
    pub(super) fn emit_stream_item(
        &self,
        turn: &ActivePiTurn,
        native_item_id: &str,
        streaming: bool,
    ) {
        let item = {
            let mut fields = turn.fields();
            let Some(item) = fields
                .stream_items
                .iter_mut()
                .find(|item| item.native_item_id == native_item_id)
            else {
                return;
            };
            item.published = true;
            item.clone()
        };
        let emitted_at = now_iso();
        let base = self.base_item_fields(
            turn,
            &item.native_item_id,
            &item.started_at,
            &emitted_at,
            None,
        );
        let status = if streaming { "running" } else { "completed" };
        let completed_at = (!streaming).then_some(emitted_at.as_str());
        self.emit_item_node(
            turn,
            &item.native_item_id,
            item.kind.as_str(),
            status,
            &item.started_at,
            completed_at,
            None,
        );
        let shared = patched(
            base,
            json!({ "status": status, "title": null, "completedAt": completed_at }),
        );
        if item.kind == PiStreamItemKind::AssistantMessage {
            let message_id = derive::message_from_provider_item(&self.driver, &item.native_item_id);
            self.emit_turn_item(patched(
                shared,
                json!({
                    "type": "assistant_message",
                    "messageId": message_id,
                    "text": item.text,
                    "streaming": streaming,
                }),
            ));
            self.emit(ProviderAdapterV2Event::MessageUpdated(MessageUpdated {
                driver: self.driver.clone(),
                message: json!({
                    "id": message_id,
                    "threadId": turn.turn_input.thread_id,
                    "runId": turn.turn_input.run_id,
                    "nodeId": derive::node_from_provider_item(&self.driver, &item.native_item_id),
                    "role": "assistant",
                    "text": item.text,
                    "attachments": [],
                    "streaming": streaming,
                    "createdBy": "agent",
                    "creationSource": "provider",
                    "createdAt": item.started_at,
                    "updatedAt": emitted_at,
                }),
            }));
            return;
        }
        self.emit_turn_item(patched(
            shared,
            json!({ "type": "reasoning", "text": item.text, "streaming": streaming }),
        ));
    }

    /// `scheduleStreamFlush`.
    pub(super) fn schedule_stream_flush(
        self: &Arc<Self>,
        turn: &Arc<ActivePiTurn>,
        native_item_id: &str,
    ) {
        {
            let mut fields = turn.fields();
            let Some(item) = fields
                .stream_items
                .iter_mut()
                .find(|item| item.native_item_id == native_item_id)
            else {
                return;
            };
            if item.flush_scheduled || item.completed || item.text.trim().is_empty() {
                return;
            }
            item.flush_scheduled = true;
        }
        let session = Arc::clone(self);
        let turn = Arc::clone(turn);
        let native_item_id = native_item_id.to_owned();
        let delay = self.services.timeouts.stream_flush;
        self.spawn(async move {
            tokio::time::sleep(delay).await;
            let open = turn
                .fields()
                .stream_items
                .iter_mut()
                .find(|item| item.native_item_id == native_item_id)
                .is_some_and(|item| {
                    item.flush_scheduled = false;
                    !item.completed && !item.text.trim().is_empty()
                });
            if open {
                session.emit_stream_item(&turn, &native_item_id, true);
            }
        });
    }

    /// `streamItemFor`, answering with the item's native id.
    pub(super) fn stream_item_for(
        &self,
        turn: &ActivePiTurn,
        kind: PiStreamItemKind,
        content_index: i64,
    ) -> String {
        let native_item_id = turn.stream_item_id(content_index);
        {
            let mut fields = turn.fields();
            if fields
                .stream_items
                .iter()
                .any(|item| item.native_item_id == native_item_id)
            {
                return native_item_id;
            }
            fields.stream_items.push(PiStreamItemState {
                native_item_id: native_item_id.clone(),
                kind,
                text: String::new(),
                completed: false,
                flush_scheduled: false,
                published: false,
                started_at: now_iso(),
            });
        }
        turn.item_ordinal(&native_item_id);
        native_item_id
    }

    /// `completeStreamItem`.
    pub(super) fn complete_stream_item(
        &self,
        turn: &ActivePiTurn,
        native_item_id: &str,
        text: Option<&str>,
    ) {
        let show = {
            let mut fields = turn.fields();
            let Some(item) = fields
                .stream_items
                .iter_mut()
                .find(|item| item.native_item_id == native_item_id)
            else {
                return;
            };
            if item.completed {
                return;
            }
            item.completed = true;
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                item.text = text.to_owned();
            }
            // A block that was shown and then started again empty still replaces what it showed.
            !item.text.trim().is_empty() || item.published
        };
        if show {
            self.emit_stream_item(turn, native_item_id, false);
        }
    }

    /// `completeOpenStreamItems`.
    pub(super) fn complete_open_stream_items(&self, turn: &ActivePiTurn) {
        let open: Vec<String> = turn
            .fields()
            .stream_items
            .iter()
            .filter(|item| !item.completed)
            .map(|item| item.native_item_id.clone())
            .collect();
        for native_item_id in open {
            self.complete_stream_item(turn, &native_item_id, None);
        }
    }

    /// `emitCommandOutputDelta`: Pi resends the whole output tail on every update; stored
    /// snapshots grow quadratically.
    pub(super) fn emit_command_output_delta(
        &self,
        turn: &ActivePiTurn,
        tool_call_id: &str,
        result: &Value,
    ) {
        let text = content_text(field(result, "content"));
        let tail = text.as_bytes();
        let total_bytes =
            pi_record_number(field(field(result, "details"), "truncation"), "totalBytes")
                .map_or(tail.len() as u64, |total| total as u64);
        let previous_bytes = turn
            .fields()
            .command_output_bytes
            .insert(tool_call_id.to_owned(), total_bytes)
            .unwrap_or(0);
        if total_bytes <= previous_bytes {
            return;
        }
        let added = usize::try_from(total_bytes - previous_bytes).unwrap_or(usize::MAX);
        let mut start = tail.len().saturating_sub(added);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        let chunk = &text[start..];
        if chunk.is_empty() {
            return;
        }
        self.emit(ProviderAdapterV2Event::CommandOutputDelta(
            CommandOutputDelta {
                driver: self.driver.clone(),
                thread_id: turn.turn_input.thread_id.clone(),
                item_id: derive::turn_item_from_provider_item(&self.driver, tool_call_id),
                chunk: chunk.to_owned(),
            },
        ));
    }

    /// `emitToolItem`.
    pub(super) fn emit_tool_item(
        &self,
        turn: &Arc<ActivePiTurn>,
        event: &Value,
        phase: PiToolPhase,
    ) {
        let tool_call_id = pi_record_string(event, "toolCallId");
        let tool_name = pi_record_string(event, "toolName").unwrap_or("tool");
        // Pi tags every phase of a call made through ctx.executeTool, such as from a codemode
        // script.
        let parent_tool_call_id = pi_record_string(event, "parentToolCallId");
        let Some(tool_call_id) = tool_call_id else {
            return;
        };
        let command = tool_name == "bash" || tool_name == "powershell";
        if phase == PiToolPhase::Update && command {
            self.emit_command_output_delta(turn, tool_call_id, field(event, "partialResult"));
            return;
        }
        let emitted_at = now_iso();
        let (args, started_at, interrupted) = {
            let mut fields = turn.fields();
            if phase == PiToolPhase::Start {
                fields
                    .tool_args
                    .insert(tool_call_id.to_owned(), field(event, "args").clone());
            }
            let args = pi_record_field(event, "args")
                .filter(|args| !args.is_null())
                .or_else(|| fields.tool_args.get(tool_call_id))
                .cloned()
                .unwrap_or(Value::Null);
            let started_at = fields
                .tool_started_at
                .entry(tool_call_id.to_owned())
                .or_insert_with(|| emitted_at.clone())
                .clone();
            (args, started_at, fields.interrupted)
        };
        let completed = phase == PiToolPhase::End;
        let is_error = pi_record_field(event, "isError") == Some(&Value::Bool(true));
        let result_record = field(event, if completed { "result" } else { "partialResult" });
        let output_text = content_text(field(result_record, "content"));
        let status = match (completed, is_error, interrupted) {
            (false, _, _) => "running",
            (true, false, _) => "completed",
            (true, true, true) => "interrupted",
            (true, true, false) => "failed",
        };
        let base = self.base_item_fields(
            turn,
            tool_call_id,
            &started_at,
            &emitted_at,
            parent_tool_call_id,
        );
        let completed_at = completed.then_some(emitted_at.as_str());
        self.emit_item_node(
            turn,
            tool_call_id,
            "tool_call",
            status,
            &started_at,
            completed_at,
            parent_tool_call_id,
        );
        let shared = patched(
            base,
            json!({ "status": status, "completedAt": completed_at }),
        );
        if command {
            let exit_code =
                pi_record_number(field(result_record, "structuredContent"), "exit_code")
                    .or_else(|| pi_record_number(field(result_record, "details"), "exitCode"));
            let mut item = json!({
                "title": tool_name,
                "type": "command_execution",
                "input": pi_record_string(&args, "command").unwrap_or_default(),
            });
            if !output_text.is_empty() {
                item["output"] = json!(output_text);
            }
            if let Some(exit_code) = exit_code {
                item["exitCode"] = json_number(exit_code);
            }
            self.emit_turn_item(patched(shared, item));
            return;
        }
        let file_path = |args: &Value| {
            pi_record_string(args, "path")
                .or_else(|| pi_record_string(args, "file_path"))
                .map(str::to_owned)
        };
        if (tool_name == "edit" || tool_name == "write")
            && let Some(file_name) = file_path(&args)
        {
            let diff = pi_record_string(field(result_record, "details"), "patch").or_else(|| {
                (is_error && !output_text.trim().is_empty()).then_some(output_text.as_str())
            });
            let new_text = (tool_name == "write")
                .then(|| pi_record_string(&args, "content"))
                .flatten();
            let mut item = json!({
                "title": tool_name,
                "type": "file_change",
                "fileName": file_name,
            });
            if let Some(diff) = diff {
                item["diffStr"] = json!(diff);
            }
            if let Some(new_text) = new_text {
                item["newStr"] = json!(new_text);
            }
            self.emit_turn_item(patched(shared, item));
            return;
        }
        let output = pi_tool_output(result_record, tool_name);
        let viewed_image_path = (tool_name == "read")
            .then(|| file_path(&args))
            .flatten()
            .map(|path| path.trim().to_owned())
            .filter(|path| {
                !path.is_empty()
                    && path.encode_utf16().count() <= 4096
                    && !path.contains(['\r', '\n'])
                    && is_workspace_image_preview_path(path)
            });
        let name_value = json!(tool_name);
        let presentation = mcp_tool_presentation(
            McpToolPresentationInput {
                tool_name: Some(&name_value),
                ..McpToolPresentationInput::default()
            },
            // A tool name alone carries no link to resolve.
            &|_| None,
        );
        let mut item = patched(
            json!({ "title": tool_name, "type": "dynamic_tool" }),
            json!(presentation),
        );
        item["toolName"] = json!(tool_name);
        item["input"] = if args.is_null() { json!({}) } else { args };
        if let Some(output) = output {
            item["output"] = output;
        }
        if let Some(path) = viewed_image_path {
            item["viewedImagePath"] = json!(path);
        }
        self.emit_turn_item(patched(shared, item));
        if tool_name == "subagent" {
            self.emit_subagent_tasks(turn, tool_call_id, result_record, completed, false);
        } else if tool_name == "task" {
            self.emit_subagent_tasks(turn, tool_call_id, result_record, completed, true);
        }
    }

    /// `emitSubagentTasks`. OMP's `task` tool reports `SingleResult`s in the same `details.results`
    /// list, with `output`, `error` and `aborted` instead of Pi's `stopReason` and `messages`.
    fn emit_subagent_tasks(
        &self,
        turn: &Arc<ActivePiTurn>,
        tool_call_id: &str,
        result_record: &Value,
        completed: bool,
        omp_task: bool,
    ) {
        let details = field(result_record, "details");
        let Some(results) = pi_record_field(details, "results").and_then(Value::as_array) else {
            return;
        };
        if omp_task {
            for (index, result) in results.iter().enumerate() {
                let (Some(agent), Some(task)) = (
                    pi_record_string(result, "agent"),
                    pi_record_string(result, "task"),
                ) else {
                    continue;
                };
                let finished =
                    completed || pi_record_field(result, "finished") == Some(&Value::Bool(true));
                let stop_reason = pi_record_string(result, "stopReason");
                let interrupted = finished
                    && (pi_record_field(result, "aborted") == Some(&Value::Bool(true))
                        || stop_reason == Some("aborted"));
                let failed = finished
                    && !interrupted
                    && (pi_record_number(result, "exitCode").unwrap_or(0.0) != 0.0
                        || pi_record_string(result, "error")
                            .is_some_and(|error| !error.is_empty())
                        || stop_reason == Some("error"));
                let status = match (interrupted, failed, finished) {
                    (true, _, _) => "interrupted",
                    (false, true, _) => "failed",
                    (false, false, true) => "completed",
                    (false, false, false) => "running",
                };
                let text = omp_subagent_output(result, failed || interrupted);
                let output_text = if text.is_empty() {
                    pi_subagent_output(result)
                } else {
                    text
                };
                let key = pi_record_string(result, "id")
                    .map(str::to_owned)
                    .unwrap_or_else(|| index.to_string());
                let model = pi_record_string(result, "resolvedModel")
                    .or_else(|| pi_record_string(result, "model"))
                    .or_else(|| pi_record_string(result, "modelOverride"));
                self.emit_subagent(
                    turn,
                    tool_call_id,
                    &key,
                    SubagentTask {
                        agent: agent.to_owned(),
                        task: task.to_owned(),
                        model: model.map(str::to_owned),
                        status,
                        progress: (!finished && !output_text.is_empty())
                            .then(|| utf16_prefix(&output_text, 200).to_owned()),
                        result: (finished && !output_text.is_empty())
                            .then(|| utf16_prefix(&output_text, 10_000).to_owned()),
                    },
                );
            }
            return;
        }
        let mut emitted = false;
        for (index, result) in results.iter().enumerate() {
            let (Some(agent), Some(task)) = (
                pi_record_string(result, "agent"),
                pi_record_string(result, "task"),
            ) else {
                continue;
            };
            emitted = true;
            let finished =
                completed || pi_record_field(result, "finished") == Some(&Value::Bool(true));
            let stop_reason = pi_record_string(result, "stopReason");
            let interrupted = finished && stop_reason == Some("aborted");
            let failed = finished
                && !interrupted
                && (pi_record_number(result, "exitCode").unwrap_or(0.0) != 0.0
                    || stop_reason == Some("error"));
            let output_text = pi_subagent_output(result);
            let step = pi_record_number(result, "step")
                .map_or_else(|| index.to_string(), |step| json_number(step).to_string());
            let status = match (interrupted, failed, finished) {
                (true, _, _) => "interrupted",
                (false, true, _) => "failed",
                (false, false, true) => "completed",
                (false, false, false) => "running",
            };
            self.emit_subagent(
                turn,
                tool_call_id,
                &step,
                SubagentTask {
                    agent: agent.to_owned(),
                    task: task.to_owned(),
                    model: pi_record_string(result, "model").map(str::to_owned),
                    status,
                    progress: (!finished && !output_text.is_empty())
                        .then(|| utf16_prefix(&output_text, 200).to_owned()),
                    result: (finished && !output_text.is_empty())
                        .then(|| utf16_prefix(&output_text, 10_000).to_owned()),
                },
            );
        }
        // Async launches return no results; their members arrive in the subagent-async widget.
        let Some(async_id) = pi_record_string(details, "asyncId") else {
            return;
        };
        if emitted {
            return;
        }
        let run = {
            let mut state = self.state();
            if state.pi_async_runs.contains_key(async_id) {
                return;
            }
            state.pi_async_runs.insert(
                async_id.to_owned(),
                PiAsyncRun {
                    turn: Arc::clone(turn),
                    tool_call_id: tool_call_id.to_owned(),
                    emitted: HashMap::new(),
                },
            );
            state
                .latest_async_snapshot_runs
                .iter()
                .find(|run| pi_record_string(run, "id") == Some(async_id))
                .cloned()
        };
        // Keeps the run ingesting after the coordinator's turn ends, until the run settles.
        self.emit_background_work(turn.provider_turn_id(), true);
        if let Some(run) = run {
            self.update_async_run(async_id, &run);
        }
    }

    fn emit_background_work(&self, provider_turn_id: &str, pending: bool) {
        self.emit(ProviderAdapterV2Event::BackgroundWorkUpdated(
            BackgroundWorkUpdated {
                driver: self.driver.clone(),
                provider_turn_id: provider_turn_id.to_owned(),
                pending,
            },
        ));
    }

    /// `emitSubagent`.
    fn emit_subagent(
        &self,
        turn: &ActivePiTurn,
        tool_call_id: &str,
        task_key: &str,
        task: SubagentTask,
    ) {
        let emitted_at = now_iso();
        let parent_node_id = derive::node_from_provider_item(&self.driver, tool_call_id);
        let native_task_id = format!("{tool_call_id}:subagent:{task_key}");
        let subagent_id = derive::node_from_provider_item(&self.driver, &native_task_id);
        let started_at = turn
            .fields()
            .tool_started_at
            .entry(native_task_id.clone())
            .or_insert_with(|| emitted_at.clone())
            .clone();
        let finished = !matches!(task.status, "running" | "pending" | "waiting");
        let completed_at = finished.then_some(emitted_at.as_str());
        let mut shared = json!({
            "origin": "provider_native",
            "driver": self.driver,
            "providerInstanceId": self.options.instance_id,
            "childThreadId": null,
            "prompt": task.task,
            "status": task.status,
            "title": task.agent,
            "result": task.result,
            "completedAt": completed_at,
        });
        if let Some(progress) = &task.progress {
            shared["progress"] = json!(progress);
        }
        self.emit(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
            driver: self.driver.clone(),
            subagent: patched(
                shared.clone(),
                json!({
                    "id": subagent_id,
                    "threadId": turn.turn_input.thread_id,
                    "runId": turn.turn_input.run_id,
                    "parentNodeId": parent_node_id,
                    "createdBy": "agent",
                    "providerThreadId": turn.provider_thread_id(),
                    "nativeTaskRef": self.provider_ref(&native_task_id),
                    "model": task.model,
                    "startedAt": started_at,
                    "updatedAt": emitted_at,
                }),
            ),
        }));
        let base = self.base_item_fields(turn, &native_task_id, &started_at, &emitted_at, None);
        self.emit_turn_item(patched(
            patched(base, shared),
            json!({ "type": "subagent", "subagentId": subagent_id }),
        ));
    }

    /// `updateAsyncRun`, for a run that is still tracked.
    pub(super) fn update_async_run(&self, run_id: &str, run: &Value) {
        let mut children_settled = true;
        let mut reports = Vec::new();
        let (turn, tool_call_id) = {
            let mut state = self.state();
            let Some(tracked) = state.pi_async_runs.get_mut(run_id) else {
                return;
            };
            let children = pi_record_field(run, "children")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for child in children {
                let id = pi_record_string(child, "id");
                let agent = pi_record_string(child, "agent");
                let status = pi_async_subagent_status(pi_record_string(child, "state"));
                if pi_record_string(child, "kind") != Some("step") {
                    continue;
                }
                let (Some(id), Some(agent), Some(status)) = (id, agent, status) else {
                    continue;
                };
                if status == "running" || status == "pending" {
                    children_settled = false;
                }
                let model = pi_record_string(child, "model");
                let key = format!("{status}:{}", model.unwrap_or("null"));
                if tracked.emitted.get(id) == Some(&key) {
                    continue;
                }
                tracked.emitted.insert(id.to_owned(), key);
                reports.push((
                    id.to_owned(),
                    SubagentTask {
                        agent: agent.to_owned(),
                        task: String::new(),
                        model: model.map(str::to_owned),
                        status,
                        progress: None,
                        result: None,
                    },
                ));
            }
            (Arc::clone(&tracked.turn), tracked.tool_call_id.clone())
        };
        for (id, task) in reports {
            self.emit_subagent(&turn, &tool_call_id, &id, task);
        }
        let run_status = pi_async_subagent_status(pi_record_string(run, "state"));
        if matches!(run_status, None | Some("running" | "pending")) {
            return;
        }
        // pi-subagents can settle the run one snapshot before its last step.
        if !children_settled {
            return;
        }
        let provider_turn_id = turn.provider_turn_id();
        let another = {
            let mut state = self.state();
            state.pi_async_runs.remove(run_id);
            state
                .pi_async_runs
                .values()
                .any(|other| other.turn.provider_turn_id() == provider_turn_id)
        };
        if !another {
            self.emit_background_work(provider_turn_id, false);
        }
    }
}
