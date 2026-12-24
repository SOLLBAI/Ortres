#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/server/adapter.ts` lines 1451–1938 (#2420): the rows of
//! reasoning, text segments, tool calls, plans and todo lists.

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::cursor_projection_target::{
    ActiveCursorTextSegment, ActiveCursorTextStream, ActiveCursorToolCall, ActiveCursorTurn,
    ActiveCursorTurnState, CursorProjectionTarget, CursorSession, MAX_CURSOR_STREAMED_OUTPUT_CHARS,
    TextRow, id_allocator, native_ref, now_iso, parent_target, resolve_item_ordinal, str_field,
};
use super::native_thread_id::{
    cursor_todo_steps, cursor_tool_failed, cursor_tool_file_name, cursor_tool_name,
    cursor_tool_output, cursor_tool_output_text, cursor_tool_search_pattern,
    cursor_tool_search_results,
};
use crate::mcp_tool_presentation::{McpToolPresentationInput, mcp_tool_presentation};
use crate::tool_activity_presentation::{format_read_tool_label, format_search_tool_label};

/// `"assistant" | "reasoning"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorTextKind {
    Assistant,
    Reasoning,
}

impl CursorTextKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::Reasoning => "reasoning",
        }
    }
}

/// `toolCall.type`.
pub fn tool_type(tool_call: &Value) -> &str {
    str_field(tool_call, "type").unwrap_or_default()
}

/// `toolCall.result?.status`.
fn result_status(tool_call: &Value) -> Option<&str> {
    tool_call
        .get("result")
        .and_then(|result| str_field(result, "status"))
}

/// `toolCall.result.value` of a success.
pub fn success_value(tool_call: &Value) -> Option<&Value> {
    if result_status(tool_call) == Some("success") {
        tool_call.pointer("/result/value")
    } else {
        None
    }
}

/// `text.slice(-length)`, in UTF-16 units. A surrogate pair cut in half is left out.
pub fn utf16_tail(text: &str, length: usize) -> &str {
    let mut units = 0;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        units += character.len_utf16();
        if units > length {
            break;
        }
        start = index;
    }
    &text[start..]
}

/// Sets a key unless the value is absent, as an `undefined` spread does.
fn set(item: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        item.insert(key.to_owned(), value);
    }
}

fn file_change(tool_call: &Value, output_text: &str) -> Map<String, Value> {
    let mut item = Map::new();
    item.insert("type".to_owned(), json!("file_change"));
    item.insert(
        "fileName".to_owned(),
        json!(cursor_tool_file_name(tool_call)),
    );
    let edited = success_value(tool_call).filter(|_| tool_type(tool_call) == "edit");
    let edited = |key: &str| edited.and_then(|value| value.get(key)).cloned();
    set(&mut item, "additions", edited("linesAdded"));
    set(&mut item, "deletions", edited("linesRemoved"));
    let failure_text = || {
        (result_status(tool_call) == Some("error") && !js_trim(output_text).is_empty())
            .then(|| json!(output_text))
    };
    set(
        &mut item,
        "diffStr",
        edited("diffString").or_else(failure_text),
    );
    if tool_type(tool_call) == "write" {
        set(
            &mut item,
            "newStr",
            tool_call.pointer("/args/fileText").cloned(),
        );
    }
    item
}

fn file_search(tool_call: &Value, output_text: &str) -> Map<String, Value> {
    let args = tool_call.get("args").cloned().unwrap_or_default();
    let pattern = cursor_tool_search_pattern(tool_call);
    let search_path = match tool_type(tool_call) {
        "grep" => str_field(&args, "path").map(str::to_owned),
        "glob" => str_field(&args, "targetDirectory").map(str::to_owned),
        "semSearch" => args
            .get("targetDirectories")
            .and_then(Value::as_array)
            .map(|directories| {
                directories
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            }),
        _ => pattern.clone(),
    };
    let results = if result_status(tool_call) == Some("error") && !js_trim(output_text).is_empty() {
        let file_name = search_path
            .as_deref()
            .map(js_trim)
            .filter(|path| !path.is_empty())
            .unwrap_or(".");
        vec![json!({ "fileName": file_name, "preview": output_text })]
    } else {
        cursor_tool_search_results(tool_call)
    };
    let mut label = Map::new();
    label.insert("input".to_owned(), args);
    set(
        &mut label,
        "pattern",
        pattern.as_ref().map(|text| json!(text)),
    );
    let mut item = Map::new();
    item.insert(
        "title".to_owned(),
        json!(format_search_tool_label(Some(&label))),
    );
    item.insert("type".to_owned(), json!("file_search"));
    set(&mut item, "pattern", pattern.map(Value::String));
    set(
        &mut item,
        "results",
        (!results.is_empty()).then_some(Value::Array(results)),
    );
    item
}

/// What a tool call adds to its turn item.
fn tool_fields(tool_call: &Value, output_text: &str) -> Map<String, Value> {
    let args = tool_call.get("args").cloned().unwrap_or_default();
    let mut item = Map::new();
    match tool_type(tool_call) {
        "shell" => {
            item.insert("type".to_owned(), json!("command_execution"));
            set(&mut item, "input", args.get("command").cloned());
            if !output_text.is_empty() {
                item.insert("output".to_owned(), json!(output_text));
            }
            let exit_code = success_value(tool_call).and_then(|value| value.get("exitCode"));
            set(&mut item, "exitCode", exit_code.cloned());
        }
        "write" | "delete" | "edit" | "generateImage" => {
            return file_change(tool_call, output_text);
        }
        "read" => {
            let path = str_field(&args, "path").unwrap_or_default();
            item.insert("title".to_owned(), json!(format_read_tool_label(path, 0)));
            item.insert("type".to_owned(), json!("dynamic_tool"));
            item.insert("toolName".to_owned(), json!("Read"));
            item.insert("input".to_owned(), args);
            set(&mut item, "output", cursor_tool_output(tool_call));
        }
        "glob" | "grep" | "ls" | "readLints" | "semSearch" => {
            return file_search(tool_call, output_text);
        }
        kind => {
            item.insert("type".to_owned(), json!("dynamic_tool"));
            let mut input = args;
            if kind == "mcp" {
                let presentation = mcp_tool_presentation(
                    McpToolPresentationInput {
                        server_name: input.get("providerIdentifier"),
                        tool_name: input.get("toolName"),
                        ..McpToolPresentationInput::default()
                    },
                    // Only icon and source URLs are resolved, and Cursor reports neither.
                    &|_| None,
                );
                if let Ok(Value::Object(presentation)) = serde_json::to_value(presentation) {
                    item.extend(presentation);
                }
                input = input
                    .get("args")
                    .filter(|args| !args.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
            }
            item.insert("toolName".to_owned(), json!(cursor_tool_name(tool_call)));
            item.insert("input".to_owned(), input);
            set(&mut item, "output", cursor_tool_output(tool_call));
        }
    }
    item
}

/// The input of `emitPlanArtifacts` and `emitTodoArtifacts`.
pub struct EmitPlanArtifactsInput<'a> {
    pub turn: &'a ActiveCursorTurn,
    pub call_id: &'a str,
    pub completed: bool,
    pub failed: bool,
}

impl CursorSession {
    /// `emitReasoning`.
    pub fn emit_reasoning(
        &self,
        target: &CursorProjectionTarget,
        segment: Option<&ActiveCursorTextSegment>,
        completed: bool,
    ) {
        let Some(segment) = segment.filter(|segment| !segment.text.is_empty()) else {
            return;
        };
        let row = TextRow::new(target, segment, completed);
        self.events.node(row.node("reasoning"));
        self.events.turn_item(row.turn_item(json!({
            "type": "reasoning",
            "text": segment.text,
            "streaming": !completed,
        })));
    }

    /// `completeAssistant`.
    pub fn complete_assistant(&self, turn: &ActiveCursorTurn, state: &mut ActiveCursorTurnState) {
        if let Some(segment) = state.assistant.current.take() {
            self.emit_assistant(&parent_target(turn), Some(&segment), true);
        }
    }

    /// `completeReasoning`.
    pub fn complete_reasoning(&self, turn: &ActiveCursorTurn, state: &mut ActiveCursorTurnState) {
        if let Some(segment) = state.reasoning.current.take() {
            self.emit_reasoning(&parent_target(turn), Some(&segment), true);
        }
    }

    /// `emitToolArtifacts`.
    pub fn emit_tool_artifacts(
        &self,
        active: &ActiveCursorToolCall,
        completed: bool,
        unfinished_status: Option<&str>,
    ) {
        let tool_call = &active.tool_call;
        let target = &active.target;
        let now = now_iso();
        let status = if !completed {
            "running"
        } else if let Some(unfinished_status) = unfinished_status {
            unfinished_status
        } else if cursor_tool_failed(tool_call) {
            "failed"
        } else {
            "completed"
        };
        let completed_at = completed.then_some(now.as_str());
        let node_id = id_allocator::node(&active.call_id);
        let native_item_ref = native_ref(&active.call_id, "strong");
        let mut output_text = cursor_tool_output_text(tool_call);
        if output_text.is_empty() {
            output_text =
                utf16_tail(&active.streamed_output, MAX_CURSOR_STREAMED_OUTPUT_CHARS).to_owned();
        }
        self.events.node(json!({
            "id": node_id,
            "threadId": target.thread_id,
            "runId": target.run_id,
            "parentNodeId": target.parent_node_id,
            "rootNodeId": target.root_node_id,
            "kind": "tool_call",
            "status": status,
            "countsForRun": false,
            "providerThreadId": target.provider_thread_id,
            "providerTurnId": target.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": active.started_at,
            "completedAt": completed_at,
        }));
        let mut turn_item = json!({
            "id": id_allocator::turn_item(&active.call_id),
            "threadId": target.thread_id,
            "runId": target.run_id,
            "nodeId": node_id,
            "providerThreadId": target.provider_thread_id,
            "providerTurnId": target.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "parentItemId": null,
            "ordinal": active.ordinal,
            "status": status,
            "title": null,
            "startedAt": active.started_at,
            "completedAt": completed_at,
            "updatedAt": now,
        });
        if let Some(turn_item) = turn_item.as_object_mut() {
            turn_item.extend(tool_fields(tool_call, &output_text));
        }
        self.events.turn_item(turn_item);
    }

    /// `ensureToolStarted`. The tool is in `state.tools` afterwards.
    pub fn ensure_tool_started(
        &self,
        turn: &ActiveCursorTurn,
        state: &mut ActiveCursorTurnState,
        call_id: &str,
        tool_call: &Value,
    ) {
        if let Some(existing) = state.tools.get_mut(call_id) {
            existing.tool_call = tool_call.clone();
            return;
        }
        let active = ActiveCursorToolCall {
            call_id: call_id.to_owned(),
            tool_call: tool_call.clone(),
            target: parent_target(turn),
            ordinal: resolve_item_ordinal(turn, state, call_id),
            started_at: now_iso(),
            streamed_output: String::new(),
            streamed_output_length: 0,
        };
        self.emit_tool_artifacts(&active, false, None);
        state.tools.insert(call_id, active);
    }

    /// `emitPlanArtifacts`.
    pub fn emit_plan_artifacts(
        &self,
        input: &EmitPlanArtifactsInput<'_>,
        state: &mut ActiveCursorTurnState,
        markdown: &str,
    ) {
        self.emit_plan_rows(
            input,
            state,
            &format!("plan:{}", input.call_id),
            "plan",
            "proposed_plan",
            &json!({ "markdown": markdown }),
            json!({ "streaming": !input.completed }),
        );
    }

    /// `emitTodoArtifacts`.
    pub fn emit_todo_artifacts(
        &self,
        input: &EmitPlanArtifactsInput<'_>,
        state: &mut ActiveCursorTurnState,
        tool_call: &Value,
    ) {
        self.emit_plan_rows(
            input,
            state,
            &format!("todos:{}", input.call_id),
            "todo_list",
            "todo_list",
            &json!({ "steps": cursor_todo_steps(tool_call) }),
            json!({}),
        );
    }

    /// The node, plan and turn item a proposed plan and a todo list share. `content` goes into
    /// both the plan and the turn item, `item_only` just into the latter.
    #[allow(clippy::too_many_arguments)]
    fn emit_plan_rows(
        &self,
        input: &EmitPlanArtifactsInput<'_>,
        state: &mut ActiveCursorTurnState,
        native_item_id: &str,
        node_kind: &str,
        plan_kind: &str,
        content: &Value,
        item_only: Value,
    ) {
        let turn = input.turn;
        let now = now_iso();
        let plan_id = self.resolve_plan_id(turn, native_item_id);
        let ordinal = resolve_item_ordinal(turn, state, native_item_id);
        let node_id = id_allocator::node(native_item_id);
        let status = if input.failed {
            "failed"
        } else if input.completed {
            "completed"
        } else {
            "running"
        };
        let completed_at = input.completed.then_some(now.as_str());
        let native_item_ref = native_ref(input.call_id, "strong");
        self.events.node(json!({
            "id": node_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "parentNodeId": turn.input.root_node_id,
            "rootNodeId": turn.input.root_node_id,
            "kind": node_kind,
            "status": status,
            "countsForRun": false,
            "providerThreadId": turn.provider_thread_id(),
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": turn.started_at,
            "completedAt": completed_at,
        }));
        let mut plan = json!({
            "id": plan_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": node_id,
            "kind": plan_kind,
            "status": if input.completed { "active" } else { "draft" },
        });
        let mut turn_item = json!({
            "id": id_allocator::turn_item(native_item_id),
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": node_id,
            "providerThreadId": turn.provider_thread_id(),
            "providerTurnId": turn.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": status,
            "title": null,
            "startedAt": turn.started_at,
            "completedAt": completed_at,
            "updatedAt": now,
            "type": plan_kind,
            "planId": plan_id,
        });
        for record in [&mut plan, &mut turn_item] {
            if let (Some(record), Some(content)) = (record.as_object_mut(), content.as_object()) {
                record.extend(content.clone());
            }
        }
        if let (Some(record), Value::Object(fields)) = (turn_item.as_object_mut(), item_only) {
            record.extend(fields);
        }
        self.events.plan(plan);
        self.events.turn_item(turn_item);
    }
}

/// `appendTextSegment`: the first text of a segment gives it its id and place.
pub fn append_text_segment(
    turn: &ActiveCursorTurn,
    state: &mut ActiveCursorTurnState,
    kind: CursorTextKind,
    text: &str,
) {
    let stream = text_stream(state, kind);
    if let Some(current) = &mut stream.current {
        current.text.push_str(text);
        return;
    }
    stream.next_segment += 1;
    let native_item_id = format!("{}:{}:{}", kind.as_str(), turn.run_id, stream.next_segment);
    let ordinal = resolve_item_ordinal(turn, state, &native_item_id);
    text_stream(state, kind).current = Some(ActiveCursorTextSegment {
        native_item_id,
        started_at: now_iso(),
        ordinal,
        text: text.to_owned(),
    });
}

fn text_stream(
    state: &mut ActiveCursorTurnState,
    kind: CursorTextKind,
) -> &mut ActiveCursorTextStream {
    match kind {
        CursorTextKind::Assistant => &mut state.assistant,
        CursorTextKind::Reasoning => &mut state.reasoning,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_tail_counts_utf16_units_and_never_splits_a_pair() {
        assert_eq!(utf16_tail("abcdef", 3), "def");
        assert_eq!(utf16_tail("ab", 3), "ab");
        assert_eq!(utf16_tail("a😀b", 3), "😀b");
        assert_eq!(utf16_tail("a😀b", 2), "b");
        assert_eq!(utf16_tail("abc", 0), "");
    }

    #[test]
    fn file_changes_carry_what_the_tool_reported() {
        let edit = json!({
            "type": "edit",
            "args": { "path": "a.ts" },
            "result": {
                "status": "success",
                "value": { "linesAdded": 2, "linesRemoved": 1, "diffString": "@@" },
            },
        });
        assert_eq!(
            Value::Object(tool_fields(&edit, "{}")),
            json!({
                "type": "file_change",
                "fileName": "a.ts",
                "additions": 2,
                "deletions": 1,
                "diffStr": "@@",
            })
        );
        let write = json!({
            "type": "write",
            "args": { "path": "b.ts", "fileText": "x" },
            "result": { "status": "error", "error": "denied" },
        });
        assert_eq!(
            Value::Object(tool_fields(&write, "denied")),
            json!({
                "type": "file_change",
                "fileName": "b.ts",
                "diffStr": "denied",
                "newStr": "x",
            })
        );
    }
}
