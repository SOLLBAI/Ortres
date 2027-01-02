#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/server/adapter.ts` lines 1939–2434 (#2421): the rows of
//! a Cursor Task and its child thread, and the updates of tools.

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use serde_json::{Value, json};

use super::cursor_projection_target::{
    ActiveCursorSubagent, ActiveCursorTextSegment, ActiveCursorTextStream, ActiveCursorToolCall,
    ActiveCursorTurn, ActiveCursorTurnState, CursorSession, InsertionMap, child_projection_target,
    id_allocator, native_ref, now_iso, resolve_item_ordinal, spread, str_field,
};
use super::emit_reasoning::{CursorTextKind, EmitPlanArtifactsInput, success_value, tool_type};
use super::native_thread_id::{assistant_texts_from_conversation_steps, cursor_tool_failed};
use super::nested_tool_result::tool_calls_from_conversation_steps;
use crate::provider_core::server_subagent_projection::{
    ConversationRole, MakeSubagentChildThreadInput, MakeSubagentConversationArtifactsInput,
    SubagentThreadTitleInput, make_subagent_child_thread, make_subagent_conversation_artifacts,
    subagent_thread_title,
};
use crate::provider_cursor::server_cursor_agent_sdk::CURSOR_PROVIDER;

fn task_status(subagent: &ActiveCursorSubagent) -> &str {
    str_field(&subagent.task, "status").unwrap_or_default()
}

/// Whether the task is still pending, running or waiting.
pub fn is_subagent_active(subagent: &ActiveCursorSubagent) -> bool {
    is_orchestration_v2_work_active(task_status(subagent))
}

/// `value ?? fallback` for a nullable field.
fn present<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|field| !field.is_null())
}

fn child_tool_id(call_id: &str, nested_call_id: &str) -> String {
    format!("{call_id}:child-tool:{nested_call_id}")
}

impl CursorSession {
    /// `emitSubagent`.
    pub fn emit_subagent(
        &self,
        turn: &ActiveCursorTurn,
        state: &mut ActiveCursorTurnState,
        call_id: &str,
        tool_call: &Value,
        completed: bool,
        status: Option<&str>,
    ) {
        let args = tool_call.get("args").cloned().unwrap_or_default();
        let result = success_value(tool_call);
        let is_new = match state.subagents.get(call_id) {
            Some(existing) if !is_subagent_active(existing) && !completed => return,
            existing => existing.is_none(),
        };
        let now = now_iso();
        let status = status.unwrap_or(if !completed {
            "running"
        } else if cursor_tool_failed(tool_call) {
            "failed"
        } else {
            "completed"
        });
        let steps = result
            .and_then(|result| result.get("conversationSteps"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut result_parts = assistant_texts_from_conversation_steps(steps);
        result_parts.extend(
            result
                .and_then(|result| str_field(result, "resultSuffix"))
                .map(str::to_owned),
        );
        result_parts.retain(|part| !js_trim(part).is_empty());
        let result_text = result_parts.join("\n");

        if is_new {
            self.add_subagent(turn, state, call_id, tool_call, &args, &now);
        }
        let Some(subagent) = state.subagents.get_mut(call_id) else {
            return;
        };
        let model = str_field(&args, "model")
            .map(js_trim)
            .filter(|model| !model.is_empty())
            .map(|model| json!(model))
            .or_else(|| present(&subagent.task, "model").cloned());
        let task_result = if result_text.is_empty() {
            subagent.task.get("result").cloned().unwrap_or_default()
        } else {
            json!(result_text)
        };
        let completed_at = if completed {
            present(&subagent.task, "completedAt")
                .cloned()
                .unwrap_or_else(|| json!(now))
        } else {
            Value::Null
        };
        let task = spread(
            &subagent.task,
            json!({
                "model": model,
                "status": status,
                "result": task_result,
                "completedAt": completed_at,
                "updatedAt": now,
            }),
        );
        subagent.task.clone_from(&task);
        subagent.tool_call.clone_from(tool_call);

        self.events.node(json!({
            "id": task["id"],
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "parentNodeId": turn.input.root_node_id,
            "rootNodeId": turn.input.root_node_id,
            "kind": "subagent",
            "status": status,
            "countsForRun": false,
            "providerThreadId": turn.provider_thread_id(),
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": task["nativeTaskRef"],
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": task["startedAt"],
            "completedAt": task["completedAt"],
        }));
        self.events.node(json!({
            "id": subagent.child_root_node_id,
            "threadId": subagent.child_thread_id,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": subagent.child_root_node_id,
            "kind": "root_turn",
            "status": status,
            "countsForRun": false,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": task["nativeTaskRef"],
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": task["startedAt"],
            "completedAt": task["completedAt"],
        }));
        self.events.subagent(task.clone());
        self.events.turn_item(json!({
            "id": subagent.turn_item_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": task["id"],
            "providerThreadId": turn.provider_thread_id(),
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": task["nativeTaskRef"],
            "parentItemId": null,
            "ordinal": subagent.turn_item_ordinal,
            "status": status,
            "title": task["title"],
            "startedAt": task["startedAt"],
            "completedAt": task["completedAt"],
            "updatedAt": now,
            "type": "subagent",
            "subagentId": task["id"],
            "origin": task["origin"],
            "driver": task["driver"],
            "providerInstanceId": task["providerInstanceId"],
            "childThreadId": subagent.child_thread_id,
            "prompt": task["prompt"],
            "result": task["result"],
        }));

        if completed && !subagent.result_projected {
            self.project_subagent_result(subagent, status, steps, &result_parts, &now);
        }
    }

    /// The first sight of a task: its child thread and the prompt it was given.
    fn add_subagent(
        &self,
        turn: &ActiveCursorTurn,
        state: &mut ActiveCursorTurnState,
        call_id: &str,
        tool_call: &Value,
        args: &Value,
        now: &str,
    ) {
        let node_id = id_allocator::node(call_id);
        let child_root_node_id = id_allocator::node(&format!("{call_id}:child-root"));
        let child_thread_id =
            id_allocator::subagent_thread(&format!("{}:task:{call_id}", turn.run_id));
        let instance_id = &turn.input.model_selection.instance_id;
        let prompt = str_field(args, "prompt").unwrap_or_default();
        let description = str_field(args, "description");
        let subagent = ActiveCursorSubagent {
            task: json!({
                "id": node_id,
                "threadId": turn.input.thread_id,
                "runId": turn.input.run_id,
                "parentNodeId": turn.input.root_node_id,
                "origin": "provider_native",
                "createdBy": "agent",
                "driver": CURSOR_PROVIDER,
                "providerInstanceId": instance_id,
                "providerThreadId": null,
                "childThreadId": child_thread_id,
                "nativeTaskRef": native_ref(call_id, "strong"),
                "prompt": prompt,
                "title": description,
                "result": null,
                "startedAt": now,
            }),
            tool_call: tool_call.clone(),
            call_id: call_id.to_owned(),
            child_thread_id: child_thread_id.clone(),
            child_root_node_id: child_root_node_id.clone(),
            turn_item_id: id_allocator::turn_item(call_id),
            turn_item_ordinal: resolve_item_ordinal(turn, state, call_id),
            next_child_ordinal: 100,
            result_projected: false,
            live_tool_call_ids: HashSet::new(),
            streamed_assistant_text: String::new(),
            tools: InsertionMap::default(),
            assistant: ActiveCursorTextStream::default(),
            reasoning: ActiveCursorTextStream::default(),
        };
        state.subagents.insert(call_id, subagent);

        let title = subagent_thread_title(&SubagentThreadTitleInput {
            parent_title: str_field(&turn.input.app_thread, "title")
                .unwrap_or_default()
                .to_owned(),
            title: description.map(str::to_owned),
            prompt: prompt.to_owned(),
            ordinal: i64::try_from(state.subagents.len()).unwrap_or(i64::MAX),
        });
        self.events
            .app_thread_created(make_subagent_child_thread(&MakeSubagentChildThreadInput {
                parent_thread: turn.input.app_thread.clone(),
                child_thread_id: child_thread_id.clone(),
                parent_node_id: node_id,
                active_provider_thread_id: None,
                provider_instance_id: instance_id.clone(),
                model_selection: json!(turn.input.model_selection),
                title,
                now: json!(now),
                created_by: json!("agent"),
                creation_source: json!("provider"),
            }));
        self.emit_conversation(
            &child_thread_id,
            &child_root_node_id,
            &format!("{call_id}:prompt"),
            ConversationRole::User,
            Some(turn.input.thread_id.clone()),
            prompt,
            100,
            now,
        );
    }

    /// A message of the child conversation and its turn item.
    #[allow(clippy::too_many_arguments)]
    fn emit_conversation(
        &self,
        child_thread_id: &str,
        child_root_node_id: &str,
        native_item_id: &str,
        role: ConversationRole,
        sender_thread_id: Option<String>,
        text: &str,
        ordinal: u64,
        now: &str,
    ) {
        let artifacts =
            make_subagent_conversation_artifacts(&MakeSubagentConversationArtifactsInput {
                message_id: id_allocator::message(native_item_id),
                sender_thread_id,
                turn_item_id: id_allocator::turn_item(native_item_id),
                thread_id: child_thread_id.to_owned(),
                root_node_id: child_root_node_id.to_owned(),
                provider_thread_id: None,
                provider_turn_id: None,
                native_item_ref: Some(native_ref(native_item_id, "weak")),
                role,
                text: text.to_owned(),
                workflow_script: None,
                ordinal: i64::try_from(ordinal).unwrap_or(i64::MAX),
                now: json!(now),
            });
        self.events.message(artifacts.message);
        self.events.turn_item(artifacts.turn_item);
    }

    /// What a finished task's saved steps add to the rows streamed live.
    fn project_subagent_result(
        &self,
        subagent: &mut ActiveCursorSubagent,
        status: &str,
        steps: &[Value],
        result_parts: &[String],
        now: &str,
    ) {
        self.complete_subagent_reasoning(subagent);
        self.complete_subagent_assistant(subagent);
        // A tool with neither a live completion nor a saved step has an unknown outcome.
        let unfinished_status = match status {
            "interrupted" | "failed" | "cancelled" => status,
            _ => "interrupted",
        };
        let saved_tools = tool_calls_from_conversation_steps(steps);
        for mut tool in subagent.tools.take_values() {
            let saved = saved_tools.iter().find(|nested| {
                nested.call_id.as_deref().is_some_and(|nested_call_id| {
                    child_tool_id(&subagent.call_id, nested_call_id) == tool.call_id
                })
            });
            if let Some(saved) = saved {
                tool.tool_call.clone_from(&saved.tool_call);
            }
            self.emit_tool_artifacts(&tool, true, saved.is_none().then_some(unfinished_status));
        }
        for (index, nested) in saved_tools.into_iter().enumerate() {
            if nested
                .call_id
                .as_deref()
                .is_some_and(|call_id| subagent.live_tool_call_ids.contains(call_id))
            {
                continue;
            }
            // Ordinals get their own path so they cannot collide with a real Cursor call ID like "1".
            let call_id = match nested.call_id.filter(|call_id| !call_id.is_empty()) {
                Some(nested_call_id) => child_tool_id(&subagent.call_id, &nested_call_id),
                None => format!("{}:saved-child-tool:{}", subagent.call_id, index + 1),
            };
            subagent.next_child_ordinal += 1;
            let active = ActiveCursorToolCall {
                call_id,
                tool_call: nested.tool_call,
                target: child_projection_target(subagent),
                ordinal: subagent.next_child_ordinal,
                started_at: str_field(&subagent.task, "startedAt")
                    .unwrap_or(now)
                    .to_owned(),
                streamed_output: String::new(),
                streamed_output_length: 0,
            };
            self.emit_tool_artifacts(&active, true, None);
        }
        let unstreamed_result = result_parts
            .iter()
            .filter(|part| !subagent.streamed_assistant_text.contains(js_trim(part)))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        if !unstreamed_result.is_empty() {
            subagent.next_child_ordinal += 1;
            self.emit_conversation(
                &subagent.child_thread_id,
                &subagent.child_root_node_id,
                &format!("{}:result", subagent.call_id),
                ConversationRole::Assistant,
                None,
                &unstreamed_result,
                subagent.next_child_ordinal,
                now,
            );
        }
        subagent.result_projected = true;
    }

    /// `completeSubagentAssistant`.
    pub fn complete_subagent_assistant(&self, subagent: &mut ActiveCursorSubagent) {
        if let Some(segment) = subagent.assistant.current.take() {
            self.emit_assistant(&child_projection_target(subagent), Some(&segment), true);
        }
    }

    /// `completeSubagentReasoning`.
    pub fn complete_subagent_reasoning(&self, subagent: &mut ActiveCursorSubagent) {
        if let Some(segment) = subagent.reasoning.current.take() {
            self.emit_reasoning(&child_projection_target(subagent), Some(&segment), true);
        }
    }

    /// `handleTaskUpdate`.
    pub fn handle_task_update(&self, state: &mut ActiveCursorTurnState, update: &Value) {
        let Some(subagent) = str_field(update, "callId")
            .and_then(|call_id| state.subagents.get_mut(call_id))
            .filter(|subagent| is_subagent_active(subagent))
        else {
            return;
        };
        let Some(task_update) = update.get("taskUpdate") else {
            return;
        };
        let text = str_field(task_update, "text").unwrap_or_default();
        match tool_type(task_update) {
            "text-delta" => {
                subagent.streamed_assistant_text.push_str(text);
                self.complete_subagent_reasoning(subagent);
                append_subagent_text(subagent, CursorTextKind::Assistant, text);
                self.emit_assistant(
                    &child_projection_target(subagent),
                    subagent.assistant.current.as_ref(),
                    false,
                );
            }
            "thinking-delta" => {
                self.complete_subagent_assistant(subagent);
                append_subagent_text(subagent, CursorTextKind::Reasoning, text);
                self.emit_reasoning(
                    &child_projection_target(subagent),
                    subagent.reasoning.current.as_ref(),
                    false,
                );
            }
            "thinking-completed" => self.complete_subagent_reasoning(subagent),
            "step-completed" => {
                self.complete_subagent_assistant(subagent);
                self.complete_subagent_reasoning(subagent);
            }
            kind @ ("tool-call-started" | "partial-tool-call" | "tool-call-completed") => {
                let call_id = str_field(task_update, "callId").unwrap_or_default();
                let tool_call = task_update.get("toolCall").cloned().unwrap_or_default();
                subagent.live_tool_call_ids.insert(call_id.to_owned());
                self.complete_subagent_assistant(subagent);
                self.complete_subagent_reasoning(subagent);
                let nested_call_id = child_tool_id(&subagent.call_id, call_id);
                let completed = kind == "tool-call-completed";
                if subagent.tools.get(&nested_call_id).is_none() {
                    subagent.next_child_ordinal += 1;
                    let active = ActiveCursorToolCall {
                        call_id: nested_call_id.clone(),
                        tool_call: tool_call.clone(),
                        target: child_projection_target(subagent),
                        ordinal: subagent.next_child_ordinal,
                        started_at: now_iso(),
                        streamed_output: String::new(),
                        streamed_output_length: 0,
                    };
                    self.emit_tool_artifacts(&active, false, None);
                    subagent.tools.insert(&nested_call_id, active);
                }
                if let Some(active) = subagent.tools.get_mut(&nested_call_id) {
                    active.tool_call = tool_call;
                    if kind != "tool-call-started" {
                        self.emit_tool_artifacts(active, completed, None);
                    }
                }
                if completed {
                    subagent.tools.remove(&nested_call_id);
                }
            }
            _ => {}
        }
    }

    /// `handleToolUpdate`.
    pub fn handle_tool_update(
        &self,
        turn: &ActiveCursorTurn,
        state: &mut ActiveCursorTurnState,
        update: &Value,
    ) {
        let kind = tool_type(update);
        let completed = kind == "tool-call-completed";
        let call_id = str_field(update, "callId").unwrap_or_default();
        let Some(tool_call) = update.get("toolCall") else {
            return;
        };
        let plan_input = EmitPlanArtifactsInput {
            turn,
            call_id,
            completed,
            failed: completed && cursor_tool_failed(tool_call),
        };
        match tool_type(tool_call) {
            "createPlan" => {
                let markdown = tool_call.pointer("/args/plan").and_then(Value::as_str);
                self.emit_plan_artifacts(&plan_input, state, markdown.unwrap_or_default());
            }
            "updateTodos" => self.emit_todo_artifacts(&plan_input, state, tool_call),
            "task" => {
                if kind != "partial-tool-call" {
                    self.emit_subagent(turn, state, call_id, tool_call, completed, None);
                }
            }
            _ => {
                self.ensure_tool_started(turn, state, call_id, tool_call);
                if kind != "tool-call-started"
                    && let Some(active) = state.tools.get(call_id)
                {
                    self.emit_tool_artifacts(active, completed, None);
                }
                if completed {
                    state.tools.remove(call_id);
                }
            }
        }
    }
}

/// `appendSubagentText`.
pub fn append_subagent_text(subagent: &mut ActiveCursorSubagent, kind: CursorTextKind, text: &str) {
    let stream = match kind {
        CursorTextKind::Assistant => &mut subagent.assistant,
        CursorTextKind::Reasoning => &mut subagent.reasoning,
    };
    if let Some(current) = &mut stream.current {
        current.text.push_str(text);
        return;
    }
    stream.next_segment += 1;
    subagent.next_child_ordinal += 1;
    stream.current = Some(ActiveCursorTextSegment {
        native_item_id: format!(
            "{}:{}:{}",
            subagent.call_id,
            kind.as_str(),
            stream.next_segment
        ),
        started_at: now_iso(),
        ordinal: subagent.next_child_ordinal,
        text: text.to_owned(),
    });
}
