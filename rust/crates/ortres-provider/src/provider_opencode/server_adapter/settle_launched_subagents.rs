#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 1909–2379 (part 6, #2569):
//! settling launched subagents, tool and todo rows, and runtime requests.

use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::TerminalTurnStatus;
use super::abort_descendants::{
    OpenCodeSession, id_allocator, id_of, item_ordinal, lock, provider_thread_id, set_by_id,
    spread, str_field, turn_item_row, turn_node,
};
use super::active_open_code_turn::{
    ActiveOpenCodeTurn, OpenCodeRequestOwner, OpenCodeSubagentContext, OpenCodeThreadState,
    PendingOpenCodeRequest, now_iso,
};
use super::sdk_response_for_raw_log::{
    tool_completed_at, tool_input, tool_output, tool_started_at, tool_status, tool_title,
};
use crate::mcp_tool_presentation::{McpToolPresentationInput, mcp_tool_presentation};
use crate::provider_opencode::server_open_code_runtime::OpenCodeQuestion;
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::open_code_question_id;
use crate::provider_opencode::server_open_code_runtime_permissions::open_code_permission_request_kind;
use crate::provider_opencode::server_tool_items::{
    open_code_tool_output, open_code_tool_turn_item,
};

/// A request of OpenCode, with its native payload.
#[derive(Debug, Clone)]
pub enum OpenCodeNativeRequest {
    Permission(Value),
    Question(Value),
}

impl OpenCodeNativeRequest {
    pub fn value(&self) -> &Value {
        match self {
            Self::Permission(value) | Self::Question(value) => value,
        }
    }
}

/// `name.replace(/[^a-zA-Z0-9_-]/g, "_")`, which replaces each UTF-16 unit.
fn tool_name_prefix(server_name: &str) -> String {
    let mut prefix: String = server_name
        .encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') => {
                char::from(byte)
            }
            _ => '_',
        })
        .collect();
    prefix.push('_');
    prefix
}

/// The first of `texts` that is not blank, trimmed.
fn first_text(texts: &[&str]) -> Option<String> {
    texts
        .iter()
        .map(|text| js_trim(text))
        .find(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The SDK's `QuestionInfo` as the runtime helpers take it.
pub fn native_questions(request: &Value) -> Vec<OpenCodeQuestion> {
    let text = |question: &Value, key| str_field(question, key).unwrap_or_default().to_owned();
    request["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|question| OpenCodeQuestion {
            header: text(question, "header"),
            question: text(question, "question"),
        })
        .collect()
}

/// `requestQuestions`.
pub fn request_questions(request: &Value) -> Vec<Value> {
    let natives = request["questions"].as_array().into_iter().flatten();
    natives
        .zip(native_questions(request))
        .enumerate()
        .map(|(index, (native, question))| {
            let fallback = format!("Question {}", index + 1);
            let options: Vec<Value> = native["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|option| {
                    let label = str_field(option, "label").unwrap_or_default();
                    let description = str_field(option, "description").unwrap_or_default();
                    json!({
                        "label": first_text(&[label, "Option"]),
                        "description": first_text(&[description, label, "Option"]),
                    })
                })
                .collect();
            let mut projected = json!({
                "id": open_code_question_id(index, &question),
                "header": first_text(&[&question.header, &fallback]),
                "question": first_text(&[&question.question, &question.header, &fallback]),
            });
            if let Some(multiple) = native.get("multiple") {
                projected["multiSelect"] = multiple.clone();
            }
            if let Some(custom) = native.get("custom") {
                projected["allowCustomAnswer"] = custom.clone();
            }
            projected["options"] = json!(options);
            projected
        })
        .collect()
}

impl OpenCodeSession {
    /// Ends each launched subagent that `is_affected` picks, with the outcome of its child.
    async fn settle_launches(
        &self,
        outcome: TerminalTurnStatus,
        is_affected: impl Fn(&OpenCodeSubagentContext) -> bool,
    ) -> Result<(), OpenCodeRuntimeError> {
        let contexts = self.state().subagents.clone();
        for context in contexts {
            if !is_affected(&context) {
                continue;
            }
            // Taken, so a Stop and the child's own idle do not both settle it.
            let launch = lock(&context.state).launch.take();
            if let Some(launch) = launch {
                self.emit_subagent(
                    &context.parent_state,
                    &context.parent_turn,
                    &launch,
                    Some(outcome),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// `settleLaunchedSubagents`.
    pub async fn settle_launched_subagents(
        &self,
        child_session_id: &str,
        outcome: Option<TerminalTurnStatus>,
    ) -> Result<(), OpenCodeRuntimeError> {
        let (thread, error_outcome) = {
            let mut session = self.state();
            (
                session.thread(child_session_id).cloned(),
                session.session_error_outcomes.remove(child_session_id),
            )
        };
        let last_turn = thread.and_then(|thread| {
            let fields = lock(&thread.state);
            match str_field(fields.provider_turns.last()?, "status")? {
                "interrupted" => Some(TerminalTurnStatus::Interrupted),
                "failed" => Some(TerminalTurnStatus::Failed),
                "cancelled" => Some(TerminalTurnStatus::Cancelled),
                _ => None,
            }
        });
        let child_outcome = outcome
            .or(error_outcome)
            .or(last_turn)
            .unwrap_or(TerminalTurnStatus::Completed);
        self.settle_launches(child_outcome, |context| {
            lock(&context.state).child_session_id.as_deref() == Some(child_session_id)
        })
        .await
    }

    /// `interruptLaunchedSubagents`. No idle event settles a launched child that Stop aborts before
    /// it reports busy.
    pub async fn interrupt_launched_subagents(
        &self,
        root_session_id: &str,
    ) -> Result<(), OpenCodeRuntimeError> {
        self.settle_launches(TerminalTurnStatus::Interrupted, |context| {
            let mut owner = &context.parent_state;
            while let Some(parent) = &owner.parent_subagent {
                owner = &parent.parent_state;
            }
            owner.native_session_id == root_session_id
        })
        .await
    }

    /// The names of OpenCode's MCP servers, read once per turn.
    async fn mcp_server_names(&self, turn: &ActiveOpenCodeTurn, tool: &str) -> Vec<String> {
        let known = lock(&turn.state).mcp_server_names.clone();
        if let Some(known) = known {
            return known;
        }
        if !tool.contains('_') {
            return Vec::new();
        }
        let status = (self.context.client)("mcp.status", None);
        let Ok(Ok(response)) = tokio::time::timeout(self.timeouts.mcp_status, status).await else {
            return Vec::new();
        };
        let names: Vec<String> = response["data"]
            .as_object()
            .into_iter()
            .flat_map(Map::keys)
            .cloned()
            .collect();
        lock(&turn.state).mcp_server_names = Some(names.clone());
        names
    }

    /// `...presentation` of a tool of one MCP server.
    fn tool_presentation(&self, server_name: &str, part: &Value) -> Value {
        let tool = str_field(part, "tool").unwrap_or_default();
        // The thread's own server presents as T3's tools.
        let is_own = self.context.mcp_server_name.as_deref() == Some(server_name);
        let shown_server = json!(if is_own { "t3-code" } else { server_name });
        let prefix = tool_name_prefix(server_name);
        let tool_name = json!(tool.strip_prefix(&prefix).unwrap_or_default());
        let title = tool_title(part)
            .filter(|title| title != tool)
            .map(Value::String);
        let presentation = mcp_tool_presentation(
            McpToolPresentationInput {
                server_name: Some(&shown_server),
                tool_name: Some(&tool_name),
                title: title.as_ref(),
                ..McpToolPresentationInput::default()
            },
            // Only icon URLs are normalized, and there are none.
            &|_| None,
        );
        serde_json::to_value(presentation).unwrap_or_default()
    }

    /// `emitToolPart`.
    pub async fn emit_tool_part(
        &self,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
        part: &Value,
    ) -> Result<(), OpenCodeRuntimeError> {
        let tool = str_field(part, "tool").unwrap_or_default();
        match tool.to_lowercase().as_str() {
            "task" => return self.emit_subagent(state, turn, part, None).await,
            "question" => return Ok(()),
            _ => {}
        }
        let now = now_iso();
        let part_id = id_of(part);
        let (node_status, item_status) = tool_status(part);
        let started_at = tool_started_at(part, &now);
        let completed_at = tool_completed_at(part, &now);
        let native_item_ref = self.provider_ref(part_id, "strong");
        let node_id = id_allocator::node(&self.driver, part_id);
        let thread_id = provider_thread_id(state);
        let base = turn_item_row(
            turn,
            &thread_id,
            json!({
                "id": id_allocator::turn_item(&self.driver, part_id),
                "nodeId": node_id,
                "nativeItemRef": native_item_ref,
                "ordinal": item_ordinal(turn, part_id),
                "status": item_status,
                "title": tool_title(part),
                "startedAt": started_at,
                "completedAt": completed_at,
                "updatedAt": now,
            }),
        );
        let input = tool_input(part);
        let output = tool_output(part);
        let is_native_tool = matches!(tool, "code_search" | "apply_patch");
        let matching_servers: Vec<String> = if is_native_tool {
            Vec::new()
        } else {
            let names = self.mcp_server_names(turn, tool).await;
            names
                .into_iter()
                .filter(|name| tool.starts_with(&tool_name_prefix(name)))
                .collect()
        };
        let is_completed = part["state"]["status"] == "completed";
        let files: Option<Vec<Value>> = part["state"]["attachments"]
            .as_array()
            .filter(|_| is_completed)
            .map(|files| {
                files
                    .iter()
                    .map(|file| json!({ "uri": file["url"], "mime": file["mime"] }))
                    .collect()
            });
        let turn_item = if matching_servers.is_empty() {
            let mut call = json!({ "name": tool, "input": input });
            if let Some(output) = &output {
                call["output"] = json!(output);
            }
            if let Some(files) = files {
                call["files"] = json!(files);
            }
            if let Some(metadata) = part["state"].get("metadata").filter(|_| is_completed) {
                call["completedMetadata"] = metadata.clone();
            }
            let base = base.as_object().cloned().unwrap_or_default();
            open_code_tool_turn_item(&base, &call)
        } else {
            let mut item = spread(&base, json!({ "type": "dynamic_tool" }));
            if let [server_name] = matching_servers.as_slice() {
                item = spread(&item, self.tool_presentation(server_name, part));
            }
            item["toolName"] = json!(tool);
            item["input"] = input;
            let files = files.unwrap_or_default();
            if output.is_some() || !files.is_empty() {
                item["output"] = json!(open_code_tool_output(output.as_deref(), &files));
            }
            item
        };
        self.events.node(turn_node(
            turn,
            &thread_id,
            json!({
                "id": node_id,
                "kind": "tool_call",
                "status": node_status,
                "nativeItemRef": native_item_ref,
                "startedAt": started_at,
                "completedAt": completed_at,
            }),
        ));
        self.events.turn_item(turn_item);
        Ok(())
    }

    /// `emitTodo`.
    pub fn emit_todo(&self, state: &OpenCodeThreadState, turn: &ActiveOpenCodeTurn, todos: &Value) {
        let now = now_iso();
        let plan_id = lock(&turn.state)
            .plan_id
            .get_or_insert_with(|| {
                id_allocator::allocate_plan(&self.driver, &turn.thread_id, turn.run_id.as_deref())
            })
            .clone();
        let native_item_id = format!("{}:todo:{}", state.native_session_id, turn.provider_turn_id);
        let node_id = id_allocator::node(&self.driver, &native_item_id);
        let todos = todos.as_array().map_or(&[][..], Vec::as_slice);
        // A cancelled todo is not outstanding work, and plan steps have no
        // cancelled status, so drop it rather than show it as pending.
        let steps: Vec<Value> = todos
            .iter()
            .enumerate()
            .filter(|(_, todo)| todo["status"] != "cancelled")
            .map(|(index, todo)| {
                let number = index + 1;
                let content = str_field(todo, "content").unwrap_or_default();
                json!({
                    "id": format!("{native_item_id}:{number}"),
                    "text": first_text(&[content, &format!("Todo {number}")]),
                    "status": match str_field(todo, "status") {
                        Some("completed") => "completed",
                        Some("in_progress") => "running",
                        _ => "pending",
                    },
                })
            })
            .collect();
        let is_completed =
            !todos.is_empty() && steps.iter().all(|step| step["status"] == "completed");
        let status = if is_completed { "completed" } else { "running" };
        let completed_at = is_completed.then_some(&now);
        let native_item_ref = self.provider_ref(&native_item_id, "weak");
        let thread_id = provider_thread_id(state);
        self.events.node(turn_node(
            turn,
            &thread_id,
            json!({
                "id": node_id,
                "kind": "todo_list",
                "status": status,
                "nativeItemRef": native_item_ref,
                "startedAt": turn.started_at,
                "completedAt": completed_at,
            }),
        ));
        self.events.plan(json!({
            "id": plan_id,
            "threadId": turn.thread_id,
            "runId": turn.run_id,
            "nodeId": node_id,
            "status": if is_completed { "completed" } else { "active" },
            "kind": "todo_list",
            "steps": steps,
        }));
        self.events.turn_item(turn_item_row(
            turn,
            &thread_id,
            json!({
                "id": id_allocator::turn_item(&self.driver, &native_item_id),
                "nodeId": node_id,
                "nativeItemRef": native_item_ref,
                "ordinal": item_ordinal(turn, &native_item_id),
                "status": status,
                "title": "Todo list",
                "startedAt": turn.started_at,
                "completedAt": completed_at,
                "updatedAt": now,
                "type": "todo_list",
                "planId": plan_id,
                "steps": steps,
            }),
        ));
    }

    /// `runtimeRequestTurnItem`.
    fn runtime_request_turn_item(
        &self,
        pending: &PendingOpenCodeRequest,
        status: &str,
        completed_at: Option<&str>,
        updated_at: &str,
    ) -> Value {
        let details = match (&pending.question, &pending.permission) {
            (Some(question), _) => json!({
                "title": "User input",
                "type": "user_input_request",
                "requestId": pending.request_id,
                "questions": request_questions(question),
            }),
            (None, permission) => {
                let permission = permission.as_ref().unwrap_or(&Value::Null);
                let name = str_field(permission, "permission").unwrap_or_default();
                let patterns: Vec<&str> = permission["patterns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                json!({
                    "title": name,
                    "type": "approval_request",
                    "requestId": pending.request_id,
                    "requestKind": pending.request_kind,
                    "prompt": if patterns.is_empty() {
                        name.to_owned()
                    } else {
                        patterns.join("\n")
                    },
                })
            }
        };
        let item = json!({
            "id": pending.turn_item_id,
            "nodeId": pending.node_id,
            "nativeItemRef": self.provider_ref(&pending.native_request_id, "strong"),
            "ordinal": item_ordinal(&pending.turn, &pending.native_request_id),
            "status": status,
            "startedAt": pending.created_at,
            "completedAt": completed_at,
            "updatedAt": updated_at,
        });
        turn_item_row(
            &pending.turn,
            &provider_thread_id(&pending.state),
            spread(&item, details),
        )
    }

    fn runtime_request_node(
        &self,
        pending: &PendingOpenCodeRequest,
        status: &str,
        completed_at: Option<&str>,
    ) -> Value {
        turn_node(
            &pending.turn,
            &provider_thread_id(&pending.state),
            json!({
                "id": pending.node_id,
                "parentNodeId": pending.parent_node_id,
                "kind": if pending.question.is_some() {
                    "user_input_request"
                } else {
                    "approval_request"
                },
                "status": status,
                "nativeItemRef": self.provider_ref(&pending.native_request_id, "strong"),
                "runtimeRequestId": pending.request_id,
                "startedAt": pending.created_at,
                "completedAt": completed_at,
            }),
        )
    }

    /// `emitRuntimeRequest`.
    pub fn emit_runtime_request(
        &self,
        owner: OpenCodeRequestOwner,
        native_request_id: &str,
        request: OpenCodeNativeRequest,
    ) {
        let OpenCodeRequestOwner {
            state,
            turn,
            subagent,
        } = owner;
        let now = now_iso();
        let native_session_id = str_field(request.value(), "sessionID")
            .unwrap_or_default()
            .to_owned();
        let request_kind = match &request {
            OpenCodeNativeRequest::Question(_) => "user_input",
            OpenCodeNativeRequest::Permission(permission) => {
                let call_id = str_field(&permission["tool"], "callID");
                let asking_turn = self
                    .thread(&native_session_id)
                    .and_then(|thread| lock(&thread.state).active_turn.clone());
                let tool_name = asking_turn.zip(call_id).and_then(|(turn, call_id)| {
                    lock(&turn.state)
                        .tool_names_by_call_id
                        .get(call_id)
                        .cloned()
                });
                let name = str_field(permission, "permission").unwrap_or_default();
                open_code_permission_request_kind(name, tool_name.as_deref()).as_str()
            }
        };
        let request_id = id_allocator::allocate_runtime_request(
            &self.driver,
            &turn.provider_turn_id,
            native_request_id,
        );
        let parent_node_id = subagent
            .as_ref()
            .map_or(&turn.root_node_id, |subagent| &subagent.node_id)
            .clone();
        let (permission, question) = match request {
            OpenCodeNativeRequest::Permission(value) => (Some(value), None),
            OpenCodeNativeRequest::Question(value) => (None, Some(value)),
        };
        let pending = Arc::new(PendingOpenCodeRequest {
            node_id: id_allocator::approval_node(&request_id),
            turn_item_id: id_allocator::approval_turn_item(&request_id),
            request_id,
            native_request_id: native_request_id.to_owned(),
            native_session_id,
            turn,
            state,
            parent_node_id,
            request_kind: request_kind.to_owned(),
            created_at: now.clone(),
            permission,
            question,
        });
        {
            let mut session = self.state();
            let is_known = session
                .pending_requests
                .iter()
                .any(|known| known.native_request_id == native_request_id);
            if is_known {
                return;
            }
            session.pending_requests.push(Arc::clone(&pending));
        }
        let runtime_request = json!({
            "id": pending.request_id,
            "nodeId": pending.node_id,
            "providerTurnId": pending.turn.provider_turn_id,
            "nativeRequestRef": self.provider_ref(native_request_id, "strong"),
            "kind": request_kind,
            "status": "pending",
            "responseCapability": {
                "type": "live",
                "providerSessionId": self.context.input.provider_session_id,
            },
            "createdAt": now,
            "resolvedAt": null,
        });
        set_by_id(
            &mut lock(&pending.state.state).runtime_requests,
            runtime_request.clone(),
        );
        self.events
            .node(self.runtime_request_node(&pending, "waiting", None));
        self.events
            .turn_item(self.runtime_request_turn_item(&pending, "waiting", None, &now));
        // A response can commit as soon as the actionable request is published.
        self.events
            .runtime_request(&pending.turn.thread_id, runtime_request);
        self.update_provider_session("waiting", None);
    }

    /// `resolveRuntimeRequest`; `status` is `"resolved"` or `"cancelled"`.
    pub fn resolve_runtime_request(&self, native_request_id: &str, status: &str) {
        let (pending, has_other_pending) = {
            let mut session = self.state();
            let position = session
                .pending_requests
                .iter()
                .position(|pending| pending.native_request_id == native_request_id);
            let Some(position) = position else {
                return;
            };
            let pending = session.pending_requests.remove(position);
            let has_other = session
                .pending_requests
                .iter()
                .any(|candidate| candidate.turn.is_root);
            (pending, has_other)
        };
        let now = now_iso();
        let resolved = {
            let mut fields = lock(&pending.state.state);
            let current = fields
                .runtime_requests
                .iter_mut()
                .find(|request| id_of(request) == pending.request_id);
            current.map(|current| {
                *current = spread(current, json!({ "status": status, "resolvedAt": now }));
                current.clone()
            })
        };
        if let Some(resolved) = resolved {
            self.events
                .runtime_request(&pending.turn.thread_id, resolved);
        }
        let row_status = if status == "resolved" {
            "completed"
        } else {
            "cancelled"
        };
        self.events
            .node(self.runtime_request_node(&pending, row_status, Some(&now)));
        self.events.turn_item(self.runtime_request_turn_item(
            &pending,
            row_status,
            Some(&now),
            &now,
        ));
        if !has_other_pending {
            self.update_provider_session("running", None);
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn prefixes_tools_as_opencode_names_them() {
        assert_eq!(tool_name_prefix("my server.v2"), "my_server_v2_");
        assert_eq!(tool_name_prefix("t3-code_1"), "t3-code_1_");
        // One character of two UTF-16 units.
        assert_eq!(tool_name_prefix("a😀"), "a___");
    }

    #[test]
    fn fills_the_blanks_of_a_question() {
        let request = json!({
            "questions": [{
                "header": " ",
                "question": "",
                "custom": false,
                "options": [{ "label": " Yes ", "description": "" }, { "label": "", "description": "" }],
            }],
        });
        let questions = request_questions(&request);
        assert_eq!(questions[0]["header"], "Question 1");
        assert_eq!(questions[0]["question"], "Question 1");
        assert_eq!(questions[0]["allowCustomAnswer"], false);
        assert_eq!(questions[0].get("multiSelect"), None);
        assert_eq!(
            questions[0]["options"],
            json!([
                { "label": "Yes", "description": "Yes" },
                { "label": "Option", "description": "Option" },
            ])
        );
    }
}
