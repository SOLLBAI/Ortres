//! Members of a workflow, projected as child threads of its coordinator
//! (`projectClaudeWorkflowMembers`, `projectSubagentTranscriptLine`,
//! `applyWorkflowProgressWithoutTurn` and the transcript flush waits in `ClaudeAdapterV2.ts`).
//!
//! Members appear only as progress snapshots and in their transcript files, never as SDK frames.
//! They can finish after the turn that launched them, so their state outlives it.
//!
//! The runtime does not suspend, so the caller waits out a transcript flush before it hands the
//! frame over: it asks [`ClaudeSessionRuntime::flush_wait_ms`] (or the drain and exit variants)
//! and brackets the frame with [`ClaudeSessionRuntime::set_frame_time`], which keeps the frame's
//! own arrival time on what it emits.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::subagents::{ActiveSubagent, SubagentMessage, make_subagent_child_thread};
use super::{
    CLAUDE_PROVIDER, ClaudeSessionHost, ClaudeSessionRuntime, ToolCall, build_tool_call_artifacts,
    derive_id, iso, js_trim, native_ref, str_field, tool_result_status,
};
use crate::adapter_event::{
    AppThreadCreated, NodeUpdated, ProviderAdapterV2Event, SubagentUpdated,
};
use crate::claude_message_text::text_from_claude_content;
use crate::claude_result::{ClaudeTerminalStatus, terminal_status_from_result};
use crate::claude_subagent_text::claude_tool_result_settles_subagent;
use crate::claude_tool_input::{ClaudeNativeToolInput, classify_claude_native_tool};
use crate::claude_tool_result::{
    ClaudeNativeToolOutput, claude_tool_non_execution_kind,
    claude_tool_result_entries_from_message, claude_tool_use_blocks_from_assistant_message,
    is_claude_tool_result_error, tool_name_from_claude_tool_result,
};
use crate::claude_workflow::{
    CLAUDE_WORKFLOW_TASK_TYPE, SubagentWorkflow, WorkflowAgent, WorkflowAgentState,
    has_claude_workflow_snapshot, merge_claude_workflow_progress,
};
use crate::tool_activity_types::McpToolPresentation;

/// `WORKFLOW_MEMBER_TRANSCRIPT_FLUSH_MS`: how long after it settles a member's transcript can
/// still miss its last lines.
const TRANSCRIPT_FLUSH_MS: i64 = 500;

/// How far a member's transcript was read (`WorkflowAgentTranscriptCursor`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeTranscriptCursor {
    pub offset: u64,
    /// The file the offset belongs to, as device and inode.
    pub file: Option<(u64, u64)>,
}

/// `WorkflowAgentMetadata`: what a transcript says about its latest response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeTranscriptMetadata {
    pub effort: Option<String>,
    pub speed: Option<String>,
    pub message_id: Option<String>,
}

/// The complete lines written since a cursor.
#[derive(Debug, Clone, Default)]
pub struct ClaudeTranscriptRead {
    pub lines: Vec<Value>,
    pub cursor: ClaudeTranscriptCursor,
    /// Whether the read stopped at its cap.
    pub truncated: bool,
    /// The metadata given to the read, merged with these lines.
    pub metadata: ClaudeTranscriptMetadata,
}

/// The state kept per member to emit each transition once (`workflowMemberStates`).
#[derive(Debug, Clone)]
pub(super) struct WorkflowMember {
    status: &'static str,
    attempt: u64,
    transcript_read_attempts: u32,
    final_transcript_read: bool,
    agent_id: Option<String>,
    cursor: ClaudeTranscriptCursor,
    metadata: ClaudeTranscriptMetadata,
    next_item_ordinal: u64,
    tool_calls: Vec<ToolCall>,
    text_shown: bool,
    turn_ended: bool,
    result_shown: bool,
    result: Option<String>,
    label: String,
    prompt: String,
    model: String,
    created_at: i64,
    started_at: Option<i64>,
    completed_at: Option<i64>,
}

pub(super) type WorkflowMembers = HashMap<String, WorkflowMember>;

/// The child thread a member's transcript is projected into (`ClaudeSubagentProjectionTarget`).
struct ProjectionTarget<'a> {
    child_thread_id: &'a str,
    child_root_node_id: &'a str,
    next_ordinal: &'a mut u64,
    tool_calls: &'a mut Vec<ToolCall>,
    stop_requested_at: Option<i64>,
}

impl ProjectionTarget<'_> {
    fn next_ordinal(&mut self) -> u64 {
        *self.next_ordinal += 1;
        *self.next_ordinal
    }
}

/// Everything a transcript gained since its cursor.
struct DrainedTranscript {
    lines: Vec<Value>,
    cursor: ClaudeTranscriptCursor,
    metadata: ClaudeTranscriptMetadata,
    /// Whether any read succeeded.
    read: bool,
    /// Whether the end of the file was reached.
    drained: bool,
}

/// Claude writes blocks separately with `stop_reason` null until the last. A missing
/// `stop_reason` keeps the turn open; text before a tool call is not the reply.
fn is_transcript_turn_end(entry: &Value) -> bool {
    str_field(entry, "type") == Some("assistant")
        && entry
            .pointer("/message/stop_reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| reason != "tool_use")
}

fn is_transcript_conversation_line(entry: &Value) -> bool {
    let content = entry.pointer("/message/content");
    str_field(entry, "uuid").is_some()
        && match str_field(entry, "type") {
            Some("assistant") => content.is_some_and(Value::is_array),
            Some("user") => {
                content.is_some_and(|content| content.is_array() || content.is_string())
            }
            _ => false,
        }
}

fn epoch_ms(value: Option<u64>) -> Option<i64> {
    value.and_then(|ms| i64::try_from(ms).ok())
}

fn is_settled(status: &str) -> bool {
    status != "pending" && status != "running"
}

/// A member's status: members still open when their coordinator settled end with it.
fn member_status(
    member: &WorkflowAgent,
    coordinator_status: &'static str,
    stop_requested: bool,
    previous: Option<&WorkflowMember>,
) -> &'static str {
    match member.state {
        WorkflowAgentState::Queued | WorkflowAgentState::Running
            if coordinator_status != "running" =>
        {
            coordinator_status
        }
        WorkflowAgentState::Queued => "pending",
        WorkflowAgentState::Running => "running",
        WorkflowAgentState::Completed => "completed",
        // Claude reports a stopped workflow's members as failed. `lastProgressAt` is the last
        // tick, often before the stop of a blocked tool, so the request itself is the evidence.
        WorkflowAgentState::Failed
            if stop_requested && previous.is_none_or(|known| known.status != "failed") =>
        {
            "cancelled"
        }
        WorkflowAgentState::Failed => "failed",
    }
}

fn status_name(status: &str) -> &'static str {
    match status {
        "running" => "running",
        "completed" => "completed",
        "cancelled" => "cancelled",
        "interrupted" => "interrupted",
        _ => "failed",
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// Reads a transcript to its end. A line longer than the read's cap cannot advance, so the
    /// loop stops there.
    fn drain_transcript(
        &mut self,
        transcript_dir: &str,
        agent_id: &str,
        cursor: ClaudeTranscriptCursor,
        metadata: ClaudeTranscriptMetadata,
    ) -> DrainedTranscript {
        let mut drained = DrainedTranscript {
            lines: Vec::new(),
            cursor,
            metadata,
            read: false,
            drained: false,
        };
        while !drained.drained {
            let Some(read) = self.host.read_workflow_transcript(
                transcript_dir,
                agent_id,
                &drained.cursor,
                &drained.metadata,
            ) else {
                break;
            };
            drained.read = true;
            drained.drained = !read.truncated || read.cursor.offset == drained.cursor.offset;
            drained.cursor = read.cursor;
            drained.metadata = read.metadata;
            drained.lines.extend(read.lines);
        }
        drained
    }

    /// `projectClaudeWorkflowMembers`.
    pub(super) fn project_workflow_members(&mut self, task_id: &str) {
        let Some(coordinator) = self.subagents.get(task_id).cloned() else {
            return;
        };
        let (Some(parent_thread), Some(workflow)) =
            (&coordinator.child_thread, &coordinator.workflow)
        else {
            return;
        };
        let now = self.now();
        let transcript_dir = workflow
            .run_handles
            .as_ref()
            .and_then(|handles| handles.transcript_dir.clone());
        let mut agents = workflow.agents.clone();
        for member in &mut agents {
            if let Some(metadata) = self.project_workflow_member(
                &coordinator,
                parent_thread,
                task_id,
                member,
                transcript_dir.as_deref(),
                now,
            ) && (metadata.effort != member.effort || metadata.speed != member.speed)
            {
                member.effort = metadata.effort;
                member.speed = metadata.speed;
            }
        }
        if agents == workflow.agents {
            return;
        }
        let workflow = SubagentWorkflow {
            agents,
            ..workflow.clone()
        };
        let Some(registered) = self.subagents.get_mut(task_id) else {
            return;
        };
        registered.task.insert(
            "workflow".to_owned(),
            serde_json::to_value(&workflow).unwrap_or(Value::Null),
        );
        registered.workflow = Some(workflow);
        let subagent = Value::Object(registered.task.clone());
        self.emit_subagent(subagent);
    }

    fn emit_subagent(&mut self, subagent: Value) {
        self.events
            .push(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
                driver: CLAUDE_PROVIDER.to_owned(),
                subagent,
            }));
    }

    /// Projects one member. Returns what its transcript says about its model settings, when the
    /// transcript was read.
    fn project_workflow_member(
        &mut self,
        coordinator: &ActiveSubagent,
        parent_thread: &Value,
        task_id: &str,
        member: &WorkflowAgent,
        transcript_dir: Option<&str>,
        now: i64,
    ) -> Option<ClaudeTranscriptMetadata> {
        let coordinator_status = status_name(coordinator.status());
        let member_key = format!("{}:agent:{}", coordinator.child_thread_id, member.index);
        let previous = self.subagents.workflow_members.get(&member_key).cloned();
        let stop_requested_at = self.subagents.workflow_stop_requested_at(task_id);
        let status = member_status(
            member,
            coordinator_status,
            stop_requested_at.is_some(),
            previous.as_ref(),
        );
        let settled = is_settled(status);
        let prompt = member
            .prompt
            .clone()
            .unwrap_or_else(|| member.label.clone());
        let model = member.model.clone().unwrap_or_else(|| {
            parent_thread
                .pointer("/modelSelection/model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        });
        let attempt = member
            .attempt
            .or(previous.as_ref().map(|known| known.attempt))
            .unwrap_or(1);
        let restarted = previous
            .as_ref()
            .is_some_and(|known| attempt > known.attempt);
        let continued = previous.as_ref().filter(|_| !restarted);
        let created_at = previous.as_ref().map_or(now, |known| known.created_at);
        let started_at = if status == "pending" {
            None
        } else {
            epoch_ms(member.started_at)
                .or_else(|| continued.and_then(|known| known.started_at))
                .or_else(|| (status == "running").then_some(now))
        };
        let completed_at = settled.then(|| {
            epoch_ms(member.completed_at)
                .or_else(|| continued.and_then(|known| known.completed_at))
                .unwrap_or(now)
        });
        let changed = continued.is_none_or(|known| {
            known.status != status
                || known.started_at != started_at
                || known.completed_at != completed_at
                || known.result != member.result
                || known.label != member.label
                || known.prompt != prompt
                || known.model != model
        });
        let transcript = transcript_dir.zip(member.agent_id.as_deref());
        let read_settled = settled
            && transcript.is_some()
            && if coordinator_status == "running" {
                continued.map_or(0, |known| known.transcript_read_attempts) < 3
            } else {
                continued.is_none_or(|known| !known.final_transcript_read)
            };
        let read_live = status == "running" && transcript.is_some();
        if !changed && !read_settled && !read_live {
            return None;
        }

        let node_id = derive_id(&[
            "node",
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            &member_key,
        ]);
        let child_root_node_id = derive_id(&[
            "node",
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            &format!("{member_key}:thread-root"),
        ]);
        let child_thread_id = member.child_thread_id.as_deref()?;
        let instance_id = parent_thread
            .get("providerInstanceId")
            .cloned()
            .unwrap_or(Value::Null);

        if previous
            .as_ref()
            .is_none_or(|known| known.label != member.label || known.model != model)
        {
            let app_thread = make_subagent_child_thread(
                parent_thread,
                child_thread_id,
                &node_id,
                &json!({ "instanceId": instance_id, "model": model }),
                &member.label,
                &iso(created_at),
            );
            self.events
                .push(ProviderAdapterV2Event::AppThreadCreated(AppThreadCreated {
                    driver: CLAUDE_PROVIDER.to_owned(),
                    app_thread,
                    create_only: None,
                }));
        }
        if previous.as_ref().is_none_or(|known| known.prompt != prompt) {
            self.emit_subagent_message(
                &SubagentMessage {
                    native_item_id: &format!("{member_key}:prompt"),
                    thread_id: child_thread_id,
                    sender_thread_id: None,
                    root_node_id: &child_root_node_id,
                    role: "user",
                    text: &prompt,
                    workflow_script: None,
                    ordinal: 100,
                },
                &iso(now),
            );
        }
        if changed {
            let parent_id = parent_thread.get("id").cloned().unwrap_or(Value::Null);
            let native_task_ref = native_ref(&member_key, "strong");
            let started_at = json!(started_at.map(iso));
            let completed_at = json!(completed_at.map(iso));
            for (id, thread_id, parent_node_id, root_node_id, kind) in [
                (
                    &node_id,
                    parent_id.clone(),
                    json!(coordinator.child_root_node_id),
                    &coordinator.child_root_node_id,
                    "subagent",
                ),
                (
                    &child_root_node_id,
                    json!(child_thread_id),
                    Value::Null,
                    &child_root_node_id,
                    "root_turn",
                ),
            ] {
                let node = json!({
                    "id": id,
                    "threadId": thread_id,
                    "runId": null,
                    "parentNodeId": parent_node_id,
                    "rootNodeId": root_node_id,
                    "kind": kind,
                    "status": status,
                    "countsForRun": false,
                    "providerThreadId": null,
                    "providerTurnId": null,
                    "nativeItemRef": native_task_ref,
                    "runtimeRequestId": null,
                    "checkpointScopeId": null,
                    "startedAt": started_at,
                    "completedAt": completed_at,
                });
                self.events
                    .push(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
                        driver: CLAUDE_PROVIDER.to_owned(),
                        node,
                    }));
            }
            self.emit_subagent(json!({
                "id": node_id,
                "threadId": parent_id,
                "runId": null,
                "parentNodeId": coordinator.child_root_node_id,
                "origin": "provider_native",
                "createdBy": "agent",
                "driver": CLAUDE_PROVIDER,
                "providerInstanceId": instance_id,
                "providerThreadId": null,
                "childThreadId": child_thread_id,
                "nativeTaskRef": native_task_ref,
                "prompt": prompt,
                "title": member.label,
                "model": model,
                "status": status,
                "result": member.result,
                "startedAt": started_at,
                "completedAt": completed_at,
                "updatedAt": iso(now),
            }));
        }

        let mut tool_calls = previous
            .as_ref()
            .map(|known| known.tool_calls.clone())
            .unwrap_or_default();
        if restarted {
            self.end_member_tool_calls(&mut tool_calls, now);
        }
        // Retries can rewrite transcripts past the cursor; rereading from zero repeats only
        // items already shown.
        let resumed_read = continued.filter(|known| known.agent_id == member.agent_id);
        let mut cursor = resumed_read
            .map(|known| known.cursor.clone())
            .unwrap_or_default();
        let mut metadata = resumed_read
            .map(|known| known.metadata.clone())
            .unwrap_or_default();
        let mut next_item_ordinal = previous
            .as_ref()
            .map_or(100, |known| known.next_item_ordinal);
        let mut text_shown = continued.is_some_and(|known| known.text_shown);
        let mut result_shown = continued.is_some_and(|known| known.result_shown);
        let mut turn_ended = continued.is_some_and(|known| known.turn_ended);
        let mut transcript_read = false;
        let mut transcript_drained = true;
        let mut last_read_at = now;
        if let Some((transcript_dir, agent_id)) = transcript.filter(|_| read_settled || read_live) {
            last_read_at = self.host.now_ms();
            let read = self.drain_transcript(transcript_dir, agent_id, cursor, metadata);
            let mut target = ProjectionTarget {
                child_thread_id,
                child_root_node_id: &child_root_node_id,
                next_ordinal: &mut next_item_ordinal,
                tool_calls: &mut tool_calls,
                stop_requested_at,
            };
            for line in &read.lines {
                if self.project_transcript_line(&mut target, line) {
                    text_shown = true;
                }
                turn_ended = is_transcript_turn_end(line);
            }
            transcript_read = read.read;
            transcript_drained = read.drained;
            cursor = read.cursor;
            metadata = read.metadata;
        }
        if settled {
            // Open calls receive no results after their member settles.
            self.end_member_tool_calls(&mut tool_calls, now);
            let flushed = completed_at
                .is_none_or(|completed_at| last_read_at - completed_at >= TRANSCRIPT_FLUSH_MS);
            if !text_shown
                && !result_shown
                && (!transcript_read || flushed)
                && let Some(result) = &member.result
            {
                next_item_ordinal += 1;
                self.emit_subagent_message(
                    &SubagentMessage {
                        native_item_id: &format!("{member_key}:result:{attempt}"),
                        thread_id: child_thread_id,
                        sender_thread_id: None,
                        root_node_id: &child_root_node_id,
                        role: "assistant",
                        text: &format!("Partial answer from workflow progress:\n\n{result}"),
                        workflow_script: None,
                        ordinal: next_item_ordinal,
                    },
                    &iso(now),
                );
                result_shown = true;
            }
        }
        let state = WorkflowMember {
            status,
            attempt,
            transcript_read_attempts: continued.map_or(0, |known| known.transcript_read_attempts)
                + u32::from(read_settled),
            final_transcript_read: continued.is_some_and(|known| known.final_transcript_read)
                || (read_settled
                    && transcript_read
                    && transcript_drained
                    && text_shown
                    && coordinator_status != "running"),
            agent_id: member.agent_id.clone(),
            cursor,
            metadata: metadata.clone(),
            next_item_ordinal,
            tool_calls,
            text_shown,
            turn_ended,
            result_shown,
            result: member.result.clone(),
            label: member.label.clone(),
            prompt,
            model,
            created_at,
            started_at,
            completed_at,
        };
        self.subagents.workflow_members.insert(member_key, state);
        transcript_read.then_some(metadata)
    }

    fn end_member_tool_calls(&mut self, tool_calls: &mut Vec<ToolCall>, completed_at: i64) {
        for call in std::mem::take(tool_calls) {
            let (node, item) = build_tool_call_artifacts(
                None,
                &call,
                &ClaudeNativeToolOutput::None,
                "interrupted",
                completed_at,
                None,
            );
            self.emit_node(node);
            self.emit_turn_item(item);
        }
    }

    fn start_member_tool_call(
        &mut self,
        target: &mut ProjectionTarget<'_>,
        native_item_id: &str,
        tool_name: &str,
        input: ClaudeNativeToolInput,
        presentation: Option<McpToolPresentation>,
        started_at: i64,
    ) -> ToolCall {
        let call = ToolCall {
            native_item_id: native_item_id.to_owned(),
            tool_name: tool_name.to_owned(),
            thread_id: target.child_thread_id.to_owned(),
            run_id: None,
            root_node_id: target.child_root_node_id.to_owned(),
            classification: classify_claude_native_tool(tool_name),
            input,
            ordinal: target.next_ordinal(),
            started_at,
            presentation,
        };
        let (node, item) = build_tool_call_artifacts(
            None,
            &call,
            &ClaudeNativeToolOutput::None,
            "running",
            started_at,
            None,
        );
        self.emit_node(node);
        self.emit_turn_item(item);
        target.tool_calls.push(call.clone());
        call
    }

    /// `projectSubagentTranscriptLine`. Returns whether the line showed text of the member.
    fn project_transcript_line(&mut self, target: &mut ProjectionTarget<'_>, line: &Value) -> bool {
        if !is_transcript_conversation_line(line) {
            return false;
        }
        let at = str_field(line, "timestamp")
            .and_then(ortres_shared::date_parse::date_parse)
            .unwrap_or_else(|| self.now());
        let presentations = self.tool_presentations(line);
        for tool_use in claude_tool_use_blocks_from_assistant_message(line) {
            let id = str_field(&tool_use, "id").unwrap_or_default();
            if target
                .tool_calls
                .iter()
                .any(|call| call.native_item_id == id)
            {
                continue;
            }
            let name = str_field(&tool_use, "name").unwrap_or_default();
            let input =
                ClaudeNativeToolInput::from_value(tool_use.get("input").unwrap_or(&Value::Null));
            let presentation = presentations
                .get(id)
                .cloned()
                .unwrap_or_else(|| self.named_tool_presentation(name));
            self.start_member_tool_call(target, id, name, input, Some(presentation), at);
        }
        for entry in claude_tool_result_entries_from_message(line) {
            let id = str_field(&entry.tool_result, "tool_use_id").unwrap_or_default();
            let started = target
                .tool_calls
                .iter()
                .position(|call| call.native_item_id == id);
            let call = match started {
                Some(index) => target.tool_calls.remove(index),
                None => {
                    let call = self.start_member_tool_call(
                        target,
                        id,
                        tool_name_from_claude_tool_result(&entry.tool_result),
                        ClaudeNativeToolInput::Record(serde_json::Map::new()),
                        None,
                        at,
                    );
                    target.tool_calls.pop();
                    call
                }
            };
            let non_execution = claude_tool_non_execution_kind(line, id);
            // A denial written before Stop (a declined approval) is not the Stop's.
            let stopped = line.get("toolDenialKind").is_some()
                && target
                    .stop_requested_at
                    .is_some_and(|requested_at| at >= requested_at);
            let (node, item) = build_tool_call_artifacts(
                None,
                &call,
                &entry.output,
                tool_result_status(
                    non_execution.as_deref(),
                    is_claude_tool_result_error(&entry.tool_result),
                    stopped,
                ),
                at,
                non_execution.as_deref(),
            );
            self.emit_node(node);
            self.emit_turn_item(item);
        }
        if str_field(line, "type") != Some("assistant") {
            return false;
        }
        let uuid = str_field(line, "uuid").unwrap_or_default();
        let content = line
            .pointer("/message/content")
            .cloned()
            .unwrap_or(Value::Null);
        let thinking = content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| str_field(block, "type") == Some("thinking"))
            .filter_map(|block| str_field(block, "thinking"))
            .filter(|text| !js_trim(text).is_empty());
        for (index, text) in thinking.enumerate() {
            let ordinal = target.next_ordinal();
            self.emit_subagent_reasoning(
                target.child_thread_id,
                target.child_root_node_id,
                &format!("{uuid}:thinking:{index}"),
                text,
                ordinal,
                &iso(at),
            );
        }
        let text = text_from_claude_content(&content);
        if text.is_empty() {
            return false;
        }
        let ordinal = target.next_ordinal();
        self.emit_subagent_message(
            &SubagentMessage {
                native_item_id: uuid,
                thread_id: target.child_thread_id,
                sender_thread_id: None,
                root_node_id: target.child_root_node_id,
                role: "assistant",
                text: &text,
                workflow_script: None,
                ordinal,
            },
            &iso(at),
        );
        true
    }

    /// `applyWorkflowProgressWithoutTurn`.
    pub(super) fn apply_workflow_progress_without_turn(&mut self, message: &Value) {
        if str_field(message, "type") != Some("system")
            || str_field(message, "subtype") != Some("task_progress")
            || !has_claude_workflow_snapshot(message)
        {
            return;
        }
        let task_id = str_field(message, "task_id").unwrap_or_default();
        let Some(mut coordinator) = self
            .subagents
            .get(task_id)
            .filter(|subagent| subagent.workflow.is_some() && subagent.status() == "running")
            .cloned()
        else {
            return;
        };
        let Some(workflow) =
            merge_claude_workflow_progress(coordinator.workflow.as_ref(), None, None, message)
        else {
            return;
        };
        let workflow = super::subagents::with_workflow_member_thread_ids(
            workflow,
            &coordinator.child_thread_id,
        );
        let now = self.now();
        if let Some(progress) = str_field(message, "description")
            .map(js_trim)
            .filter(|progress| !progress.is_empty())
        {
            coordinator
                .task
                .insert("progress".to_owned(), json!(progress));
        }
        coordinator.task.insert(
            "workflow".to_owned(),
            serde_json::to_value(&workflow).unwrap_or(Value::Null),
        );
        coordinator
            .task
            .insert("updatedAt".to_owned(), json!(iso(now)));
        coordinator.workflow = Some(workflow);
        let task = Value::Object(coordinator.task.clone());
        self.subagents.set(task_id, coordinator);
        self.emit_subagent(task);
        self.project_workflow_members(task_id);
    }

    // -----------------------------------------------------------------------------------------
    // Flush waits
    // -----------------------------------------------------------------------------------------

    /// What `now` is while the frames handled next are applied: the time they arrived at, when the
    /// caller waited since. `None` uses the clock again.
    pub fn set_frame_time(&mut self, arrived_at: Option<i64>) {
        self.frame_time = arrived_at;
    }

    /// How long to wait before `message` is handled, so the transcripts of the subagents it ends
    /// can be flushed.
    pub fn flush_wait_ms(&mut self, message: &Value) -> u64 {
        match str_field(message, "type") {
            Some("system") if str_field(message, "subtype") == Some("task_notification") => {
                self.outcome_flush_wait_ms(message)
            }
            Some("result") => {
                let Some(context) = &self.active else {
                    return 0;
                };
                if terminal_status_from_result(message, None) == ClaudeTerminalStatus::Completed
                    && !self.interrupted_turns.contains(&context.provider_turn_id)
                {
                    return 0;
                }
                let run_id = context.run_id.clone();
                self.workflows_flush_wait_ms(Some(&run_id))
            }
            Some("user") => {
                let settled: Vec<String> = claude_tool_result_entries_from_message(message)
                    .iter()
                    .filter(|entry| {
                        claude_tool_result_settles_subagent(&entry.tool_result, &entry.output)
                            && !is_claude_tool_result_error(&entry.tool_result)
                    })
                    .filter_map(|entry| str_field(&entry.tool_result, "tool_use_id"))
                    .filter_map(|id| self.subagents.task_id_of_tool_use(id))
                    .collect();
                settled
                    .iter()
                    .map(|task_id| self.subagent_flush_wait_ms(task_id))
                    .max()
                    .unwrap_or(0)
            }
            _ => 0,
        }
    }

    /// [`Self::flush_wait_ms`] for a continuation turn, which replays the wake buffer.
    pub fn drain_flush_wait_ms(&mut self, native_thread_id: &str) -> u64 {
        let outcomes: Vec<Value> = self
            .wakes
            .messages(native_thread_id)
            .filter(|entry| str_field(entry, "subtype") == Some("task_notification"))
            .cloned()
            .collect();
        outcomes
            .iter()
            .map(|outcome| self.outcome_flush_wait_ms(outcome))
            .max()
            .unwrap_or(0)
    }

    /// [`Self::flush_wait_ms`] for the end of the query or of a stopped turn, which ends every
    /// workflow still running.
    pub fn exit_flush_wait_ms(&mut self) -> u64 {
        self.workflows_flush_wait_ms(None)
    }

    fn workflows_flush_wait_ms(&mut self, run_id: Option<&str>) -> u64 {
        let running: Vec<String> = self
            .subagents
            .iter()
            .filter(|(_, subagent)| {
                subagent.workflow.is_some()
                    && subagent.status() == "running"
                    && run_id.is_none_or(|run_id| subagent.run_id() == Some(run_id))
            })
            .map(|(task_id, _)| task_id.clone())
            .collect();
        running
            .iter()
            .map(|task_id| self.workflow_flush_wait_ms(task_id, &Value::Null))
            .max()
            .unwrap_or(0)
    }

    fn outcome_flush_wait_ms(&mut self, outcome: &Value) -> u64 {
        let Some(task_id) = str_field(outcome, "task_id") else {
            return 0;
        };
        let Some(subagent) = self.subagents.get(task_id) else {
            return 0;
        };
        if subagent.workflow.is_some() {
            self.workflow_flush_wait_ms(task_id, outcome)
        } else if str_field(outcome, "status") == Some("completed") {
            self.subagent_flush_wait_ms(task_id)
        } else {
            0
        }
    }

    /// A completed subagent can settle before its first reply is flushed, and only that reply
    /// says which effort it ran at.
    fn subagent_flush_wait_ms(&mut self, task_id: &str) -> u64 {
        let Some(subagent) = self.subagents.get(task_id) else {
            return 0;
        };
        if subagent.status() != "running"
            || subagent.effort.is_some()
            || !subagent.task.contains_key("modelSelection")
            || subagent.native_task_type.as_deref() == Some(CLAUDE_WORKFLOW_TASK_TYPE)
        {
            return 0;
        }
        let Some(context) = self.active.as_ref().or_else(|| {
            self.query
                .as_ref()
                .and_then(|query| self.settled_turns.get(&query.native_thread_id))
                .map(|settled| settled.context.as_ref())
        }) else {
            return 0;
        };
        if self.host.subagent_transcript_awaits_reply(
            context.cwd.as_deref(),
            &context.native_thread_id,
            task_id,
        ) {
            TRANSCRIPT_FLUSH_MS.unsigned_abs()
        } else {
            0
        }
    }

    /// The coordinator sends no more frames once it settles, so a member whose transcript has no
    /// reply yet waits out the flush before its excerpt is used.
    fn workflow_flush_wait_ms(&mut self, task_id: &str, outcome: &Value) -> u64 {
        let Some(coordinator) = self
            .subagents
            .get(task_id)
            .filter(|subagent| subagent.status() == "running")
            .cloned()
        else {
            return 0;
        };
        let Some(workflow) =
            merge_claude_workflow_progress(coordinator.workflow.as_ref(), None, None, outcome)
        else {
            return 0;
        };
        let Some(transcript_dir) = workflow
            .run_handles
            .as_ref()
            .and_then(|handles| handles.transcript_dir.clone())
        else {
            return 0;
        };
        let now = self.host.now_ms();
        let mut wait = 0;
        for member in &workflow.agents {
            let (Some(agent_id), Some(_)) = (&member.agent_id, &member.result) else {
                continue;
            };
            let member_key = format!("{}:agent:{}", coordinator.child_thread_id, member.index);
            let previous = self.subagents.workflow_members.get(&member_key).cloned();
            let continued = previous.as_ref().filter(|known| {
                member
                    .attempt
                    .is_none_or(|attempt| attempt <= known.attempt)
            });
            if continued.is_some_and(|known| known.final_transcript_read || known.result_shown) {
                continue;
            }
            let completed_at = epoch_ms(member.completed_at)
                .or_else(|| continued.and_then(|known| known.completed_at))
                .unwrap_or(now);
            let left = TRANSCRIPT_FLUSH_MS - (now - completed_at);
            if left <= wait {
                continue;
            }
            let resumed_read = continued.filter(|known| known.agent_id == member.agent_id);
            let read = self.drain_transcript(
                &transcript_dir,
                agent_id,
                resumed_read
                    .map(|known| known.cursor.clone())
                    .unwrap_or_default(),
                ClaudeTranscriptMetadata::default(),
            );
            let turn_ended = read.lines.last().map_or_else(
                || continued.is_some_and(|known| known.turn_ended),
                is_transcript_turn_end,
            );
            if read.read && !turn_ended {
                wait = left;
            }
        }
        wait.unsigned_abs()
    }
}
