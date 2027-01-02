//! Subagents (`updateClaudeSubagentNode`, `rememberClaudeSubagentLaunch`,
//! `resolveSubagentByToolUseId`, `emitSubagentConversationMessage`, `emitSubagentThinking`,
//! `startSubagentToolCall` and the subagent branches of `handleSdkMessageFrame` in
//! `ClaudeAdapterV2.ts`).
//!
//! An `Agent` call projects as a subagent node with its own child app thread instead of a tool
//! call. `task_started` opens it (with the model and effort the launch asked for), `task_progress`
//! reports progress, and `task_notification` or the launch's tool result settles it. Frames the
//! subagent writes (`parent_tool_use_id`) project into its child thread: its tool calls (no run,
//! no provider turn), its thinking and its replies. Frames that arrive before their subagent is
//! known wait for it (`pendingSubagentFramesByToolUseId`).

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::workflow::WorkflowMembers;
use super::{
    CLAUDE_PROVIDER, CLAUDE_SYNTHETIC_MODEL, ClaudeSessionHost, ClaudeSessionRuntime, ToolCall,
    TurnContext, build_tool_call_artifacts, derive_id, iso, js_trim, native_ref, str_field,
    utf16_len, utf16_prefix,
};
use crate::claude_background_tasks::{
    claude_task_type_from_sdk_message, is_claude_background_tasks_changed_message,
    is_claude_non_subagent_task,
};
use crate::claude_message_text::{assistant_text_from_sdk_message, normalize_claude_result_text};
use crate::claude_subagent_text::{
    claude_subagent_result_text, claude_tool_result_settles_subagent,
};
use crate::claude_tool_input::{
    ClaudeNativeToolInput, ClaudeToolItemType, classify_claude_native_tool,
    first_string_input_field,
};
use crate::claude_tool_result::{
    ClaudeNativeToolOutput, claude_native_tool_output_value,
    claude_tool_result_blocks_from_assistant_message, claude_tool_result_blocks_from_user_message,
    claude_tool_use_blocks_from_assistant_message, is_claude_tool_result_error,
    parent_tool_use_id_from_sdk_message,
};
use crate::claude_workflow::{
    CLAUDE_WORKFLOW_TASK_TYPE, SubagentWorkflow, WorkflowRunHandles, has_claude_workflow_snapshot,
    merge_claude_workflow_progress, parse_claude_workflow_run_handles,
};

/// `PENDING_CLAUDE_SUBAGENT_CAP`.
const PENDING_CLAUDE_SUBAGENT_CAP: usize = 64;
/// `PENDING_CLAUDE_SUBAGENT_FRAME_CAP`.
const PENDING_CLAUDE_SUBAGENT_FRAME_CAP: usize = 256;

/// `PendingClaudeSubagentLaunch`: what an `Agent` call asked for, until its `task_started`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct PendingLaunch {
    /// `None` when unstated (the model is the owner's), `Some(None)` when a named agent
    /// definition chooses it from the transcript, or `Some(Some(model))` when named on the call.
    pub(super) model: Option<Option<String>>,
    pub(super) effort: Option<String>,
    pub(super) owner_tool_use_id: Option<String>,
}

/// A subagent's outcome that Claude, or the end of its process, confirmed
/// (`ProviderAdapterV2SubagentOutcome`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSubagentOutcome {
    /// `completed`, `failed` or `cancelled`.
    pub status: &'static str,
    pub completed_at: String,
    pub result: Option<String>,
}

/// `ActiveClaudeSubagent`.
#[derive(Debug, Clone)]
pub(super) struct ActiveSubagent {
    /// The `OrchestrationV2Subagent` record `subagent.updated` carries.
    pub(super) task: Map<String, Value>,
    /// A named nested agent definition chooses the model; wait for its transcript to say which.
    pub(super) awaiting_model: bool,
    pub(super) workflow: Option<SubagentWorkflow>,
    pub(super) native_task_type: Option<String>,
    pub(super) root_node_id: String,
    pub(super) child_thread_id: String,
    /// The child app thread, once it was created.
    pub(super) child_thread: Option<Value>,
    pub(super) child_root_node_id: String,
    pub(super) turn_item_id: String,
    pub(super) turn_item_ordinal: u64,
    /// Clients group cards by launching turn; later updates can arrive during another turn.
    pub(super) provider_turn_id: String,
    pub(super) run_tool_use_id: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) next_child_item_ordinal: u64,
    /// Keyed on Claude's per-run id so a resumed run's result never replaces an earlier one.
    pub(super) result_native_item_id: String,
    pub(super) result_item_ordinal: Option<u64>,
    pub(super) last_assistant_text: Option<String>,
    pub(super) last_assistant_message_id: Option<String>,
    /// A nested subagent has its own messages; stop mirroring progress descriptions as steps then.
    pub(super) received_streamed_step: bool,
    pub(super) progress_step_count: u64,
    pub(super) confirmed_outcome: Option<ClaudeSubagentOutcome>,
    /// Changes with every new record of the task, so a process can name the ones it did not run.
    pub(super) generation: u64,
}

impl ActiveSubagent {
    pub(super) fn status(&self) -> &str {
        self.task
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    pub(super) fn run_id(&self) -> Option<&str> {
        self.task.get("runId").and_then(Value::as_str)
    }

    fn started_at(&self) -> Option<&str> {
        self.task.get("startedAt").and_then(Value::as_str)
    }

    fn model(&self) -> Option<&str> {
        self.task.get("model").and_then(Value::as_str)
    }

    fn node_id(&self) -> &str {
        self.task
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// `subagent.task.nativeTaskRef?.nativeId ?? String(subagent.task.id)`.
    fn native_task_id(&self) -> String {
        self.task
            .get("nativeTaskRef")
            .and_then(|reference| reference.get("nativeId"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| self.node_id())
            .to_owned()
    }
}

/// The session-wide subagent state (`sessionSubagentsByTaskId`,
/// `sessionSubagentTaskIdsByToolUseId`, `pendingSubagentLaunchesByToolUseId`,
/// `pendingSubagentFramesByToolUseId`, `subagentToolCalls`, `appliedSubagentOutcomes`,
/// `nestedSubagentTaskIds` and `backgroundedSubagentTaskIds`).
#[derive(Debug, Clone, Default)]
pub(super) struct SessionSubagents {
    /// Insertion-ordered, like the JS `Map`.
    by_task_id: Vec<(String, ActiveSubagent)>,
    task_ids_by_tool_use_id: HashMap<String, String>,
    /// Insertion-ordered, capped at `PENDING_CLAUDE_SUBAGENT_CAP`.
    pending_launches: Vec<(String, PendingLaunch)>,
    /// Insertion-ordered, capped at `PENDING_CLAUDE_SUBAGENT_CAP` tool uses.
    pending_frames: Vec<(String, Vec<Value>)>,
    /// Calls subagents made, insertion-ordered.
    pub(super) tool_calls: Vec<ToolCall>,
    /// The `task_notification` frames (by uuid) whose outcome was applied.
    applied_outcomes: HashSet<String>,
    nested_task_ids: HashSet<String>,
    backgrounded_task_ids: HashSet<String>,
    next_generation: u64,
    pub(super) workflow_members: WorkflowMembers,
    /// `workflowStopRequestedAt`: Claude reports a stopped workflow's members as failed; this is
    /// the only evidence it was Stop.
    workflow_stops: HashMap<String, i64>,
    /// Tasks whose stop waits for a native outcome, and the outcomes that answered one.
    awaited_stops: HashSet<String>,
    confirmed_stops: Vec<(String, ClaudeSubagentOutcome)>,
    /// Workflow tasks a stopped turn asks the CLI to stop.
    stop_requests: Vec<String>,
    /// Launch calls and models read from the CLI's storage for the frames handled next.
    looked_up_launches: HashMap<String, String>,
    looked_up_models: HashMap<String, String>,
}

impl SessionSubagents {
    pub(super) fn get(&self, task_id: &str) -> Option<&ActiveSubagent> {
        self.by_task_id
            .iter()
            .find(|(id, _)| id == task_id)
            .map(|(_, subagent)| subagent)
    }

    pub(super) fn get_mut(&mut self, task_id: &str) -> Option<&mut ActiveSubagent> {
        self.by_task_id
            .iter_mut()
            .find(|(id, _)| id == task_id)
            .map(|(_, subagent)| subagent)
    }

    pub(super) fn set(&mut self, task_id: &str, mut subagent: ActiveSubagent) {
        self.next_generation += 1;
        subagent.generation = self.next_generation;
        match self.get_mut(task_id) {
            Some(existing) => *existing = subagent,
            None => self.by_task_id.push((task_id.to_owned(), subagent)),
        }
    }

    /// Every known subagent by task id, oldest first.
    pub(super) fn iter(&self) -> std::slice::Iter<'_, (String, ActiveSubagent)> {
        self.by_task_id.iter()
    }

    pub(super) fn workflow_stop_requested_at(&self, task_id: &str) -> Option<i64> {
        self.workflow_stops.get(task_id).copied()
    }

    /// The task whose launch, or a later message to it, was this tool use.
    pub(super) fn task_id_of_tool_use(&self, tool_use_id: &str) -> Option<String> {
        self.task_ids_by_tool_use_id.get(tool_use_id).cloned()
    }

    /// `isNestedSubagentTask`.
    pub(super) fn is_nested(&self, task_id: &str) -> bool {
        self.nested_task_ids.contains(task_id)
    }

    pub(super) fn find_tool_call(&self, native_item_id: &str) -> Option<&ToolCall> {
        self.tool_calls
            .iter()
            .find(|call| call.native_item_id == native_item_id)
    }

    fn remember_pending_launch(&mut self, tool_use_id: &str, launch: PendingLaunch) {
        if let Some((_, pending)) = self
            .pending_launches
            .iter_mut()
            .find(|(id, _)| id == tool_use_id)
        {
            if launch.model.is_some() {
                pending.model = launch.model;
            }
            if launch.effort.is_some() {
                pending.effort = launch.effort;
            }
            if launch.owner_tool_use_id.is_some() {
                pending.owner_tool_use_id = launch.owner_tool_use_id;
            }
            return;
        }
        self.pending_launches.push((tool_use_id.to_owned(), launch));
        if self.pending_launches.len() > PENDING_CLAUDE_SUBAGENT_CAP {
            self.pending_launches.remove(0);
        }
    }

    fn take_pending_launch(&mut self, tool_use_id: &str) -> Option<PendingLaunch> {
        let index = self
            .pending_launches
            .iter()
            .position(|(id, _)| id == tool_use_id)?;
        Some(self.pending_launches.remove(index).1)
    }

    fn pending_launch_model(&self, tool_use_id: &str) -> Option<&Option<String>> {
        self.pending_launches
            .iter()
            .find(|(id, _)| id == tool_use_id)
            .and_then(|(_, launch)| launch.model.as_ref())
    }

    /// Holds a frame for a subagent that is not known yet. Returns the tool use whose frames
    /// were dropped to stay within the caps, if any.
    fn hold_frame(&mut self, tool_use_id: &str, message: &Value) -> Option<String> {
        if let Some((_, frames)) = self
            .pending_frames
            .iter_mut()
            .find(|(id, _)| id == tool_use_id)
        {
            if frames.len() >= PENDING_CLAUDE_SUBAGENT_FRAME_CAP {
                return Some(tool_use_id.to_owned());
            }
            frames.push(message.clone());
            return None;
        }
        self.pending_frames
            .push((tool_use_id.to_owned(), vec![message.clone()]));
        if self.pending_frames.len() > PENDING_CLAUDE_SUBAGENT_CAP {
            return Some(self.pending_frames.remove(0).0);
        }
        None
    }
}

/// `claudeSubagentIds`: node, child root node, child thread and turn item ids of a task.
struct SubagentIds {
    node_id: String,
    child_root_node_id: String,
    child_thread_id: String,
    turn_item_id: String,
}

fn claude_subagent_ids(context: &TurnContext, task_id: &str) -> SubagentIds {
    let item = |native_item_id: &str, kind: &str| {
        derive_id(&[
            kind,
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            native_item_id,
        ])
    };
    SubagentIds {
        node_id: item(&format!("task:{task_id}"), "node"),
        child_root_node_id: item(&format!("task:{task_id}:thread-root"), "node"),
        child_thread_id: derive_subagent_thread_id(&format!(
            "{}:{task_id}",
            context.provider_thread_id
        )),
        turn_item_id: item(&format!("task:{task_id}:subagent"), "turn-item"),
    }
}

/// `idAllocator.derive.subagentThread` (no legacy thread ids): the sha256 of the provider-thread
/// derived id, as `thread:subagent:<first 16 hex digits>`.
pub(super) fn derive_subagent_thread_id(native_thread_id: &str) -> String {
    let legacy = derive_id(&[
        "thread",
        "provider",
        CLAUDE_PROVIDER,
        "native-thread",
        native_thread_id,
    ]);
    let digest = Sha256::digest(legacy.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("thread:subagent:{}", &hex[..16])
}

/// `subagentThreadTitle`.
pub(super) fn subagent_thread_title(
    parent_title: &str,
    title: Option<&str>,
    prompt: &str,
    ordinal: usize,
) -> String {
    let trimmed = |value: &str| {
        let value = js_trim(value);
        (!value.is_empty()).then(|| value.to_owned())
    };
    let Some(detail) = title.and_then(trimmed).or_else(|| trimmed(prompt)) else {
        return format!("{parent_title} subagent {ordinal}");
    };
    if utf16_len(&detail) <= 72 {
        return detail;
    }
    format!("{}...", utf16_prefix(&detail, 69))
}

/// `makeSubagentChildThread`.
pub(super) fn make_subagent_child_thread(
    parent_thread: &Value,
    child_thread_id: &str,
    parent_node_id: &str,
    model_selection: &Value,
    title: &str,
    now: &str,
) -> Value {
    let mut thread = parent_thread.as_object().cloned().unwrap_or_default();
    thread.remove("delegatedFrom");
    // `historyOrigin: undefined` is absent once written.
    thread.remove("historyOrigin");
    let provider_instance_id = model_selection
        .get("instanceId")
        .cloned()
        .unwrap_or(Value::Null);
    for (key, value) in [
        ("createdBy", json!("agent")),
        ("creationSource", json!("provider")),
        ("id", json!(child_thread_id)),
        ("title", json!(title)),
        ("titleRegeneration", Value::Null),
        ("titleRenamed", json!(false)),
        ("linkedPullRequest", Value::Null),
        ("pullRequests", json!([])),
        ("providerInstanceId", provider_instance_id),
        ("modelSelection", model_selection.clone()),
        ("activeProviderThreadId", Value::Null),
        (
            "lineage",
            json!({
                "parentThreadId": parent_thread.get("id").cloned().unwrap_or(Value::Null),
                "relationshipToParent": "subagent",
                "rootThreadId": parent_thread
                    .get("lineage")
                    .and_then(|lineage| lineage.get("rootThreadId"))
                    .cloned()
                    .unwrap_or(Value::Null),
            }),
        ),
        (
            "forkedFrom",
            json!({ "type": "node", "nodeId": parent_node_id }),
        ),
        ("createdAt", json!(now)),
        ("updatedAt", json!(now)),
        ("archivedAt", Value::Null),
        ("settledOverride", Value::Null),
        ("settledAt", Value::Null),
        ("snoozedUntil", Value::Null),
        ("snoozedAt", Value::Null),
        ("pinnedAt", Value::Null),
        ("pinOrderKey", Value::Null),
        ("autoSettleDisabledAt", Value::Null),
        ("guestShare", Value::Null),
        ("lastVisitedAt", Value::Null),
        ("deletedAt", Value::Null),
    ] {
        thread.insert(key.to_owned(), value);
    }
    Value::Object(thread)
}

/// A message of a subagent's child thread (`emitSubagentConversationMessage`).
pub(super) struct SubagentMessage<'a> {
    pub(super) native_item_id: &'a str,
    pub(super) thread_id: &'a str,
    pub(super) sender_thread_id: Option<&'a str>,
    pub(super) root_node_id: &'a str,
    pub(super) role: &'static str,
    pub(super) text: &'a str,
    pub(super) workflow_script: Option<bool>,
    pub(super) ordinal: u64,
}

/// What [`ClaudeSessionRuntime::update_subagent_node`] applies (`updateClaudeSubagentNode`'s
/// input).
#[derive(Debug, Clone, Default)]
pub(super) struct SubagentUpdate {
    pub(super) task_id: String,
    pub(super) tool_use_id: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) title: Option<String>,
    pub(super) model: Option<String>,
    pub(super) awaiting_model: bool,
    pub(super) owner_model_selection: Option<Value>,
    pub(super) effort: Option<String>,
    /// The owner's node id (`owner.task.id`), for a nested subagent.
    pub(super) owner_node_id: Option<String>,
    pub(super) native_task_type: Option<String>,
    pub(super) progress: Option<String>,
    pub(super) workflow_frame: Option<Value>,
    pub(super) workflow_name: Option<String>,
    pub(super) workflow_run_handles: Option<WorkflowRunHandles>,
    pub(super) result: Option<String>,
    /// `running`, `completed`, `failed` or `cancelled`.
    pub(super) status: &'static str,
    pub(super) reopen: bool,
    pub(super) native_run_id: Option<String>,
    /// The `task_notification` that confirmed the outcome (its uuid is remembered).
    pub(super) native_outcome: Option<Value>,
    /// The process that ran it exited, which confirms the outcome as a native one would.
    pub(super) process_exited: bool,
    /// `onlyIfRunningInRun`: `Some(run)` applies only while the task still runs in that run.
    pub(super) only_if_running_in_run: Option<Option<String>>,
}

/// `claudeTaskOutcome`.
pub(super) fn claude_task_outcome(status: Option<&str>) -> &'static str {
    match status {
        Some("completed") => "completed",
        Some("stopped") => "cancelled",
        _ => "failed",
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// `resolveSubagentByToolUseId`: the task id of the subagent a tool use launched.
    pub(super) fn resolve_subagent_by_tool_use_id(
        &self,
        context: &TurnContext,
        tool_use_id: &str,
    ) -> Option<String> {
        if let Some(task_id) = self.subagents.task_ids_by_tool_use_id.get(tool_use_id)
            && self.subagents.get(task_id).is_some()
        {
            return Some(task_id.clone());
        }
        context
            .subagent_tool_use_ids
            .get(tool_use_id)
            .filter(|task_id| self.subagents.get(task_id).is_some())
            .cloned()
    }

    /// `rememberClaudeSubagentLaunch`.
    pub(super) fn remember_subagent_launch(
        &mut self,
        context: &TurnContext,
        tool_use_id: &str,
        input: &ClaudeNativeToolInput,
        owner_tool_use_id: Option<&str>,
    ) {
        if context.subagent_tool_use_ids.contains_key(tool_use_id) {
            return;
        }
        let requested = first_string_input_field(input, &["model"]);
        let agent = first_string_input_field(input, &["subagent_type"]);
        let model = match requested.as_deref() {
            Some("inherit") => owner_tool_use_id
                .is_none()
                .then(|| js_model(&context.model_selection))
                .flatten()
                .map(Some),
            Some(requested) if !requested.is_empty() => Some(Some(self.host.model_slug(requested))),
            // The built-in general-purpose agent names no model, so it runs on its owner's. A
            // named nested agent definition chooses it: wait for its transcript.
            _ if owner_tool_use_id.is_some()
                && agent
                    .as_deref()
                    .is_some_and(|agent| agent != "general-purpose") =>
            {
                Some(None)
            }
            _ => None,
        };
        let has_known_model = self
            .subagents
            .pending_launch_model(tool_use_id)
            .is_some_and(|model| model.is_some());
        let effort = first_string_input_field(input, &["effort"]);
        let launch = PendingLaunch {
            model: model.filter(|_| !has_known_model),
            effort,
            owner_tool_use_id: owner_tool_use_id.map(str::to_owned),
        };
        if launch != PendingLaunch::default() {
            self.subagents.remember_pending_launch(tool_use_id, launch);
        }
    }

    /// `claudeSubagentModelSelection`.
    fn subagent_model_selection(
        &self,
        context: &TurnContext,
        model: &str,
        effort: Option<&str>,
    ) -> Value {
        let mut selection = Map::new();
        selection.insert(
            "instanceId".to_owned(),
            context
                .model_selection
                .get("instanceId")
                .cloned()
                .unwrap_or(Value::Null),
        );
        selection.insert("model".to_owned(), json!(model));
        if let Some(effort) = effort
            && self.host.offers_effort(model, effort)
        {
            selection.insert(
                "options".to_owned(),
                json!([{ "id": "effort", "value": effort }]),
            );
        }
        Value::Object(selection)
    }

    /// `emitSubagentConversationMessage`.
    pub(super) fn emit_subagent_message(&mut self, input: &SubagentMessage<'_>, now: &str) {
        let message_id = derive_id(&[
            "message",
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            input.native_item_id,
        ]);
        let turn_item_id = derive_id(&[
            "turn-item",
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            input.native_item_id,
        ]);
        let mut message = Map::new();
        message.insert("createdBy".to_owned(), json!("agent"));
        message.insert("creationSource".to_owned(), json!("provider"));
        message.insert("id".to_owned(), json!(message_id));
        message.insert("threadId".to_owned(), json!(input.thread_id));
        message.insert("runId".to_owned(), Value::Null);
        message.insert("nodeId".to_owned(), json!(input.root_node_id));
        message.insert("role".to_owned(), json!(input.role));
        if input.role == "user" {
            if let Some(sender) = input.sender_thread_id {
                message.insert("senderThreadId".to_owned(), json!(sender));
            }
            if let Some(script) = input.workflow_script {
                message.insert("workflowScript".to_owned(), json!(script));
            }
        }
        message.insert("text".to_owned(), json!(input.text));
        message.insert("attachments".to_owned(), json!([]));
        message.insert("streaming".to_owned(), json!(false));
        message.insert("createdAt".to_owned(), json!(now));
        message.insert("updatedAt".to_owned(), json!(now));
        let mut item = Map::new();
        for (key, value) in [
            ("id", json!(turn_item_id)),
            ("threadId", json!(input.thread_id)),
            ("runId", Value::Null),
            ("nodeId", json!(input.root_node_id)),
            ("providerThreadId", Value::Null),
            ("providerTurnId", Value::Null),
            ("nativeItemRef", native_ref(input.native_item_id, "strong")),
            ("parentItemId", Value::Null),
            ("ordinal", json!(input.ordinal)),
            ("status", json!("completed")),
            ("title", Value::Null),
            ("startedAt", json!(now)),
            ("completedAt", json!(now)),
            ("updatedAt", json!(now)),
            ("messageId", json!(message_id)),
            ("text", json!(input.text)),
        ] {
            item.insert(key.to_owned(), value);
        }
        if input.role == "user" {
            item.insert("createdBy".to_owned(), json!("agent"));
            item.insert("creationSource".to_owned(), json!("provider"));
            item.insert("type".to_owned(), json!("user_message"));
            if let Some(sender) = input.sender_thread_id {
                item.insert("senderThreadId".to_owned(), json!(sender));
            }
            if let Some(script) = input.workflow_script {
                item.insert("workflowScript".to_owned(), json!(script));
            }
            item.insert("inputIntent".to_owned(), json!("turn_start"));
            item.insert("attachments".to_owned(), json!([]));
        } else {
            item.insert("type".to_owned(), json!("assistant_message"));
            item.insert("streaming".to_owned(), json!(false));
        }
        self.events.push(
            crate::adapter_event::ProviderAdapterV2Event::MessageUpdated(
                crate::adapter_event::MessageUpdated {
                    driver: CLAUDE_PROVIDER.to_owned(),
                    message: Value::Object(message),
                },
            ),
        );
        self.emit_turn_item(Value::Object(item));
    }

    /// `updateClaudeSubagentNode`.
    pub(super) fn update_subagent_node(
        &mut self,
        context: &mut TurnContext,
        input: SubagentUpdate,
    ) {
        let task_id = input.task_id.clone();
        let existing: Option<ActiveSubagent> = match &input.only_if_running_in_run {
            Some(_) => self.subagents.get(&task_id).cloned(),
            None => {
                let by_tool_use = input
                    .tool_use_id
                    .as_ref()
                    .and_then(|id| context.subagent_tool_use_ids.get(id));
                context
                    .subagent_task_ids
                    .iter()
                    .find(|known| **known == task_id)
                    .or(by_tool_use)
                    .and_then(|id| self.subagents.get(id))
                    .or_else(|| self.subagents.get(&task_id))
                    .cloned()
            }
        };
        if existing.is_none() && input.status != "running" {
            return;
        }
        if let Some(run) = &input.only_if_running_in_run
            && existing
                .as_ref()
                .is_none_or(|known| known.status() != "running" || known.run_id() != run.as_deref())
        {
            return;
        }
        // Only task_started may reopen a terminal task id on resume; late task_progress must not.
        let is_reopen = input.reopen
            && existing
                .as_ref()
                .is_some_and(|known| known.status() != "running")
            && input.status == "running";
        if existing
            .as_ref()
            .is_some_and(|known| known.status() != "running")
            && input.status == "running"
            && !is_reopen
        {
            return;
        }
        // Resume task_started uses the SendMessage tool_use_id and sent message as its prompt.
        let resume_tool_use_id = match (&existing, &input.tool_use_id) {
            (Some(known), Some(tool_use_id))
                if input.reopen
                    && Some(tool_use_id) != known.run_tool_use_id.as_ref()
                    && input.prompt.is_some() =>
            {
                Some(tool_use_id.clone())
            }
            _ => None,
        };
        let lifecycle_changed = existing
            .as_ref()
            .is_none_or(|known| known.status() != input.status)
            || (input.reopen && input.status == "running");

        let now = iso(self.now());
        let native_item_id = format!("task:{task_id}");
        let derived = claude_subagent_ids(context, &task_id);
        let node_id = existing
            .as_ref()
            .map_or(derived.node_id.clone(), |known| known.node_id().to_owned());
        let child_root_node_id = existing
            .as_ref()
            .map_or(derived.child_root_node_id.clone(), |known| {
                known.child_root_node_id.clone()
            });
        let child_thread_id = existing
            .as_ref()
            .map_or(derived.child_thread_id.clone(), |known| {
                known.child_thread_id.clone()
            });
        let turn_item_ordinal = match &existing {
            Some(known) => known.turn_item_ordinal,
            None => context.resolve_item_ordinal(&format!("{native_item_id}:subagent")),
        };
        let prior_task: Option<Map<String, Value>> = existing.as_ref().map(|known| {
            let mut task = known.task.clone();
            if is_reopen {
                task.remove("progress");
                task.insert("result".to_owned(), Value::Null);
            }
            task
        });
        let workflow = merge_claude_workflow_progress(
            existing.as_ref().and_then(|known| known.workflow.as_ref()),
            input.workflow_name.as_deref(),
            input.workflow_run_handles.as_ref(),
            input.workflow_frame.as_ref().unwrap_or(&Value::Null),
        )
        .map(|workflow| with_workflow_member_thread_ids(workflow, &child_thread_id));
        // Unstated effort stays unknown until the transcript reports it. Read it before the
        // settle: a run stops consuming events once its subagents settle.
        let awaiting_model = input.model.is_none()
            && (existing.as_ref().is_some_and(|known| known.awaiting_model)
                || input.awaiting_model);
        let known_effort = existing
            .as_ref()
            .and_then(|known| known.effort.clone())
            .or_else(|| input.effort.clone());
        let effort = known_effort.clone().or_else(|| {
            let known = existing.as_ref()?;
            let native_task_type = input
                .native_task_type
                .as_deref()
                .or(known.native_task_type.as_deref());
            (lifecycle_changed
                && input.status != "running"
                && known.task.contains_key("modelSelection")
                && native_task_type != Some(CLAUDE_WORKFLOW_TASK_TYPE))
            .then(|| {
                self.host.subagent_transcript_effort(
                    context.cwd.as_deref(),
                    &context.native_thread_id,
                    &task_id,
                    input.status == "completed",
                )
            })
            .flatten()
        });
        let model: Value = match &input.model {
            Some(model) => json!(model),
            None => prior_task
                .as_ref()
                .and_then(|task| task.get("model"))
                .cloned()
                .unwrap_or(Value::Null),
        };
        let still_awaiting_model = awaiting_model && model.is_null();
        let moves_to_current_run = input.reopen && input.status == "running" && existing.is_some();
        let mut task = prior_task.clone().unwrap_or_else(|| {
            let mut task = Map::new();
            for (key, value) in [
                ("id", json!(node_id)),
                ("threadId", json!(context.thread_id)),
                ("runId", json!(context.run_id)),
                (
                    "parentNodeId",
                    json!(
                        input
                            .owner_node_id
                            .clone()
                            .unwrap_or_else(|| context.root_node_id.clone())
                    ),
                ),
                ("origin", json!("provider_native")),
                ("createdBy", json!("agent")),
                ("driver", json!(CLAUDE_PROVIDER)),
                (
                    "providerInstanceId",
                    context
                        .model_selection
                        .get("instanceId")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                ("providerThreadId", Value::Null),
                ("childThreadId", json!(child_thread_id)),
                ("nativeTaskRef", native_ref(&task_id, "strong")),
                ("prompt", json!(input.prompt.clone().unwrap_or_default())),
                ("title", json!(input.title)),
                ("model", json!(input.model)),
                ("result", Value::Null),
                ("startedAt", json!(now)),
            ] {
                task.insert(key.to_owned(), value);
            }
            task
        });
        task.insert("status".to_owned(), json!(input.status));
        if moves_to_current_run {
            task.insert("runId".to_owned(), json!(context.run_id));
        }
        if let Some(prompt) = &input.prompt {
            task.insert("prompt".to_owned(), json!(prompt));
        }
        if let Some(title) = &input.title {
            task.insert("title".to_owned(), json!(title));
        }
        task.insert("model".to_owned(), model.clone());
        let can_select = existing
            .as_ref()
            .is_none_or(|known| known.awaiting_model || known.task.contains_key("modelSelection"));
        if !still_awaiting_model && can_select {
            let selected = match model.as_str() {
                Some(model) if !model.is_empty() => model.to_owned(),
                _ => js_model(&context.model_selection).unwrap_or_default(),
            };
            let selection = self.subagent_model_selection(context, &selected, effort.as_deref());
            task.insert("modelSelection".to_owned(), selection);
        }
        if let Some(progress) = &input.progress {
            task.insert("progress".to_owned(), json!(progress));
        }
        if let Some(workflow) = &workflow {
            task.insert(
                "workflow".to_owned(),
                serde_json::to_value(workflow).unwrap_or(Value::Null),
            );
        }
        if let Some(result) = &input.result {
            task.insert("result".to_owned(), json!(result));
        }
        if is_reopen {
            task.insert("startedAt".to_owned(), json!(now));
        }
        let completed_at = if input.status == "running" {
            Value::Null
        } else {
            prior_task
                .as_ref()
                .and_then(|task| task.get("completedAt"))
                .filter(|value| !value.is_null())
                .cloned()
                .unwrap_or_else(|| json!(now))
        };
        task.insert("completedAt".to_owned(), completed_at);
        task.insert("updatedAt".to_owned(), json!(now));

        let mut subagent = ActiveSubagent {
            task,
            awaiting_model: still_awaiting_model,
            workflow,
            native_task_type: input.native_task_type.clone().or_else(|| {
                existing
                    .as_ref()
                    .and_then(|known| known.native_task_type.clone())
            }),
            root_node_id: existing
                .as_ref()
                .map_or(context.root_node_id.clone(), |known| {
                    known.root_node_id.clone()
                }),
            child_thread_id: child_thread_id.clone(),
            child_thread: existing
                .as_ref()
                .and_then(|known| known.child_thread.clone()),
            child_root_node_id: child_root_node_id.clone(),
            turn_item_id: existing
                .as_ref()
                .map_or(derived.turn_item_id, |known| known.turn_item_id.clone()),
            turn_item_ordinal,
            provider_turn_id: match &existing {
                Some(known) if !moves_to_current_run => known.provider_turn_id.clone(),
                _ => context.provider_turn_id.clone(),
            },
            run_tool_use_id: match &existing {
                None => input.tool_use_id.clone(),
                Some(known) => resume_tool_use_id
                    .clone()
                    .or_else(|| known.run_tool_use_id.clone()),
            },
            effort,
            next_child_item_ordinal: existing
                .as_ref()
                .map_or(100, |known| known.next_child_item_ordinal),
            result_native_item_id: match &existing {
                None => format!("{native_item_id}:result"),
                Some(_) if is_reopen && input.native_run_id.is_some() => format!(
                    "{native_item_id}:result:{}",
                    input.native_run_id.as_deref().unwrap_or_default()
                ),
                Some(known) => known.result_native_item_id.clone(),
            },
            result_item_ordinal: if is_reopen {
                None
            } else {
                existing
                    .as_ref()
                    .and_then(|known| known.result_item_ordinal)
            },
            last_assistant_text: if input.reopen {
                None
            } else {
                existing
                    .as_ref()
                    .and_then(|known| known.last_assistant_text.clone())
            },
            last_assistant_message_id: if input.reopen {
                None
            } else {
                existing
                    .as_ref()
                    .and_then(|known| known.last_assistant_message_id.clone())
            },
            received_streamed_step: if input.reopen {
                false
            } else {
                existing
                    .as_ref()
                    .is_some_and(|known| known.received_streamed_step)
            },
            progress_step_count: existing
                .as_ref()
                .map_or(0, |known| known.progress_step_count),
            confirmed_outcome: None,
            generation: 0,
        };
        subagent.confirmed_outcome = if input.native_outcome.is_some() || input.process_exited {
            confirmed_outcome(&subagent.task)
        } else if is_reopen {
            None
        } else {
            existing
                .as_ref()
                .and_then(|known| known.confirmed_outcome.clone())
        };
        // Ingestion can terminalize after lookup; reopen only that generation to preserve newer
        // results.
        if let Some(registered) = self.subagents.get(&task_id) {
            let refused_by_run = input.only_if_running_in_run.as_ref().is_some_and(|run| {
                registered.status() != "running" || registered.run_id() != run.as_deref()
            });
            if refused_by_run
                || (registered.status() != "running" && input.status == "running" && !is_reopen)
            {
                return;
            }
        } else if input.only_if_running_in_run.is_some() {
            return;
        }
        self.subagents.set(&task_id, subagent.clone());
        if let Some(outcome) = &input.native_outcome
            && let Some(uuid) = str_field(outcome, "uuid")
        {
            self.subagents.applied_outcomes.insert(uuid.to_owned());
        }
        if let Some(known) = &existing
            && input.status != "running"
        {
            let ending_status = if input.status == "cancelled" {
                "interrupted"
            } else if input.status == "completed" {
                "completed"
            } else {
                "failed"
            };
            let completed_at = self.now();
            if input.status == "completed" {
                self.complete_subagent_progress_step(&task_id, completed_at);
            }
            let (open, kept): (Vec<ToolCall>, Vec<ToolCall>) =
                std::mem::take(&mut self.subagents.tool_calls)
                    .into_iter()
                    .partition(|call| call.thread_id == known.child_thread_id);
            self.subagents.tool_calls = kept;
            for call in &open {
                let (node, item) = build_tool_call_artifacts(
                    Some(context),
                    call,
                    &ClaudeNativeToolOutput::None,
                    ending_status,
                    completed_at,
                    None,
                );
                self.emit_node(node);
                self.emit_turn_item(item);
            }
        }
        if !context.subagent_task_ids.contains(&task_id) {
            context.subagent_task_ids.push(task_id.clone());
        }
        if let Some(tool_use_id) = &input.tool_use_id {
            context
                .subagent_tool_use_ids
                .insert(tool_use_id.clone(), task_id.clone());
            self.subagents
                .task_ids_by_tool_use_id
                .insert(tool_use_id.clone(), task_id.clone());
        }

        if subagent.child_thread.is_none() {
            let parent_title = context
                .app_thread
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let prompt = subagent
                .task
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let task_title = subagent.task.get("title").and_then(Value::as_str);
            let workflow_title = subagent.workflow.as_ref().map(|workflow| {
                format!(
                    "Workflow · {}",
                    workflow
                        .name
                        .as_deref()
                        .or(task_title)
                        .unwrap_or("Untitled")
                )
            });
            let title = subagent_thread_title(
                parent_title,
                workflow_title.as_deref().or(task_title),
                prompt,
                context.subagent_task_ids.len(),
            );
            let model_selection = subagent
                .task
                .get("modelSelection")
                .cloned()
                .or_else(|| input.owner_model_selection.clone())
                .unwrap_or_else(|| context.model_selection.clone());
            let child_thread = make_subagent_child_thread(
                &context.app_thread,
                &child_thread_id,
                &node_id,
                &model_selection,
                &title,
                &now,
            );
            // Recovery cannot tell whether the child thread was already persisted.
            self.events.push(
                crate::adapter_event::ProviderAdapterV2Event::AppThreadCreated(
                    crate::adapter_event::AppThreadCreated {
                        driver: CLAUDE_PROVIDER.to_owned(),
                        app_thread: child_thread.clone(),
                        create_only: existing.is_some().then_some(true),
                    },
                ),
            );
            if let Some(registered) = self.subagents.get_mut(&task_id) {
                registered.child_thread = Some(child_thread);
            }
        }

        let started_at = subagent
            .task
            .get("startedAt")
            .cloned()
            .unwrap_or(Value::Null);
        let task_completed_at = subagent
            .task
            .get("completedAt")
            .cloned()
            .unwrap_or(Value::Null);
        if lifecycle_changed {
            let node = json!({
                "id": node_id,
                "threadId": subagent.task.get("threadId"),
                "runId": subagent.task.get("runId"),
                "parentNodeId": subagent.task.get("parentNodeId"),
                "rootNodeId": subagent.root_node_id,
                "kind": "subagent",
                "status": input.status,
                "countsForRun": false,
                "providerThreadId": context.provider_thread_id,
                "providerTurnId": context.provider_turn_id,
                "nativeItemRef": native_ref(&task_id, "strong"),
                "runtimeRequestId": null,
                "checkpointScopeId": null,
                "startedAt": started_at,
                "completedAt": task_completed_at,
            });
            self.emit_node(node);
        }
        // Emit before child records so the resumed run can adopt the child thread.
        self.events.push(
            crate::adapter_event::ProviderAdapterV2Event::SubagentUpdated(
                crate::adapter_event::SubagentUpdated {
                    driver: CLAUDE_PROVIDER.to_owned(),
                    subagent: Value::Object(subagent.task.clone()),
                },
            ),
        );
        if lifecycle_changed {
            let node = json!({
                "id": child_root_node_id,
                "threadId": child_thread_id,
                "runId": null,
                "parentNodeId": null,
                "rootNodeId": child_root_node_id,
                "kind": "root_turn",
                "status": input.status,
                "countsForRun": false,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": subagent.task.get("nativeTaskRef"),
                "runtimeRequestId": null,
                "checkpointScopeId": null,
                "startedAt": started_at,
                "completedAt": task_completed_at,
            });
            self.emit_node(node);
        }
        let prompt_native_item_id = match (&existing, &resume_tool_use_id) {
            (None, _) => Some(format!("{native_item_id}:prompt")),
            (Some(_), Some(resumed)) => Some(format!("{native_item_id}:prompt:{resumed}")),
            (Some(_), None) => None,
        };
        if let Some(prompt_native_item_id) = prompt_native_item_id {
            let ordinal = if existing.is_none() {
                100
            } else {
                subagent.next_child_item_ordinal += 1;
                subagent.next_child_item_ordinal
            };
            let prompt = subagent
                .task
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            self.emit_subagent_message(
                &SubagentMessage {
                    native_item_id: &prompt_native_item_id,
                    thread_id: &child_thread_id,
                    sender_thread_id: Some(&context.thread_id),
                    root_node_id: &child_root_node_id,
                    role: "user",
                    text: &prompt,
                    // Workflow prompts are collapsed scripts; a brief must not be mistaken for one.
                    workflow_script: existing.is_none().then_some(subagent.workflow.is_some()),
                    ordinal,
                },
                &now,
            );
        }
        if subagent.workflow.is_some() {
            self.project_workflow_members(&task_id);
        }
        let mut item = Map::new();
        for (key, value) in [
            ("id", json!(subagent.turn_item_id)),
            (
                "threadId",
                subagent
                    .task
                    .get("threadId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "runId",
                subagent.task.get("runId").cloned().unwrap_or(Value::Null),
            ),
            ("nodeId", json!(node_id)),
            ("providerThreadId", json!(context.provider_thread_id)),
            ("providerTurnId", json!(subagent.provider_turn_id)),
            (
                "nativeItemRef",
                subagent
                    .task
                    .get("nativeTaskRef")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            ("parentItemId", Value::Null),
            ("ordinal", json!(subagent.turn_item_ordinal)),
            ("status", json!(input.status)),
            (
                "title",
                subagent.task.get("title").cloned().unwrap_or(Value::Null),
            ),
            ("startedAt", started_at),
            ("completedAt", task_completed_at),
            ("updatedAt", json!(now)),
            ("type", json!("subagent")),
            ("subagentId", json!(node_id)),
            ("origin", json!("provider_native")),
            ("driver", json!(CLAUDE_PROVIDER)),
            (
                "providerInstanceId",
                subagent
                    .task
                    .get("providerInstanceId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            ("childThreadId", json!(child_thread_id)),
            (
                "prompt",
                subagent.task.get("prompt").cloned().unwrap_or(Value::Null),
            ),
        ] {
            item.insert(key.to_owned(), value);
        }
        if let Some(progress) = subagent.task.get("progress") {
            item.insert("progress".to_owned(), progress.clone());
        }
        item.insert(
            "result".to_owned(),
            subagent.task.get("result").cloned().unwrap_or(Value::Null),
        );
        self.emit_turn_item(Value::Object(item));
        if input.native_outcome.is_some()
            && let Some(outcome) = &subagent.confirmed_outcome
            && self.subagents.awaited_stops.contains(&task_id)
        {
            self.subagents
                .confirmed_stops
                .push((task_id.clone(), outcome.clone()));
        }

        let result_already_shown = input.status == "completed"
            && input.result.as_ref().is_some_and(|result| {
                normalize_claude_result_text(subagent.last_assistant_text.as_deref().unwrap_or(""))
                    == normalize_claude_result_text(result)
            });
        if let Some(result) = &input.result
            && !js_trim(result).is_empty()
            && input.status != "running"
            && !result_already_shown
        {
            let ordinal = match subagent.result_item_ordinal {
                Some(ordinal) => ordinal,
                None => {
                    subagent.next_child_item_ordinal += 1;
                    subagent.next_child_item_ordinal
                }
            };
            subagent.result_item_ordinal = Some(ordinal);
            let native_item_id = subagent.result_native_item_id.clone();
            self.emit_subagent_message(
                &SubagentMessage {
                    native_item_id: &native_item_id,
                    thread_id: &child_thread_id,
                    sender_thread_id: None,
                    root_node_id: &child_root_node_id,
                    role: "assistant",
                    text: result,
                    workflow_script: None,
                    ordinal,
                },
                &now,
            );
        }
        // The record is shared: keep the ordinals the messages above advanced.
        if let Some(registered) = self.subagents.get_mut(&task_id) {
            registered.next_child_item_ordinal = subagent.next_child_item_ordinal;
            registered.result_item_ordinal = subagent.result_item_ordinal;
        }
    }

    /// The subagent half of `handleSdkMessageFrame`, after the root snapshot, notices and
    /// retries: subagent model updates, frames held for an unknown subagent, the background
    /// roster, `task_*` frames, `Agent` launches and the results that settle them. Returns `true`
    /// when nothing else applies to the frame.
    pub(super) fn apply_subagent_frame_start(
        &mut self,
        context: &mut TurnContext,
        message: &Value,
        replayed: bool,
    ) -> bool {
        let message_type = str_field(message, "type");
        if message_type == Some("assistant") && !replayed {
            self.apply_subagent_model_update(context, message);
        }
        if let Some(parent) = parent_tool_use_id_from_sdk_message(message)
            && self
                .resolve_subagent_by_tool_use_id(context, &parent)
                .is_none()
        {
            // `claude-subagent-frames-dropped` is only logged.
            let _dropped = self.subagents.hold_frame(&parent, message);
            return true;
        }
        if is_claude_background_tasks_changed_message(message) {
            let native_thread_id = self.live_native_thread();
            self.apply_background_roster(&native_thread_id, message, Some(context));
            return true;
        }
        if message_type == Some("system") {
            match str_field(message, "subtype") {
                Some("task_started") => self.apply_task_started(context, message),
                Some("task_progress") => {
                    // A running agent's looked-up model shows with its next progress.
                    self.apply_transcript_models(context);
                    self.apply_task_progress(context, message);
                }
                Some("task_notification") => self.apply_task_notification(context, message),
                _ => {}
            }
        }
        false
    }

    /// The subagent model of an assistant frame a subagent wrote.
    fn apply_subagent_model_update(&mut self, context: &mut TurnContext, message: &Value) {
        let Some(parent) = message
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return;
        };
        let snapshot_model = message
            .get("message")
            .and_then(|inner| inner.get("model"))
            .and_then(Value::as_str)
            .map(js_trim)
            .unwrap_or_default();
        // "<synthetic>" identifies CLI notices, not the subagent model.
        if snapshot_model.is_empty() || snapshot_model == CLAUDE_SYNTHETIC_MODEL {
            return;
        }
        let model = self.host.model_slug(snapshot_model);
        match self.resolve_subagent_by_tool_use_id(context, &parent) {
            None => self.subagents.remember_pending_launch(
                &parent,
                PendingLaunch {
                    model: Some(Some(model)),
                    ..PendingLaunch::default()
                },
            ),
            Some(task_id) => {
                let Some(subagent) = self.subagents.get(&task_id) else {
                    return;
                };
                if subagent.status() != "running" || subagent.model() == Some(model.as_str()) {
                    return;
                }
                let task_id = subagent.native_task_id();
                self.update_subagent_node(
                    context,
                    SubagentUpdate {
                        task_id,
                        tool_use_id: Some(parent),
                        model: Some(model),
                        status: "running",
                        ..SubagentUpdate::default()
                    },
                );
            }
        }
    }

    fn apply_task_started(&mut self, context: &mut TurnContext, message: &Value) {
        let task_id = str_field(message, "task_id").unwrap_or_default().to_owned();
        if is_claude_non_subagent_task(message) {
            self.tail_task_output(context, message, &task_id);
            context.ignored_task_ids.insert(task_id);
            let native_thread_id = self.live_native_thread();
            self.apply_background_roster(&native_thread_id, message, Some(context));
            return;
        }
        let tool_use_id = str_field(message, "tool_use_id").map(str::to_owned);
        let launch = tool_use_id
            .as_deref()
            .and_then(|id| self.subagents.take_pending_launch(id));
        let owner = launch
            .as_ref()
            .and_then(|launch| launch.owner_tool_use_id.as_deref())
            .and_then(|owner| self.resolve_subagent_by_tool_use_id(context, owner))
            .and_then(|task_id| self.subagents.get(&task_id));
        let awaiting_model = launch
            .as_ref()
            .and_then(|launch| launch.model.as_ref())
            .is_some_and(Option::is_none);
        let model = if awaiting_model {
            None
        } else {
            launch
                .as_ref()
                .and_then(|launch| launch.model.clone().flatten())
                .or_else(|| owner.and_then(|owner| owner.model().map(str::to_owned)))
        };
        let owner_model_selection =
            owner.and_then(|owner| owner.task.get("modelSelection").cloned());
        let owner_node_id = owner.map(|owner| owner.node_id().to_owned());
        if message.get("is_backgrounded") == Some(&Value::Bool(true))
            && !self.subagents.is_nested(&task_id)
        {
            self.subagents.backgrounded_task_ids.insert(task_id.clone());
        }
        self.recover_resumed_subagent(
            context,
            &task_id,
            tool_use_id.as_deref(),
            str_field(message, "description"),
        );
        let task_type = claude_task_type_from_sdk_message(message);
        let is_workflow = task_type.as_deref() == Some(CLAUDE_WORKFLOW_TASK_TYPE);
        let workflow_name = if is_workflow {
            str_field(message, "workflow_name")
                .map(js_trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        self.update_subagent_node(
            context,
            SubagentUpdate {
                task_id: task_id.clone(),
                native_task_type: task_type,
                tool_use_id,
                prompt: str_field(message, "prompt").map(str::to_owned),
                model,
                awaiting_model,
                owner_model_selection,
                effort: launch.and_then(|launch| launch.effort),
                owner_node_id,
                workflow_frame: is_workflow.then(|| message.clone()),
                workflow_name,
                title: str_field(message, "description").map(str::to_owned),
                status: "running",
                reopen: true,
                native_run_id: str_field(message, "run_id").map(str::to_owned),
                ..SubagentUpdate::default()
            },
        );
        let native_thread_id = self.live_native_thread();
        self.wakes.forget_earlier_task_frames(
            &native_thread_id,
            &task_id,
            &["task_started", "task_notification"],
        );
    }

    fn apply_task_progress(&mut self, context: &mut TurnContext, message: &Value) {
        let task_id = str_field(message, "task_id").unwrap_or_default().to_owned();
        let progress = str_field(message, "description")
            .map(js_trim)
            .unwrap_or_default()
            .to_owned();
        let is_background_task = self
            .background
            .has_task(&self.live_native_thread(), &task_id);
        let existing = self.subagents.get(&task_id);
        let prior_progress = existing
            .and_then(|subagent| subagent.task.get("progress"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let nested_step = !progress.is_empty()
            && prior_progress.as_deref() != Some(progress.as_str())
            && existing.is_none_or(|subagent| {
                subagent.workflow.is_none() && !subagent.received_streamed_step
            })
            && self.subagents.is_nested(&task_id);
        let carries_workflow_snapshot = has_claude_workflow_snapshot(message);
        let is_workflow_coordinator = existing.is_some_and(|subagent| subagent.workflow.is_some());
        if (carries_workflow_snapshot || (!progress.is_empty() && !is_workflow_coordinator))
            && !context.ignored_task_ids.contains(&task_id)
            && !is_background_task
        {
            self.update_subagent_node(
                context,
                SubagentUpdate {
                    task_id: task_id.clone(),
                    tool_use_id: str_field(message, "tool_use_id").map(str::to_owned),
                    progress: (!progress.is_empty()).then_some(progress.clone()),
                    workflow_frame: Some(message.clone()),
                    status: "running",
                    ..SubagentUpdate::default()
                },
            );
        }
        // Claude streams no messages for a nested subagent, only these descriptions.
        if nested_step && !context.ignored_task_ids.contains(&task_id) && !is_background_task {
            let now = self.now();
            self.complete_subagent_progress_step(&task_id, now);
            let Some(subagent) = self.subagents.get_mut(&task_id) else {
                return;
            };
            subagent.progress_step_count += 1;
            let native_item_id = format!(
                "{}:progress:{}",
                subagent.result_native_item_id, subagent.progress_step_count
            );
            let call = ToolCall {
                native_item_id,
                tool_name: "TaskProgress".to_owned(),
                thread_id: subagent.child_thread_id.clone(),
                run_id: None,
                root_node_id: subagent.child_root_node_id.clone(),
                classification: classify_claude_native_tool("TaskProgress"),
                input: ClaudeNativeToolInput::from_value(&json!({})),
                ordinal: 0,
                started_at: now,
                presentation: Some(crate::tool_activity_types::McpToolPresentation {
                    // Clients replace known tool titles from input; this one keeps its own.
                    title: Some(progress),
                    tool_surface: None,
                    tool_icon: None,
                    tool_source: None,
                }),
            };
            self.start_subagent_tool_call(context, &task_id, call);
        }
    }

    /// Finishes the current nested progress step, if one is running.
    fn complete_subagent_progress_step(&mut self, task_id: &str, completed_at: i64) {
        let Some(subagent) = self.subagents.get(task_id) else {
            return;
        };
        let native_item_id = format!(
            "{}:progress:{}",
            subagent.result_native_item_id, subagent.progress_step_count
        );
        let Some(index) = self
            .subagents
            .tool_calls
            .iter()
            .position(|call| call.native_item_id == native_item_id)
        else {
            return;
        };
        let call = self.subagents.tool_calls.remove(index);
        let (node, item) = build_tool_call_artifacts(
            None,
            &call,
            &ClaudeNativeToolOutput::None,
            "completed",
            completed_at,
            None,
        );
        self.emit_node(node);
        self.emit_turn_item(item);
    }

    fn apply_task_notification(&mut self, context: &mut TurnContext, message: &Value) {
        let task_id = str_field(message, "task_id").unwrap_or_default().to_owned();
        let native_thread_id = self.live_native_thread();
        let applied = str_field(message, "uuid")
            .is_some_and(|uuid| self.subagents.applied_outcomes.contains(uuid));
        if self.subagents.get(&task_id).is_none() {
            self.wakes
                .hold_outcome_behind_start(&native_thread_id, message);
        } else if !applied {
            self.wakes.forget_earlier_task_frames(
                &native_thread_id,
                &task_id,
                &["task_started", "task_progress"],
            );
        }
        let was_background_task = self
            .background
            .is_known_opaque_task(&native_thread_id, &task_id);
        let was_backgrounded_subagent = self.subagents.backgrounded_task_ids.remove(&task_id);
        if !context.continuation {
            let report = if was_background_task {
                Some(
                    self.background
                        .opaque_task_report(&native_thread_id, message),
                )
            } else {
                was_backgrounded_subagent.then(|| self.subagent_wake_report(message, None))
            };
            if let Some(report) = report {
                self.background
                    .record_wake_report(&native_thread_id, &task_id, report);
            }
        }
        self.apply_background_roster(&native_thread_id, message, Some(context));
        if was_background_task {
            self.background
                .clear_replay_tombstone(&native_thread_id, &task_id);
            return;
        }
        if !context.ignored_task_ids.contains(&task_id) && !applied {
            self.update_subagent_node(
                context,
                SubagentUpdate {
                    task_id,
                    tool_use_id: str_field(message, "tool_use_id").map(str::to_owned),
                    workflow_frame: Some(message.clone()),
                    native_outcome: Some(message.clone()),
                    result: str_field(message, "summary").map(str::to_owned),
                    status: claude_task_outcome(str_field(message, "status")),
                    ..SubagentUpdate::default()
                },
            );
        }
    }

    /// A tool result for an `Agent` launch: workflow run handles, and the result that settles
    /// the subagent. Returns `true` when the result belonged to a subagent launch.
    pub(super) fn apply_subagent_tool_result(
        &mut self,
        context: &mut TurnContext,
        tool_result: &Value,
        output: &ClaudeNativeToolOutput,
    ) -> bool {
        let tool_use_id = str_field(tool_result, "tool_use_id")
            .unwrap_or_default()
            .to_owned();
        let Some(task_id) = self.resolve_subagent_by_tool_use_id(context, &tool_use_id) else {
            return false;
        };
        let native_task_id = self
            .subagents
            .get(&task_id)
            .map(ActiveSubagent::native_task_id)
            .unwrap_or(task_id);
        let run_handles = parse_claude_workflow_run_handles(
            &claude_native_tool_output_value(output).unwrap_or(Value::Null),
        );
        if let Some(run_handles) = run_handles {
            self.update_subagent_node(
                context,
                SubagentUpdate {
                    task_id: native_task_id.clone(),
                    tool_use_id: Some(tool_use_id.clone()),
                    workflow_run_handles: Some(run_handles),
                    status: "running",
                    ..SubagentUpdate::default()
                },
            );
        }
        // Resume tool results only acknowledge delivery; only Agent launch results may settle
        // subagents. Agent tool_uses project as subagent rows and never enter toolCalls.
        if self.find_tool_call(context, &tool_use_id).is_some() {
            return false;
        }
        if !claude_tool_result_settles_subagent(tool_result, output) {
            return true;
        }
        let result = claude_subagent_result_text(output);
        self.update_subagent_node(
            context,
            SubagentUpdate {
                task_id: native_task_id,
                tool_use_id: Some(tool_use_id),
                result: (!result.is_empty()).then_some(result),
                status: if is_claude_tool_result_error(tool_result) {
                    "failed"
                } else {
                    "completed"
                },
                ..SubagentUpdate::default()
            },
        );
        true
    }

    /// Thinking and replies of an assistant frame a subagent wrote. Returns `true` when the
    /// frame carried subagent text (nothing else applies to it).
    pub(super) fn apply_subagent_assistant_output(
        &mut self,
        context: &TurnContext,
        message: &Value,
    ) -> bool {
        let Some(parent) = parent_tool_use_id_from_sdk_message(message) else {
            return false;
        };
        if str_field(message, "type") == Some("assistant") {
            let thinking: Vec<String> = message
                .get("message")
                .and_then(|inner| inner.get("content"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|block| str_field(block, "type") == Some("thinking"))
                .filter_map(|block| str_field(block, "thinking"))
                .filter(|text| !js_trim(text).is_empty())
                .map(str::to_owned)
                .collect();
            if !thinking.is_empty()
                && let Some(task_id) = self.resolve_subagent_by_tool_use_id(context, &parent)
            {
                if let Some(subagent) = self.subagents.get_mut(&task_id) {
                    subagent.received_streamed_step = true;
                }
                let now = self.now();
                self.complete_subagent_progress_step(&task_id, now);
                self.emit_subagent_thinking(&task_id, message, &thinking);
            }
        }
        let Some(text) =
            assistant_text_from_sdk_message(message).filter(|text| !text.text.is_empty())
        else {
            return false;
        };
        let Some(task_id) = self.resolve_subagent_by_tool_use_id(context, &parent) else {
            return true;
        };
        let now_ms = self.now();
        let now = iso(now_ms);
        if let Some(subagent) = self.subagents.get_mut(&task_id) {
            subagent.received_streamed_step = true;
        }
        self.complete_subagent_progress_step(&task_id, now_ms);
        let native_message_id = (str_field(message, "type") == Some("assistant"))
            .then(|| {
                message
                    .get("message")
                    .and_then(|inner| inner.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten();
        let Some(subagent) = self.subagents.get_mut(&task_id) else {
            return true;
        };
        subagent.last_assistant_text = Some(
            match (&native_message_id, &subagent.last_assistant_message_id) {
                (Some(id), Some(last)) if id == last => format!(
                    "{}\n{}",
                    subagent.last_assistant_text.as_deref().unwrap_or(""),
                    text.text
                ),
                _ => text.text.clone(),
            },
        );
        subagent.last_assistant_message_id = native_message_id;
        subagent.next_child_item_ordinal += 1;
        let ordinal = subagent.next_child_item_ordinal;
        let thread_id = subagent.child_thread_id.clone();
        let root_node_id = subagent.child_root_node_id.clone();
        self.emit_subagent_message(
            &SubagentMessage {
                native_item_id: &text.native_item_id,
                thread_id: &thread_id,
                sender_thread_id: None,
                root_node_id: &root_node_id,
                role: "assistant",
                text: &text.text,
                workflow_script: None,
                ordinal,
            },
            &now,
        );
        true
    }

    /// `emitSubagentThinking`.
    fn emit_subagent_thinking(&mut self, task_id: &str, message: &Value, thinking: &[String]) {
        let at = iso(self.now());
        let uuid = str_field(message, "uuid").unwrap_or_default().to_owned();
        for (index, text) in thinking.iter().enumerate() {
            let Some(subagent) = self.subagents.get_mut(task_id) else {
                return;
            };
            subagent.next_child_item_ordinal += 1;
            let ordinal = subagent.next_child_item_ordinal;
            let native_item_id = format!("{uuid}:thinking:{index}");
            let thread_id = subagent.child_thread_id.clone();
            let root_node_id = subagent.child_root_node_id.clone();
            self.emit_subagent_reasoning(
                &thread_id,
                &root_node_id,
                &native_item_id,
                text,
                ordinal,
                &at,
            );
        }
    }

    /// A completed thinking item of a subagent's child thread.
    pub(super) fn emit_subagent_reasoning(
        &mut self,
        thread_id: &str,
        root_node_id: &str,
        native_item_id: &str,
        text: &str,
        ordinal: u64,
        at: &str,
    ) {
        self.emit_turn_item(json!({
            "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", native_item_id]),
            "threadId": thread_id,
            "runId": null,
            "nodeId": root_node_id,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": native_ref(native_item_id, "strong"),
            "parentItemId": null,
            "ordinal": ordinal,
            "type": "reasoning",
            "title": "Thinking",
            "text": text,
            "streaming": false,
            "status": "completed",
            "startedAt": at,
            "completedAt": at,
            "updatedAt": at,
        }));
    }

    /// `startSubagentToolCall`: a call a subagent made, in its child thread.
    pub(super) fn start_subagent_tool_call(
        &mut self,
        context: &TurnContext,
        task_id: &str,
        call: ToolCall,
    ) {
        let Some(subagent) = self.subagents.get_mut(task_id) else {
            return;
        };
        subagent.next_child_item_ordinal += 1;
        let call = ToolCall {
            thread_id: subagent.child_thread_id.clone(),
            run_id: None,
            root_node_id: subagent.child_root_node_id.clone(),
            ordinal: subagent.next_child_item_ordinal,
            ..call
        };
        self.subagents.tool_calls.push(call.clone());
        let (node, item) = build_tool_call_artifacts(
            Some(context),
            &call,
            &ClaudeNativeToolOutput::None,
            "running",
            call.started_at,
            None,
        );
        self.emit_node(node);
        self.emit_turn_item(item);
    }

    /// `takeReleasableSubagentFrames`: frames held for the subagent a `task_*` frame names.
    pub(super) fn take_releasable_subagent_frames(&mut self, message: &Value) -> Vec<Value> {
        if str_field(message, "type") != Some("system")
            || !matches!(
                str_field(message, "subtype"),
                Some("task_started" | "task_progress" | "task_notification")
            )
        {
            return Vec::new();
        }
        let (Some(tool_use_id), Some(task_id)) = (
            str_field(message, "tool_use_id"),
            str_field(message, "task_id"),
        ) else {
            return Vec::new();
        };
        if self.subagents.get(task_id).is_none() {
            return Vec::new();
        }
        self.subagents
            .task_ids_by_tool_use_id
            .insert(tool_use_id.to_owned(), task_id.to_owned());
        match self
            .subagents
            .pending_frames
            .iter()
            .position(|(id, _)| id == tool_use_id)
        {
            Some(index) => self.subagents.pending_frames.remove(index).1,
            None => Vec::new(),
        }
    }

    /// Notes a nested subagent's `task_started` before routing (the idle wake gate reads it).
    pub(super) fn note_nested_subagent_task(&mut self, message: &Value) {
        if str_field(message, "type") == Some("system")
            && str_field(message, "subtype") == Some("task_started")
            && !is_claude_non_subagent_task(message)
            && message
                .get("spawn_depth")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                > 1.0
            && let Some(task_id) = str_field(message, "task_id")
        {
            self.subagents.nested_task_ids.insert(task_id.to_owned());
        }
    }

    /// The child threads of subagents that keep running past a turn that ends with `status`
    /// (`runningChildThreadIds` of `finalizeActiveTurn`).
    pub(super) fn running_child_thread_ids(
        &self,
        context: &TurnContext,
        completed: bool,
    ) -> HashSet<String> {
        let live = self.query.is_some();
        self.subagents
            .by_task_id
            .iter()
            .filter(|(_, subagent)| {
                subagent.status() == "running"
                    && (completed || (live && subagent.run_id() != Some(context.run_id.as_str())))
                    && !self.is_from_earlier_process(subagent)
            })
            .map(|(_, subagent)| subagent.child_thread_id.clone())
            .collect()
    }

    /// `endSubagentsOfClosedQuery`: subagents still running when their process exited end with
    /// it, with the outcome the wake buffer still holds, else cancelled when the process was
    /// stopped and failed otherwise.
    pub(super) fn end_subagents_of_closed_query(
        &mut self,
        context: &mut TurnContext,
        subagents: &[ClosingSubagent],
        interrupted: bool,
    ) {
        for closing in subagents {
            let outcome = closing.outcome.as_ref();
            self.update_subagent_node(
                context,
                SubagentUpdate {
                    task_id: closing.task_id.clone(),
                    status: match outcome {
                        Some(outcome) => claude_task_outcome(str_field(outcome, "status")),
                        None if interrupted => "cancelled",
                        None => "failed",
                    },
                    result: outcome
                        .and_then(|outcome| str_field(outcome, "summary"))
                        .map(str::to_owned),
                    workflow_frame: outcome.cloned(),
                    process_exited: true,
                    only_if_running_in_run: Some(closing.run_id.clone()),
                    ..SubagentUpdate::default()
                },
            );
        }
    }

    /// The running subagents a closed query ran, and what the wake buffer holds of their
    /// outcomes. Settling the query's turn can clear that buffer, so this is read before.
    pub(super) fn closing_subagents(
        &self,
        native_thread_id: &str,
        ran_here: impl Fn(&ActiveSubagent) -> bool,
    ) -> Vec<ClosingSubagent> {
        self.subagents
            .iter()
            .filter(|(_, subagent)| subagent.status() == "running" && ran_here(subagent))
            .map(|(task_id, subagent)| ClosingSubagent {
                task_id: task_id.clone(),
                run_id: subagent.run_id().map(str::to_owned),
                outcome: self.wakes.latest_task_outcome(native_thread_id, task_id),
            })
            .collect()
    }

    /// `endSubagentCallsOfClosedQuery`: calls subagents left open when the process exited.
    pub(super) fn end_subagent_calls_of_closed_query(
        &mut self,
        context: &TurnContext,
        status: &str,
    ) {
        if self.subagents.tool_calls.is_empty() {
            return;
        }
        let completed_at = self.now();
        for call in std::mem::take(&mut self.subagents.tool_calls) {
            let (node, item) = build_tool_call_artifacts(
                Some(context),
                &call,
                &ClaudeNativeToolOutput::None,
                status,
                completed_at,
                None,
            );
            self.emit_node(node);
            self.emit_turn_item(item);
        }
    }
}

/// A subagent whose process exited.
pub(super) struct ClosingSubagent {
    task_id: String,
    run_id: Option<String>,
    /// The `task_notification` still waiting in the wake buffer.
    outcome: Option<Value>,
}

/// `confirmedSubagentOutcome`.
fn confirmed_outcome(task: &Map<String, Value>) -> Option<ClaudeSubagentOutcome> {
    let text = |key: &str| task.get(key).and_then(Value::as_str);
    Some(ClaudeSubagentOutcome {
        status: match text("status")? {
            "completed" => "completed",
            "failed" => "failed",
            "cancelled" => "cancelled",
            _ => return None,
        },
        completed_at: text("completedAt")?.to_owned(),
        result: text("result").map(str::to_owned),
    })
}

/// `withWorkflowMemberThreadIds`.
pub(super) fn with_workflow_member_thread_ids(
    mut workflow: SubagentWorkflow,
    coordinator_child_thread_id: &str,
) -> SubagentWorkflow {
    for member in &mut workflow.agents {
        member.child_thread_id = Some(derive_subagent_thread_id(&format!(
            "{coordinator_child_thread_id}:agent:{}",
            member.index
        )));
    }
    workflow
}

/// `context.input.modelSelection.model`.
fn js_model(model_selection: &Value) -> Option<String> {
    model_selection
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// `settledTurnForSubagentFrame`: the completed turn a frame of one of its subagents
    /// belongs to, copied out of `settledTurnByNativeThread` until
    /// [`Self::restore_settled_turn`] writes it back.
    pub(super) fn take_settled_turn_for_subagent_frame(
        &mut self,
        native_thread_id: &str,
        message: &Value,
    ) -> Option<TurnContext> {
        let settled = self.settled_turns.get(native_thread_id)?;
        let user_results = claude_tool_result_blocks_from_user_message(message);
        let content_len = message
            .get("message")
            .and_then(|inner| inner.get("content"))
            .map_or(0, |content| match content {
                Value::Array(blocks) => blocks.len(),
                Value::String(text) => text.encode_utf16().count(),
                _ => 0,
            });
        let belongs = if str_field(message, "type") == Some("user")
            && !user_results.is_empty()
            && user_results.len() == content_len
            && user_results.iter().all(|result| {
                str_field(result, "tool_use_id").is_some_and(|id| {
                    settled.context.tool_call(id).is_some()
                        || self.subagents.find_tool_call(id).is_some()
                })
            }) {
            true
        } else {
            let parent = parent_tool_use_id_from_sdk_message(message);
            let task_id = if str_field(message, "type") == Some("system")
                && str_field(message, "subtype") == Some("task_progress")
            {
                str_field(message, "task_id").map(str::to_owned)
            } else {
                parent
                    .as_deref()
                    .and_then(|parent| self.subagents.task_ids_by_tool_use_id.get(parent))
                    .cloned()
            };
            let assistant_results = claude_tool_result_blocks_from_assistant_message(message);
            let returned: HashSet<&str> = assistant_results
                .iter()
                .chain(&user_results)
                .filter_map(|result| str_field(result, "tool_use_id"))
                .collect();
            // A subagent whose start the wake buffer still holds waits for the wake.
            let mut waits_for_wake = false;
            let mut unnamed_start = false;
            for start in self.wakes.messages(native_thread_id).filter(|entry| {
                str_field(entry, "type") == Some("system")
                    && str_field(entry, "subtype") == Some("task_started")
                    && !is_claude_non_subagent_task(entry)
            }) {
                let launch = str_field(start, "tool_use_id");
                unnamed_start |= launch.is_none();
                waits_for_wake |= (task_id.is_some()
                    && str_field(start, "task_id") == task_id.as_deref())
                    || launch.is_some_and(|launch| {
                        parent.as_deref() == Some(launch) || returned.contains(launch)
                    });
            }
            !waits_for_wake
                && match task_id {
                    None => parent.is_some(),
                    Some(task_id) => {
                        (returned.is_empty() || !unnamed_start)
                            && self
                                .subagents
                                .get(&task_id)
                                .is_some_and(|subagent| subagent.status() == "running")
                    }
                }
        };
        if !belongs {
            return None;
        }
        self.settled_turns
            .get(native_thread_id)
            .map(|settled| settled.context.as_ref().clone())
    }

    /// Puts a settled turn's context back after a late frame updated it.
    pub(super) fn restore_settled_turn(&mut self, context: TurnContext) {
        if let Some(settled) = self.settled_turns.get_mut(&context.native_thread_id)
            && settled.context.provider_turn_id == context.provider_turn_id
        {
            *settled.context = context;
        }
    }

    /// The `context === null` branch of `handleSdkMessageFrame`: a frame no turn claims.
    pub(super) fn handle_frame_without_turn(&mut self, native_thread_id: &str, message: &Value) {
        if crate::claude_background_tasks::is_claude_local_command_echo(message) {
            return;
        }
        self.apply_workflow_progress_without_turn(message);
        if str_field(message, "type") != Some("system")
            || str_field(message, "subtype") != Some("task_notification")
        {
            self.apply_background_roster(native_thread_id, message, None);
            self.buffer_wake_message(native_thread_id, message);
            return;
        }
        // Buffer wake evidence before clearing the task from the roster.
        self.buffer_wake_message(native_thread_id, message);
        self.apply_background_roster(native_thread_id, message, None);
        let task_id = str_field(message, "task_id").unwrap_or_default().to_owned();
        let Some(registered) = self.subagents.get(&task_id) else {
            return;
        };
        if !self.subagents.awaited_stops.contains(&task_id)
            && (registered.workflow.is_some()
                || self.wakes.holds_task_start(native_thread_id, &task_id))
        {
            return;
        }
        let run = registered.run_id().map(str::to_owned);
        let Some(mut context) = self
            .settled_turns
            .get(native_thread_id)
            .map(|settled| settled.context.as_ref().clone())
        else {
            return;
        };
        self.wakes
            .forget_task_frames_before_outcome(native_thread_id, &task_id, message);
        self.update_subagent_node(
            &mut context,
            SubagentUpdate {
                task_id,
                tool_use_id: str_field(message, "tool_use_id").map(str::to_owned),
                workflow_frame: Some(message.clone()),
                native_outcome: Some(message.clone()),
                result: str_field(message, "summary").map(str::to_owned),
                status: claude_task_outcome(str_field(message, "status")),
                only_if_running_in_run: Some(run),
                ..SubagentUpdate::default()
            },
        );
        self.restore_settled_turn(context);
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// A turn that ends other than completed ends the workflows it runs: cancelled, or failed
    /// with a failed turn. The caller asks the CLI to stop each (`query.stopTask`) while the
    /// query is live and not stopping.
    pub(super) fn stop_workflow_subagents(&mut self, context: &mut TurnContext, failed: bool) {
        let running: Vec<String> = self
            .subagents
            .by_task_id
            .iter()
            .filter(|(_, subagent)| {
                subagent.workflow.is_some()
                    && subagent.status() == "running"
                    && subagent.run_id() == Some(context.run_id.as_str())
            })
            .map(|(task_id, _)| task_id.clone())
            .collect();
        for task_id in running {
            if self.query.as_ref().is_some_and(|query| !query.stopping) {
                self.subagents.stop_requests.push(task_id.clone());
            }
            self.update_subagent_node(
                context,
                SubagentUpdate {
                    task_id,
                    status: if failed { "failed" } else { "cancelled" },
                    only_if_running_in_run: Some(Some(context.run_id.clone())),
                    ..SubagentUpdate::default()
                },
            );
        }
    }
}

/// An output file the caller follows, emitting what it gains as the command item's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeTaskOutputTail {
    /// The command's tool call.
    pub native_item_id: String,
    pub item_id: String,
    pub thread_id: String,
    pub session_id: String,
    pub task_id: String,
}

/// What a caller looks up in the CLI's storage before the frames that need it are handled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeSubagentLookups {
    /// Resumed subagents whose launch call is unknown (`subagentLaunchToolUseId`).
    pub launches: Vec<String>,
    /// Finished subagents whose model no frame named (`subagentModel`).
    pub models: Vec<String>,
}

impl ClaudeSubagentLookups {
    pub fn is_empty(&self) -> bool {
        self.launches.is_empty() && self.models.is_empty()
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// Asks for the output file of a foreground `local_bash` task to be followed: its command item
    /// shows what the CLI reports only once the command ends.
    fn tail_task_output(&mut self, context: &TurnContext, message: &Value, task_id: &str) {
        // Older Claude Code builds omit `is_backgrounded` on foreground calls.
        if str_field(message, "task_type") != Some("local_bash")
            || message.get("is_backgrounded") == Some(&Value::Bool(true))
        {
            return;
        }
        let Some(call) = str_field(message, "tool_use_id")
            .and_then(|id| self.find_tool_call(context, id))
            .filter(|call| call.classification.item_type == ClaudeToolItemType::CommandExecution)
        else {
            return;
        };
        self.output_tails.push(ClaudeTaskOutputTail {
            item_id: derive_id(&[
                "turn-item",
                "provider",
                CLAUDE_PROVIDER,
                "native-item",
                &call.native_item_id,
            ]),
            native_item_id: call.native_item_id,
            thread_id: call.thread_id,
            session_id: str_field(message, "session_id")
                .unwrap_or_default()
                .to_owned(),
            task_id: task_id.to_owned(),
        });
    }

    /// The task output files to follow since the last call.
    pub fn take_output_tails(&mut self) -> Vec<ClaudeTaskOutputTail> {
        std::mem::take(&mut self.output_tails)
    }

    /// The open tool calls `message` ends. The caller reads their output files a last time before
    /// it hands the message over.
    pub fn tool_calls_ended_by(&self, message: &Value) -> Vec<String> {
        if str_field(message, "type") != Some("result") {
            return claude_tool_result_blocks_from_assistant_message(message)
                .iter()
                .chain(&claude_tool_result_blocks_from_user_message(message))
                .filter_map(|result| str_field(result, "tool_use_id"))
                .map(str::to_owned)
                .collect();
        }
        let Some(context) = &self.active else {
            return Vec::new();
        };
        let running = self.running_child_thread_ids(context, true);
        context
            .tool_calls
            .iter()
            .chain(
                self.subagents
                    .tool_calls
                    .iter()
                    .filter(|call| !running.contains(&call.thread_id)),
            )
            .map(|call| call.native_item_id.clone())
            .collect()
    }

    /// The live query's native thread; frames are only handled while there is one.
    fn live_native_thread(&self) -> String {
        self.query
            .as_ref()
            .map(|query| query.native_thread_id.clone())
            .unwrap_or_default()
    }

    /// `subagentsFromEarlierProcesses.has(subagent)`.
    pub(super) fn is_from_earlier_process(&self, subagent: &ActiveSubagent) -> bool {
        self.query
            .as_ref()
            .is_some_and(|query| query.earlier_subagents.contains(&subagent.generation))
    }

    /// The running subagents the root turn waits for, by task and the tool call that runs them. A
    /// steer moves them to the background, or Claude reads it only after they end
    /// (`backgroundForegroundSubagents`).
    pub fn foreground_subagents(&self) -> Vec<(String, String)> {
        self.subagents
            .iter()
            .filter(|(task_id, subagent)| {
                subagent.status() == "running"
                    && subagent.task.get("parentNodeId").and_then(Value::as_str)
                        == Some(subagent.root_node_id.as_str())
                    && !self.is_from_earlier_process(subagent)
                    && !self.subagents.is_nested(task_id)
            })
            .filter_map(|(task_id, subagent)| {
                Some((task_id.clone(), subagent.run_tool_use_id.clone()?))
            })
            .collect()
    }

    /// Claude moved this tool call's subagent to the background.
    pub fn subagent_moved_to_background(&mut self, task_id: &str, tool_use_id: &str) {
        if self.subagents.get(task_id).is_some_and(|subagent| {
            subagent.status() == "running"
                && subagent.run_tool_use_id.as_deref() == Some(tool_use_id)
        }) {
            self.subagents
                .backgrounded_task_ids
                .insert(task_id.to_owned());
        }
    }

    /// The lookups `frames` need: with a continuation turn, the frames it replays.
    pub fn subagent_lookups<'a>(
        &'a self,
        frames: impl Iterator<Item = &'a Value>,
    ) -> ClaudeSubagentLookups {
        let mut lookups = ClaudeSubagentLookups::default();
        let mut started_calls: HashSet<String> = HashSet::new();
        let mut settles = false;
        for frame in frames {
            started_calls.extend(
                claude_tool_use_blocks_from_assistant_message(frame)
                    .iter()
                    .filter_map(|tool_use| str_field(tool_use, "id"))
                    .map(str::to_owned),
            );
            settles |= str_field(frame, "type") == Some("result");
            if str_field(frame, "type") != Some("system")
                || str_field(frame, "subtype") != Some("task_started")
                || is_claude_non_subagent_task(frame)
            {
                continue;
            }
            // Resume frames reference the launch call, but `task_started` names `SendMessage`.
            let (Some(task_id), Some(tool_use_id)) =
                (str_field(frame, "task_id"), str_field(frame, "tool_use_id"))
            else {
                continue;
            };
            let call_is_known = started_calls.contains(tool_use_id)
                || self.subagents.find_tool_call(tool_use_id).is_some()
                || self
                    .active
                    .as_ref()
                    .is_some_and(|context| context.tool_call(tool_use_id).is_some());
            if call_is_known && self.subagents.get(task_id).is_none() {
                lookups.launches.push(task_id.to_owned());
            }
        }
        if settles {
            lookups.models = self
                .subagents
                .iter()
                .filter(|(task_id, subagent)| {
                    subagent.model().is_none()
                        && (subagent.status() != "running"
                            || self.query.as_ref().is_some_and(|query| {
                                self.wakes
                                    .holds_task_outcome(&query.native_thread_id, task_id)
                            }))
                        && self
                            .active
                            .as_ref()
                            .is_none_or(|context| context.subagent_task_ids.contains(task_id))
                })
                .map(|(task_id, _)| task_id.clone())
                .collect();
        } else {
            // A nested agent definition that chooses its own model has none until its
            // transcript reports one.
            lookups.models = self
                .subagents
                .iter()
                .filter(|(task_id, subagent)| {
                    subagent.awaiting_model
                        && subagent.status() == "running"
                        && self.subagents.is_nested(task_id)
                })
                .filter(|(task_id, _)| {
                    self.active
                        .as_ref()
                        .is_none_or(|context| context.subagent_task_ids.contains(task_id))
                })
                .map(|(task_id, _)| task_id.clone())
                .collect();
        }
        lookups
    }

    /// [`Self::subagent_lookups`] for the frames a continuation turn of this native thread
    /// replays.
    pub fn buffered_subagent_lookups(&self, native_thread_id: &str) -> ClaudeSubagentLookups {
        self.subagent_lookups(self.wakes.messages(native_thread_id))
    }

    /// The folder and app thread the lookups of the frame handled next are made for.
    pub fn lookup_context(&self) -> Option<(Option<String>, String)> {
        self.active
            .as_ref()
            .map(|context| (context.cwd.clone(), context.thread_id.clone()))
    }

    /// Records a lookup's answer for the frames handled next.
    pub fn provide_subagent_launch(&mut self, task_id: &str, tool_use_id: String) {
        self.subagents
            .looked_up_launches
            .insert(task_id.to_owned(), tool_use_id);
    }

    /// Records a lookup's answer for the frames handled next.
    pub fn provide_subagent_model(&mut self, task_id: &str, model: String) {
        self.subagents
            .looked_up_models
            .insert(task_id.to_owned(), model);
    }

    /// `transcriptModel`: a `context: fork` skill, or a foreground subagent whose replies were
    /// never streamed, leaves no model on any frame; only its transcript records it.
    pub(super) fn apply_transcript_models(&mut self, context: &mut TurnContext) {
        for task_id in context.subagent_task_ids.clone() {
            let Some(model) = self.subagents.looked_up_models.remove(&task_id) else {
                continue;
            };
            let Some(status) = self
                .subagents
                .get(&task_id)
                .filter(|subagent| subagent.model().is_none())
                .map(|subagent| {
                    (
                        match subagent.status() {
                            "completed" => "completed",
                            "failed" => "failed",
                            "cancelled" => "cancelled",
                            _ => "running",
                        },
                        subagent.awaiting_model,
                    )
                })
                .filter(|(status, awaiting)| *status != "running" || *awaiting)
                .map(|(status, _)| status)
            else {
                continue;
            };
            if model == CLAUDE_SYNTHETIC_MODEL {
                continue;
            }
            let model = self.host.model_slug(&model);
            self.update_subagent_node(
                context,
                SubagentUpdate {
                    task_id,
                    model: Some(model),
                    status,
                    ..SubagentUpdate::default()
                },
            );
        }
    }

    /// `recoverResumedClaudeSubagent`: the record of a subagent an earlier session ran, settled,
    /// so the start that resumes it reopens it under its launch call.
    fn recover_resumed_subagent(
        &mut self,
        context: &mut TurnContext,
        task_id: &str,
        tool_use_id: Option<&str>,
        title: Option<&str>,
    ) {
        let Some(launch) = self.subagents.looked_up_launches.remove(task_id) else {
            return;
        };
        let Some(tool_use_id) = tool_use_id else {
            return;
        };
        if self.find_tool_call(context, tool_use_id).is_none()
            || self.subagents.get(task_id).is_some()
            || launch == tool_use_id
        {
            return;
        }
        let ids = claude_subagent_ids(context, task_id);
        let now = iso(self.now());
        let mut task = Map::new();
        for (key, value) in [
            ("id", json!(ids.node_id)),
            ("threadId", json!(context.thread_id)),
            ("runId", json!(context.run_id)),
            ("parentNodeId", json!(context.root_node_id)),
            ("origin", json!("provider_native")),
            ("createdBy", json!("agent")),
            ("driver", json!(CLAUDE_PROVIDER)),
            (
                "providerInstanceId",
                context
                    .model_selection
                    .get("instanceId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            ("providerThreadId", Value::Null),
            ("childThreadId", json!(ids.child_thread_id)),
            ("nativeTaskRef", native_ref(task_id, "strong")),
            ("prompt", json!("")),
            ("title", json!(title)),
            ("model", Value::Null),
            ("result", Value::Null),
            ("status", json!("completed")),
            ("startedAt", json!(now)),
            ("completedAt", json!(now)),
            ("updatedAt", json!(now)),
        ] {
            task.insert(key.to_owned(), value);
        }
        let subagent = ActiveSubagent {
            task,
            awaiting_model: false,
            workflow: None,
            native_task_type: None,
            root_node_id: context.root_node_id.clone(),
            child_thread_id: ids.child_thread_id,
            child_thread: None,
            child_root_node_id: ids.child_root_node_id,
            turn_item_id: ids.turn_item_id,
            turn_item_ordinal: context.resolve_item_ordinal(&format!("task:{task_id}:subagent")),
            provider_turn_id: context.provider_turn_id.clone(),
            run_tool_use_id: Some(launch.clone()),
            effort: None,
            next_child_item_ordinal: 100,
            result_native_item_id: format!("task:{task_id}:result"),
            result_item_ordinal: None,
            last_assistant_text: None,
            last_assistant_message_id: None,
            received_streamed_step: false,
            progress_step_count: 0,
            confirmed_outcome: None,
            generation: 0,
        };
        self.subagents.set(task_id, subagent);
        self.subagents
            .task_ids_by_tool_use_id
            .insert(launch, task_id.to_owned());
    }

    /// The workflow tasks the caller asks the CLI to stop, without waiting for an answer.
    pub fn take_stop_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.subagents.stop_requests)
    }

    /// The first half of `stopTask`: whether the live query runs this workflow of the app thread.
    /// The caller sends the stop request, and takes the mark back when that fails.
    pub fn begin_workflow_stop(
        &mut self,
        native_thread_id: Option<&str>,
        app_thread_id: Option<&str>,
        task_id: &str,
    ) -> bool {
        let live = self.query.as_ref().is_some_and(|query| {
            !query.stopping && Some(query.native_thread_id.as_str()) == native_thread_id
        });
        let runs = live
            && self.subagents.get(task_id).is_some_and(|subagent| {
                subagent.task.get("threadId").and_then(Value::as_str) == app_thread_id
                    && subagent.workflow.is_some()
                    && subagent.status() == "running"
                    && !self.is_from_earlier_process(subagent)
            });
        if runs {
            let now = self.now();
            self.subagents
                .workflow_stops
                .insert(task_id.to_owned(), now);
        }
        runs
    }

    pub fn forget_workflow_stop(&mut self, task_id: &str) {
        self.subagents.workflow_stops.remove(task_id);
    }

    /// The first half of `stopSubagent`. The caller of [`ClaudeSubagentStop::Requested`] sends
    /// the stop request and waits for [`Self::take_confirmed_stops`] to name the task, then calls
    /// [`Self::end_subagent_stop`].
    pub fn begin_subagent_stop(
        &mut self,
        native_thread_id: Option<&str>,
        app_thread_id: Option<&str>,
        task_id: &str,
        requested_at_ms: Option<i64>,
    ) -> ClaudeSubagentStop {
        let Some(subagent) = self.subagents.get(task_id).filter(|subagent| {
            subagent.task.get("threadId").and_then(Value::as_str) == app_thread_id
        }) else {
            return ClaudeSubagentStop::UnknownTask;
        };
        let started_at = subagent.started_at().map(str::to_owned);
        if let (Some(requested_at), Some(started_at)) = (
            requested_at_ms,
            started_at
                .as_deref()
                .and_then(ortres_shared::date_parse::date_parse),
        ) && started_at > requested_at
        {
            return ClaudeSubagentStop::Restarted;
        }
        if let Some(outcome) = &subagent.confirmed_outcome {
            return ClaudeSubagentStop::Confirmed(outcome.clone());
        }
        let owned = self
            .query
            .as_ref()
            .is_some_and(|query| Some(query.native_thread_id.as_str()) == native_thread_id)
            && !self.is_from_earlier_process(subagent);
        if !owned {
            return ClaudeSubagentStop::NoOwningQuery;
        }
        self.subagents.awaited_stops.insert(task_id.to_owned());
        ClaudeSubagentStop::Requested { started_at }
    }

    /// The outcomes that answered an awaited stop since the last call.
    pub fn take_confirmed_stops(&mut self) -> Vec<(String, ClaudeSubagentOutcome)> {
        std::mem::take(&mut self.subagents.confirmed_stops)
    }

    /// No stop of the task is awaited any more.
    pub fn end_subagent_stop(&mut self, task_id: &str) {
        self.subagents.awaited_stops.remove(task_id);
    }

    /// When the task's current run started, to tell whether an outcome is still its latest.
    pub fn subagent_started_at(&self, task_id: &str) -> Option<String> {
        self.subagents
            .get(task_id)
            .and_then(ActiveSubagent::started_at)
            .map(str::to_owned)
    }
}

/// What [`ClaudeSessionRuntime::begin_subagent_stop`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeSubagentStop {
    /// No task of that id belongs to the app thread.
    UnknownTask,
    /// The task started again after the stop was asked for.
    Restarted,
    /// The task already ended.
    Confirmed(ClaudeSubagentOutcome),
    /// No live process of the thread runs the task.
    NoOwningQuery,
    Requested {
        started_at: Option<String>,
    },
}
