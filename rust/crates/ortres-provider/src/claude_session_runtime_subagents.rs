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

use super::{
    CLAUDE_PROVIDER, CLAUDE_SYNTHETIC_MODEL, ClaudeSessionHost, ClaudeSessionRuntime, ToolCall,
    TurnContext, build_tool_call_artifacts, derive_id, iso, js_trim, native_ref, str_field,
    utf16_len, utf16_prefix,
};
use crate::claude_background_tasks::{
    claude_task_type_from_sdk_message, is_claude_non_subagent_task,
};
use crate::claude_message_text::{assistant_text_from_sdk_message, normalize_claude_result_text};
use crate::claude_subagent_text::{
    claude_subagent_result_text, claude_tool_result_settles_subagent,
};
use crate::claude_tool_input::{ClaudeNativeToolInput, first_string_input_field};
use crate::claude_tool_result::{
    ClaudeNativeToolOutput, claude_native_tool_output_value,
    claude_tool_result_blocks_from_user_message, is_claude_tool_result_error,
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
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) owner_tool_use_id: Option<String>,
}

/// `ActiveClaudeSubagent`.
#[derive(Debug, Clone)]
pub(super) struct ActiveSubagent {
    /// The `OrchestrationV2Subagent` record `subagent.updated` carries.
    pub(super) task: Map<String, Value>,
    pub(super) workflow: Option<SubagentWorkflow>,
    pub(super) native_task_type: Option<String>,
    pub(super) root_node_id: String,
    pub(super) child_thread_id: String,
    /// Whether the child app thread was created (`childThread !== null`).
    pub(super) child_thread_created: bool,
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
}

impl ActiveSubagent {
    pub(super) fn status(&self) -> &str {
        self.task
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn run_id(&self) -> Option<&str> {
        self.task.get("runId").and_then(Value::as_str)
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
}

impl SessionSubagents {
    pub(super) fn get(&self, task_id: &str) -> Option<&ActiveSubagent> {
        self.by_task_id
            .iter()
            .find(|(id, _)| id == task_id)
            .map(|(_, subagent)| subagent)
    }

    fn get_mut(&mut self, task_id: &str) -> Option<&mut ActiveSubagent> {
        self.by_task_id
            .iter_mut()
            .find(|(id, _)| id == task_id)
            .map(|(_, subagent)| subagent)
    }

    fn set(&mut self, task_id: &str, subagent: ActiveSubagent) {
        match self.get_mut(task_id) {
            Some(existing) => *existing = subagent,
            None => self.by_task_id.push((task_id.to_owned(), subagent)),
        }
    }

    /// The task ids of every known subagent, oldest first.
    pub(super) fn task_ids(&self) -> Vec<String> {
        self.by_task_id.iter().map(|(id, _)| id.clone()).collect()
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

    fn pending_launch_model(&self, tool_use_id: &str) -> Option<&str> {
        self.pending_launches
            .iter()
            .find(|(id, _)| id == tool_use_id)
            .and_then(|(_, launch)| launch.model.as_deref())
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
fn make_subagent_child_thread(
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
struct SubagentMessage<'a> {
    native_item_id: &'a str,
    thread_id: &'a str,
    sender_thread_id: Option<&'a str>,
    root_node_id: &'a str,
    role: &'static str,
    text: &'a str,
    workflow_script: Option<bool>,
    ordinal: u64,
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
        let model = match requested.as_deref() {
            Some("inherit") => owner_tool_use_id
                .is_none()
                .then(|| js_model(&context.model_selection))
                .flatten(),
            Some(requested) if !requested.is_empty() => Some(self.host.model_slug(requested)),
            Some(_) | None => None,
        };
        let effort = first_string_input_field(input, &["effort"]);
        let launch = PendingLaunch {
            model: model.filter(|_| self.subagents.pending_launch_model(tool_use_id).is_none()),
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
    fn emit_subagent_message(&mut self, input: &SubagentMessage<'_>, now: &str) {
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
        let effort = match &existing {
            None => input.effort.clone(),
            Some(known) => known.effort.clone().or_else(|| {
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
            }),
        };
        let model: Value = match &input.model {
            Some(model) => json!(model),
            None => prior_task
                .as_ref()
                .and_then(|task| task.get("model"))
                .cloned()
                .unwrap_or(Value::Null),
        };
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
        if existing
            .as_ref()
            .is_none_or(|known| known.task.contains_key("modelSelection"))
        {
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
            child_thread_created: existing
                .as_ref()
                .is_some_and(|known| known.child_thread_created),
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
            } else {
                "failed"
            };
            let completed_at = self.now();
            let (open, kept): (Vec<ToolCall>, Vec<ToolCall>) =
                std::mem::take(&mut self.subagents.tool_calls)
                    .into_iter()
                    .partition(|call| call.thread_id == known.child_thread_id);
            self.subagents.tool_calls = kept;
            for call in &open {
                let (node, item) = build_tool_call_artifacts(
                    context,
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

        if !subagent.child_thread_created {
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
                        app_thread: child_thread,
                        create_only: existing.is_some().then_some(true),
                    },
                ),
            );
            subagent.child_thread_created = true;
            if let Some(registered) = self.subagents.get_mut(&task_id) {
                registered.child_thread_created = true;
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
        // TODO(#967): workflow members project as their own child threads
        // (`projectClaudeWorkflowMembers`).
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
        // TODO(#967): a confirmed outcome answers the stop that waits for it
        // (`subagentStopOutcomes`).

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
    /// retries: subagent model updates, frames held for an unknown subagent, `task_*` frames,
    /// `Agent` launches and the results that settle them. Returns `true` when the frame was
    /// held for its subagent (nothing else applies to it).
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
        // TODO(#967): `background_tasks_changed` rosters (`applyBackgroundTaskRosterMessage`).
        if message_type == Some("system") {
            match str_field(message, "subtype") {
                Some("task_started") => self.apply_task_started(context, message),
                Some("task_progress") => self.apply_task_progress(context, message),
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
                    model: Some(model),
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
            // TODO(#967): foreground `local_bash` tasks tail their output file, and the task
            // joins the background roster (`applyBackgroundTaskRosterMessage`).
            context.ignored_task_ids.insert(task_id);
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
        // Nested subagents default to their owner's model.
        let model = launch
            .as_ref()
            .and_then(|launch| launch.model.clone())
            .or_else(|| owner.and_then(|owner| owner.model().map(str::to_owned)));
        let owner_node_id = owner.map(|owner| owner.node_id().to_owned());
        if message.get("is_backgrounded") == Some(&Value::Bool(true))
            && !self.subagents.is_nested(&task_id)
        {
            self.subagents.backgrounded_task_ids.insert(task_id.clone());
        }
        // TODO(#967): a resumed subagent recovers its launch (`recoverResumedClaudeSubagent`).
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
                task_id,
                native_task_type: task_type,
                tool_use_id,
                prompt: str_field(message, "prompt").map(str::to_owned),
                model,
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
        // TODO(#967): the wake buffer forgets this task's earlier start and outcome.
    }

    fn apply_task_progress(&mut self, context: &mut TurnContext, message: &Value) {
        let task_id = str_field(message, "task_id").unwrap_or_default().to_owned();
        let progress = str_field(message, "description")
            .map(js_trim)
            .unwrap_or_default()
            .to_owned();
        // TODO(#967): tasks of the background roster are not subagents
        // (`hasPendingBackgroundTaskOnNativeThread`).
        let carries_workflow_snapshot = has_claude_workflow_snapshot(message);
        let is_workflow_coordinator = self
            .subagents
            .get(&task_id)
            .is_some_and(|subagent| subagent.workflow.is_some());
        if (carries_workflow_snapshot || (!progress.is_empty() && !is_workflow_coordinator))
            && !context.ignored_task_ids.contains(&task_id)
        {
            self.update_subagent_node(
                context,
                SubagentUpdate {
                    task_id,
                    tool_use_id: str_field(message, "tool_use_id").map(str::to_owned),
                    progress: (!progress.is_empty()).then_some(progress),
                    workflow_frame: Some(message.clone()),
                    status: "running",
                    ..SubagentUpdate::default()
                },
            );
        }
    }

    fn apply_task_notification(&mut self, context: &mut TurnContext, message: &Value) {
        let task_id = str_field(message, "task_id").unwrap_or_default().to_owned();
        // TODO(#967): an outcome whose start is still in the wake buffer waits behind it, and
        // backgrounded tasks report to the wake (`recordWakeReport`); opaque background tasks
        // (`isKnownOpaqueBackgroundTaskOnNativeThread`) and the roster are not ported yet.
        self.subagents.backgrounded_task_ids.remove(&task_id);
        let applied = str_field(message, "uuid")
            .is_some_and(|uuid| self.subagents.applied_outcomes.contains(uuid));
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
        let now = iso(self.now());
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
            let item = json!({
                "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", &native_item_id]),
                "threadId": subagent.child_thread_id,
                "runId": null,
                "nodeId": subagent.child_root_node_id,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": native_ref(&native_item_id, "strong"),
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
            });
            self.emit_turn_item(item);
        }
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
            context,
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
            })
            .map(|(_, subagent)| subagent.child_thread_id.clone())
            .collect()
    }

    /// `endSubagentsOfClosedQuery`: subagents still running when their process exited end with
    /// it, cancelled when it was stopped and failed otherwise.
    pub(super) fn end_subagents_of_closed_query(
        &mut self,
        context: &mut TurnContext,
        task_ids: &[String],
        interrupted: bool,
    ) {
        for task_id in task_ids {
            let Some(subagent) = self.subagents.get(task_id) else {
                continue;
            };
            if subagent.status() != "running" {
                continue;
            }
            let run = subagent.run_id().map(str::to_owned);
            // TODO(#967): an outcome the wake buffer still holds settles it instead.
            self.update_subagent_node(
                context,
                SubagentUpdate {
                    task_id: task_id.clone(),
                    status: if interrupted { "cancelled" } else { "failed" },
                    only_if_running_in_run: Some(run),
                    ..SubagentUpdate::default()
                },
            );
        }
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
                context,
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

/// `withWorkflowMemberThreadIds`.
fn with_workflow_member_thread_ids(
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
            // TODO(#967): a subagent whose start the wake buffer still holds waits for the wake.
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
            match task_id {
                None => parent.is_some(),
                Some(task_id) => self
                    .subagents
                    .get(&task_id)
                    .is_some_and(|subagent| subagent.status() == "running"),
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
        // TODO(#967): workflow progress without a turn (`applyWorkflowProgressWithoutTurn`) and
        // the background roster.
        // Buffer wake evidence before clearing the task from the roster.
        self.buffer_wake_message(native_thread_id, message);
        if str_field(message, "type") != Some("system")
            || str_field(message, "subtype") != Some("task_notification")
        {
            return;
        }
        let task_id = str_field(message, "task_id").unwrap_or_default().to_owned();
        let Some(registered) = self.subagents.get(&task_id) else {
            return;
        };
        // TODO(#967): a stop waiting for this outcome (`subagentStopOutcomes`) and a start the
        // wake buffer still holds decide whether it applies.
        if registered.workflow.is_some() {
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
            // TODO(#967): the stop request itself (`liveQuery.query.stopTask(taskId)`).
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
