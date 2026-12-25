//! Port of `adapter.ts` lines 1073–1600 (part 4, #2629): background work, goals, the session's
//! status, and the turn items of texts, reports, prompts, todo lists and tools.

use std::collections::HashSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::claude_usage_limit::{goal_json, root_of};
use super::wake::{native_ref, string_field};
use super::{
    ActiveTurn, BlockKind, BlockRef, ImageJob, ImageJobStatus, NativeGoal, NativeTodo,
    NativeTodoStatus, OPENCODE_PROVIDER, OpenBlock, OpenCode2Failure, OpenCode2Session,
    ThreadState, Tool, WorkStatus, decode_goal, native_todo_list, now_iso,
};
use crate::adapter_event::{ProviderAdapterV2Event, ProviderSessionUpdated, ProviderThreadUpdated};
use crate::provider_acp::server_adapter::compact_tool_output::{
    HTML_RENDER_TOOL_NAME, html_render_from_tool_item, html_render_reference_json,
};
use crate::provider_core::server_id_allocator::{allocate, derive};
use crate::provider_opencode::server_adapter::abort_descendants::spread;
use crate::provider_opencode::server_mcp_server_name::t3_mcp_server_name;
use crate::provider_opencode::server_tool_items::{
    SEND_TO_USER_TOOL_NAME, open_code_code_mode_html_renders, open_code_code_mode_sent_messages,
    open_code_command_failed, open_code_tool_turn_item, sent_message_from_tool_item,
    strip_open_code_returned_sent_message,
};
use crate::server_mcp_provider_sessions::PageInput;
use crate::server_notification::{BackgroundWorkReport, background_work_notification};

/// The `result` of `emitTool`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolResult {
    pub output: Option<String>,
    pub native_task_id: Option<String>,
    pub metadata: Option<Value>,
    /// `{ uri, mime }` each.
    pub files: Vec<Value>,
}

/// A nested call whose own item follows the script's.
struct RecoveredItem {
    index: i64,
    id: String,
    tool_name: String,
    input: Value,
    output: Value,
}

struct NestedSentMessage {
    index: i64,
    message_id: String,
    sent_message: String,
}

pub fn ordinal_of(turn: &ActiveTurn, native_id: &str) -> u64 {
    let mut fields = turn.fields();
    if let Some(known) = fields.ordinals.get(native_id) {
        return *known;
    }
    let next = fields.next_ordinal;
    fields.next_ordinal += 1;
    fields.ordinals.insert(native_id.to_owned(), next);
    next
}

fn nested_input(nested: &mut Value) -> (i64, Value) {
    let index = nested["index"].as_i64().unwrap_or_default();
    (index, nested["input"].take())
}

impl OpenCode2Session {
    pub fn owes_work(&self, state: &Arc<ThreadState>) -> bool {
        let runs_shell = self
            .shells()
            .iter()
            .any(|(_, shell)| Arc::ptr_eq(&shell.state, state) && shell.fields().running);
        if runs_shell {
            return true;
        }
        let (owes, is_subagent, calls) = {
            let fields = state.fields();
            let mut jobs = fields.image_jobs.values();
            let owes = jobs.any(|job| job.status == ImageJobStatus::Running)
                || !fields.wakes.is_empty()
                || !fields.reports.is_empty();
            let calls: Vec<_> = fields.calls.values().cloned().collect();
            (owes, fields.subagent.is_some(), calls)
        };
        owes || (is_subagent && self.is_busy(&state.session_id))
            || calls.iter().any(|call| call.fields().background)
    }

    pub fn has_background(&self, thread: &Arc<ThreadState>) -> bool {
        let sessions = self.sessions_of(thread);
        sessions.iter().any(|state| self.owes_work(state))
    }

    pub fn emit_provider_thread(&self, state: &Arc<ThreadState>) {
        let pending = self.has_background(state);
        let (provider_thread, session_scoped) = {
            let mut fields = state.fields();
            fields.published_background_work = Some(pending);
            let scoped = fields.session_scoped_background.then_some(true);
            (fields.provider_thread.clone(), scoped)
        };
        self.emit(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver: OPENCODE_PROVIDER.to_owned(),
                provider_thread,
                pending_background_work: Some(pending),
                session_scoped,
                retained_native_turn_ids: None,
            },
        ));
    }

    /// Changes members of the provider thread and publishes it.
    pub fn patch_provider_thread(&self, state: &Arc<ThreadState>, patch: Value) {
        {
            let mut fields = state.fields();
            fields.provider_thread = spread(&fields.provider_thread, patch);
        }
        self.emit_provider_thread(state);
    }

    pub fn update_goal(&self, state: &Arc<ThreadState>, goal: Option<&NativeGoal>) {
        {
            let mut fields = state.fields();
            fields.goal_revision += 1;
            fields.goal_fresh = true;
            fields.goal_refreshing = false;
        }
        let patch = json!({ "goal": goal_json(goal), "updatedAt": now_iso() });
        self.patch_provider_thread(state, patch);
    }

    /// `readGoal`: whether OpenCode's answer is still the newest.
    pub fn read_goal(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
    ) -> BoxFuture<'static, Result<bool, OpenCode2Failure>> {
        let (session, state) = (Arc::clone(self), Arc::clone(state));
        Box::pin(async move {
            let (revision, directory) = {
                let fields = state.fields();
                (fields.goal_revision, fields.directory.clone())
            };
            let input = json!({ "sessionID": state.session_id });
            let result = session
                .client()
                .rpc_call("opencode.goal", "get", &directory, input)
                .await?;
            let output = result.get("output").ok_or(OpenCode2Failure::Schema)?;
            let goal = decode_goal(output)?;
            let _permit = session.lock.lock().await;
            if state.fields().goal_revision != revision {
                return Ok(false);
            }
            session.update_goal(&state, goal.as_ref());
            Ok(true)
        })
    }

    pub fn set_session_status(&self, status: &str, last_error: Option<&str>) {
        let provider_session = {
            let mut state = self.state();
            // The session is shared by every thread on this instance and is persisted once per
            // attached thread, so a repeat of the same state is not worth a write.
            if state.session["status"] == status
                && state.session["lastError"].as_str() == last_error
            {
                return;
            }
            let patch = json!({
                "status": status,
                "lastError": last_error,
                "updatedAt": now_iso(),
            });
            state.session = spread(&state.session, patch);
            state.session.clone()
        };
        self.emit(ProviderAdapterV2Event::ProviderSessionUpdated(
            ProviderSessionUpdated {
                driver: OPENCODE_PROVIDER.to_owned(),
                provider_session,
            },
        ));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn item_base(
        &self,
        state: &ThreadState,
        turn: &ActiveTurn,
        native_id: &str,
        status: &str,
        started_at: &str,
        completed_at: Option<&str>,
        updated_at: &str,
    ) -> Value {
        json!({
            "id": derive::turn_item_from_provider_item(OPENCODE_PROVIDER, native_id),
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": derive::node_from_provider_item(OPENCODE_PROVIDER, native_id),
            "providerThreadId": state.provider_thread_id(),
            "providerTurnId": turn.provider_turn_id(),
            "nativeItemRef": native_ref(native_id),
            "parentItemId": null,
            "ordinal": ordinal_of(turn, native_id),
            "status": status,
            "title": null,
            "startedAt": started_at,
            "completedAt": completed_at,
            "updatedAt": updated_at,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_node(
        &self,
        state: &ThreadState,
        turn: &ActiveTurn,
        native_id: &str,
        kind: &str,
        status: &str,
        started_at: &str,
        completed_at: Option<&str>,
    ) {
        self.events.node(json!({
            "id": derive::node_from_provider_item(OPENCODE_PROVIDER, native_id),
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "parentNodeId": turn.input.root_node_id,
            "rootNodeId": turn.input.root_node_id,
            "kind": kind,
            "status": status,
            "countsForRun": false,
            "providerThreadId": state.provider_thread_id(),
            "providerTurnId": turn.provider_turn_id(),
            "nativeItemRef": native_ref(native_id),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": started_at,
            "completedAt": completed_at,
        }));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_text(
        &self,
        state: &ThreadState,
        turn: &ActiveTurn,
        block: &BlockRef,
        kind: BlockKind,
        update: impl FnOnce(String) -> String,
        completed: bool,
        phase: Option<&str>,
    ) {
        let native_id = format!(
            "{}:{}:{}",
            block.assistant_message_id,
            kind.as_str(),
            block.ordinal
        );
        let updated_at = now_iso();
        let entry = {
            let mut fields = turn.fields();
            let known = fields.texts.get(&native_id).cloned();
            let mut entry = known.unwrap_or_else(|| OpenBlock {
                block: block.clone(),
                kind,
                started_at: updated_at.clone(),
                text: String::new(),
            });
            entry.text = update(std::mem::take(&mut entry.text));
            if completed {
                fields.texts.remove(&native_id);
            } else {
                fields.texts.insert(native_id.as_str(), entry.clone());
            }
            if completed && kind == BlockKind::Text && !entry.text.is_empty() {
                fields.answer = Some(entry.text.clone());
                fields.closing_text = Some(entry.clone());
            }
            entry
        };
        if entry.text.is_empty() {
            return;
        }
        let started_at = entry.started_at.as_str();
        let status = if completed { "completed" } else { "running" };
        let completed_at = completed.then_some(updated_at.as_str());
        let node_kind = match kind {
            BlockKind::Text => "assistant_message",
            BlockKind::Reasoning => "reasoning",
        };
        self.emit_node(
            state,
            turn,
            &native_id,
            node_kind,
            status,
            started_at,
            completed_at,
        );
        let base = self.item_base(
            state,
            turn,
            &native_id,
            status,
            started_at,
            completed_at,
            &updated_at,
        );
        if kind == BlockKind::Reasoning {
            let members =
                json!({ "type": "reasoning", "text": entry.text, "streaming": !completed });
            self.events.turn_item(spread(&base, members));
            return;
        }
        let message_id = derive::message_from_provider_item(OPENCODE_PROVIDER, &native_id);
        self.events.message(json!({
            "createdBy": "agent",
            "creationSource": "provider",
            "id": message_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": base["nodeId"],
            "role": "assistant",
            "text": entry.text,
            "attachments": [],
            "streaming": !completed,
            "createdAt": started_at,
            "updatedAt": updated_at,
        }));
        let mut members = json!({
            "type": "assistant_message",
            "messageId": message_id,
            "text": entry.text,
            "streaming": !completed,
        });
        if let Some(phase) = phase {
            members["phase"] = json!(phase);
        }
        self.events.turn_item(spread(&base, members));
    }

    /// Background reports delivered into a running turn never reach a wake, so show them here.
    pub fn emit_delivered_report(
        &self,
        state: &ThreadState,
        turn: &ActiveTurn,
        inbox_id: &str,
        report: &BackgroundWorkReport,
    ) {
        // A report can land right after the answer; the reply to it must not fold the answer away.
        let answer = turn.fields().closing_text.clone();
        if let Some(answer) = answer {
            let block = &answer.block;
            let native_id = format!("{}:text:{}", block.assistant_message_id, block.ordinal);
            turn.fields().texts.insert(native_id, answer.clone());
            let phase = Some("final_answer");
            self.emit_text(
                state,
                turn,
                block,
                BlockKind::Text,
                |text| text,
                true,
                phase,
            );
            turn.fields().closing_text = None;
        }
        let now = now_iso();
        let base = self.item_base(state, turn, inbox_id, "completed", &now, Some(&now), &now);
        let members = json!({ "nodeId": turn.input.root_node_id, "type": "notification" });
        let notification = background_work_notification(std::slice::from_ref(report));
        let item = spread(&base, members);
        self.events
            .turn_item(spread(&item, notification.unwrap_or_default()));
    }

    /// T3's own prompts are sent while their turn is active, so only other clients reach here.
    pub fn emit_external_prompt(
        &self,
        state: &ThreadState,
        turn: &ActiveTurn,
        inbox_id: &str,
        text: &str,
    ) {
        let now = now_iso();
        let base = self.item_base(state, turn, inbox_id, "completed", &now, Some(&now), &now);
        // History derives the same ID from the message ID, so a later snapshot does not duplicate it.
        let message_id = derive::message_from_provider_item(OPENCODE_PROVIDER, inbox_id);
        self.events.message(json!({
            "createdBy": "user",
            "creationSource": "provider",
            "id": message_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": turn.input.root_node_id,
            "role": "user",
            "text": text,
            "attachments": [],
            "streaming": false,
            "createdAt": now,
            "updatedAt": now,
        }));
        let members = json!({
            "nodeId": turn.input.root_node_id,
            "createdBy": "user",
            "creationSource": "provider",
            "type": "user_message",
            "messageId": message_id,
            "inputIntent": "turn_start",
            "text": text,
            "attachments": [],
        });
        self.events.turn_item(spread(&base, members));
    }

    fn emit_todo(&self, state: &ThreadState, turn: &ActiveTurn, todos: &[NativeTodo]) {
        let native_id = format!("{}:todo:{}", state.session_id, turn.provider_turn_id());
        let now = now_iso();
        let (plan_id, started_at) = {
            let mut fields = turn.fields();
            let run_id = turn.input.run_id.as_deref();
            let plan_id = fields
                .todo_plan_id
                .get_or_insert_with(|| {
                    allocate::plan(&turn.input.thread_id, run_id, OPENCODE_PROVIDER)
                })
                .clone();
            let started_at = fields.started_at.entry(native_id.clone());
            (plan_id, started_at.or_insert_with(|| now.clone()).clone())
        };
        let mut steps = Vec::new();
        for (index, todo) in (1..).zip(todos) {
            let status = match todo.status {
                NativeTodoStatus::Cancelled => continue,
                NativeTodoStatus::Completed => "completed",
                NativeTodoStatus::InProgress => "running",
                NativeTodoStatus::Pending => "pending",
            };
            let text = match js_trim(&todo.content) {
                "" => format!("Todo {index}"),
                content => content.to_owned(),
            };
            let id = format!("{native_id}:{index}");
            steps.push(json!({ "id": id, "text": text, "status": status }));
        }
        let completed = steps.iter().all(|step| step["status"] == "completed");
        let base = self.item_base(
            state,
            turn,
            &native_id,
            "completed",
            &started_at,
            Some(&now),
            &now,
        );
        self.emit_node(
            state,
            turn,
            &native_id,
            "todo_list",
            "completed",
            &started_at,
            Some(&now),
        );
        self.events.plan(json!({
            "id": plan_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": base["nodeId"],
            "kind": "todo_list",
            "status": if completed { "completed" } else { "active" },
            "steps": steps,
        }));
        let members = json!({
            "type": "todo_list",
            "title": "Todo list",
            "planId": plan_id,
            "steps": steps,
        });
        self.events.turn_item(spread(&base, members));
    }

    /// Keeps the image job a finished launch names. `None` when that job already ended.
    fn track_image_job(
        &self,
        state: &ThreadState,
        turn: &Arc<ActiveTurn>,
        tool_id: &str,
        tool: &Tool,
        metadata: Option<&Value>,
    ) -> Option<WorkStatus> {
        let field = |key: &str| string_field(metadata, key).map(str::to_owned);
        let (Some(job_id), Some(path), Some(model)) =
            (field("jobID"), field("path"), field("model"))
        else {
            return Some(WorkStatus::Completed);
        };
        let mut fields = state.fields();
        match fields.image_jobs.get(&job_id) {
            // Tool success acknowledges launch, not the background image's outcome.
            Some(job) if job.status != ImageJobStatus::Running => return None,
            Some(_) => {}
            None => fields.image_jobs.insert(
                job_id,
                ImageJob {
                    turn: Arc::clone(turn),
                    tool_id: tool_id.to_owned(),
                    tool: tool.clone(),
                    previewed: false,
                    path,
                    model,
                    status: ImageJobStatus::Running,
                },
            ),
        }
        Some(WorkStatus::Running)
    }

    /// The messages a script sent with nested `send_to_user` calls.
    fn nested_sent_messages(
        &self,
        turn: &ActiveTurn,
        native_id: &str,
        owner_thread_id: &str,
        server_name: &str,
        metadata: Option<&Value>,
    ) -> Vec<NestedSentMessage> {
        let mut nested = Vec::new();
        for mut call in open_code_code_mode_sent_messages(metadata, server_name) {
            let (index, input) = nested_input(&mut call);
            let message_id = format!("{native_id}:{SEND_TO_USER_TOOL_NAME}:{index}");
            let taken = turn.fields().taken_sent_messages.get(&message_id).cloned();
            let sent_message = taken.unwrap_or_else(|| {
                let recovered = self.mcp_sessions.take_tool_result(
                    owner_thread_id,
                    SEND_TO_USER_TOOL_NAME,
                    &input,
                    None,
                );
                let name = Some(SEND_TO_USER_TOOL_NAME);
                let sent_message = sent_message_from_tool_item(name, recovered.as_ref());
                let mut fields = turn.fields();
                fields
                    .taken_sent_messages
                    .insert(message_id.clone(), sent_message.clone());
                sent_message
            });
            if let Some(sent_message) = sent_message {
                nested.push(NestedSentMessage {
                    index,
                    message_id,
                    sent_message,
                });
            }
        }
        nested
    }

    /// The pages a script rendered with nested `html_render` calls and did not return.
    fn nested_pages(
        &self,
        turn: &ActiveTurn,
        native_id: &str,
        owner_thread_id: &str,
        server_name: &str,
        metadata: Option<&Value>,
        turn_item: &Value,
    ) -> Vec<RecoveredItem> {
        // A script that returns the reference already renders through its own item.
        let returned = (turn_item["type"] == "dynamic_tool")
            .then(|| {
                let name = turn_item["toolName"].as_str();
                html_render_from_tool_item(name, turn_item.get("output"))
            })
            .flatten();
        let mut items = Vec::new();
        for mut call in open_code_code_mode_html_renders(metadata, server_name) {
            let (index, input) = nested_input(&mut call);
            let id = format!("{native_id}:{HTML_RENDER_TOOL_NAME}:{index}");
            if !turn.fields().taken_pages.insert(id.clone()) {
                continue;
            }
            let field = |key: &str| input.get(key).cloned();
            let input = PageInput {
                html: field("html"),
                path: field("path"),
                title: field("title"),
                height: field("height"),
            };
            let taken = self
                .mcp_sessions
                .take_html_render(owner_thread_id, &input, None);
            let Some(page) = taken else { continue };
            let is_returned = returned
                .as_ref()
                .is_some_and(|returned| returned.attachment_id == page.attachment_id);
            if is_returned {
                continue;
            }
            let page = html_render_reference_json(&page);
            items.push(RecoveredItem {
                index,
                id,
                tool_name: format!("t3-code.{HTML_RENDER_TOOL_NAME}"),
                input: json!({ "title": page["title"], "height": page["height"] }),
                output: json!({ "htmlRender": page }),
            });
        }
        items
    }

    pub fn emit_tool(
        &self,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        id: &str,
        status: WorkStatus,
        result: Option<&ToolResult>,
    ) {
        let Some(tool) = turn.fields().tools.get(id).cloned() else {
            return;
        };
        let metadata = result.and_then(|result| result.metadata.as_ref());
        let mut status = status;
        if tool.name == "todowrite" {
            if status == WorkStatus::Running {
                return;
            }
            if status == WorkStatus::Completed
                && let Some(todos) = native_todo_list(metadata)
            {
                self.emit_todo(state, turn, &todos);
                return;
            }
        }
        if tool.name == "experimental_image_generate" && status == WorkStatus::Completed {
            match self.track_image_job(state, turn, id, &tool, metadata) {
                None => return,
                Some(WorkStatus::Running) => {
                    status = WorkStatus::Running;
                    self.sync_roster_ancestors(state);
                }
                Some(_) => {}
            }
        }
        let updated_at = now_iso();
        let started_at = turn.fields().started_at.get(id).cloned();
        let started_at = started_at.unwrap_or_else(|| updated_at.clone());
        let completed_at = (status != WorkStatus::Running).then_some(updated_at.as_str());
        let native_id = format!("{}{id}", turn.scope);
        let settled =
            if status == WorkStatus::Completed && open_code_command_failed(&tool.name, metadata) {
                WorkStatus::Failed
            } else {
                status
            };
        self.emit_node(
            state,
            turn,
            &native_id,
            "tool_call",
            settled.as_str(),
            &started_at,
            completed_at,
        );
        let owner_thread_id = root_of(state)
            .app_thread_id()
            .unwrap_or_else(|| turn.input.thread_id.clone());
        let server_name =
            (status != WorkStatus::Running).then(|| t3_mcp_server_name(&owner_thread_id));
        let sent_messages = server_name.as_ref().map_or_else(Vec::new, |server_name| {
            self.nested_sent_messages(turn, &native_id, &owner_thread_id, server_name, metadata)
        });
        let seen: HashSet<String> = sent_messages
            .iter()
            .map(|nested| nested.sent_message.clone())
            .collect();
        let mut base = self.item_base(
            state,
            turn,
            &native_id,
            settled.as_str(),
            &started_at,
            completed_at,
            &updated_at,
        );
        let native_task_id = result.and_then(|result| result.native_task_id.as_deref());
        if let Some(task_id) = native_task_id {
            base["nativeItemRef"] = native_ref(task_id);
        }
        // Strip only a duplicate returned sentMessage so images and other fields stay on the
        // wrapper while nested send_to_user calls emit in their original call order.
        let output = result.and_then(|result| result.output.as_deref());
        let output = strip_open_code_returned_sent_message(&tool.name, output, &seen);
        let mut call = json!({
            "name": tool.name,
            "input": tool.input,
            "files": result.map_or(&[][..], |result| &result.files),
        });
        if let Some(output) = output {
            call["output"] = json!(output);
        }
        if (status == WorkStatus::Completed || native_task_id.is_some())
            && let Some(metadata) = metadata
        {
            call["completedMetadata"] = metadata.clone();
        }
        let base = base.as_object().cloned().unwrap_or_default();
        let turn_item = open_code_tool_turn_item(&base, &call);
        self.events.turn_item(turn_item.clone());
        let Some(server_name) = server_name else {
            return;
        };
        let mut recovered: Vec<RecoveredItem> = sent_messages
            .into_iter()
            .map(|nested| RecoveredItem {
                index: nested.index,
                id: nested.message_id,
                tool_name: format!("t3-code.{SEND_TO_USER_TOOL_NAME}"),
                input: json!({ "message": nested.sent_message }),
                output: json!({ "sentMessage": nested.sent_message }),
            })
            .collect();
        recovered.extend(self.nested_pages(
            turn,
            &native_id,
            &owner_thread_id,
            &server_name,
            metadata,
            &turn_item,
        ));
        recovered.sort_by_key(|item| item.index);
        for item in recovered {
            let completed_at = Some(updated_at.as_str());
            self.emit_node(
                state,
                turn,
                &item.id,
                "tool_call",
                "completed",
                &started_at,
                completed_at,
            );
            let base = self.item_base(
                state,
                turn,
                &item.id,
                "completed",
                &started_at,
                completed_at,
                &updated_at,
            );
            let members = json!({
                "type": "dynamic_tool",
                "toolName": item.tool_name,
                "input": item.input,
                "output": item.output,
            });
            self.events.turn_item(spread(&base, members));
        }
    }
}
