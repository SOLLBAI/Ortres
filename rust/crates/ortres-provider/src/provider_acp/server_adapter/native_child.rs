#![allow(dead_code)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `nativeChild` to
//! `markAwaitingBackgroundHydration`: child sessions the agent runs itself, and the background
//! work that keeps a settled turn open.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    AcpNativeChildSession, AcpSubagentRef, ActiveAcpSubagent,
    acp_subagent_status_blocks_turn_settlement, acp_subagent_status_is_terminal,
};
use super::acp_mcp_call_launcher::{acp_unfinished_stop_message, text_from_unknown};
use super::acp_negotiated_flag::{
    AcpAdapterV2SubagentUpdate, AcpChildSessionStatus, AcpSubagentSessionEvent,
    AcpSubagentUpdateStatus,
};
use super::acp_session::{AcpNativeChildRef, AcpSession, AcpSessionState};
use super::acp_session_parts::{AcpAdapterParts, AcpNativeChildPart, AcpSessionRef};
use super::acp_session_scope::lock;
use super::close_agent_request::{resolve_item_ordinal, resolve_subagent_child_ordinal};
use super::node_status::{
    AcpOrderedMap, AcpProjectedToolStatus, AcpTurnEndStatus, AcpTurnRef, tool_status,
};
use super::publish_text_segment::{AcpSubagentToolUpdate, subagent_native_task_id};
use crate::acp_session_update::{AcpParsedSessionEvent, parse_session_update_event};
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::provider_core::server_subagent_projection::{
    ConversationRole, MakeSubagentConversationArtifactsInput, make_subagent_conversation_artifacts,
};

const PENDING_NATIVE_CHILD_NOTIFICATIONS: usize = 256;
const BACKGROUND_HYDRATION_TIMEOUT: Duration = Duration::from_millis(60_000);

/// `toolOutputText`.
pub fn tool_output_text(tool_call: &AcpToolCallState) -> String {
    let Some(raw_output) = tool_call.data.get("rawOutput") else {
        return String::new();
    };
    raw_output
        .as_str()
        .or_else(|| raw_output.get("text")?.as_str())
        .map(str::to_owned)
        .or_else(|| text_from_unknown(raw_output))
        .unwrap_or_default()
}

/// `setToolOutputText`.
pub fn set_tool_output_text(tool_call: &AcpToolCallState, text: &str) -> AcpToolCallState {
    let mut next = tool_call.clone();
    next.data.insert(
        "rawOutput".to_owned(),
        json!({ "type": "Text", "text": text }),
    );
    next
}

/// `appendToolOutputText`.
pub fn append_tool_output_text(
    tool_call: &AcpToolCallState,
    append_output: &str,
) -> AcpToolCallState {
    if append_output.is_empty() {
        return tool_call.clone();
    }
    set_tool_output_text(tool_call, &(tool_output_text(tool_call) + append_output))
}

/// `isMonitorEndNoticeText`: `/Monitor\s+["']?[0-9a-f-]{8,}/i` and `/ended/i`.
pub fn is_monitor_end_notice_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("ended")
        && lower.match_indices("monitor").any(|(start, word)| {
            let rest = &lower[start + word.len()..];
            let id = rest.trim_start_matches(ortres_shared::js_text::is_js_space);
            if id.len() == rest.len() {
                return false;
            }
            let id = id.strip_prefix(['"', '\'']).unwrap_or(id);
            id.bytes()
                .take_while(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'-'))
                .nth(7)
                .is_some()
        })
}

fn update_status(status: AcpChildSessionStatus) -> AcpSubagentUpdateStatus {
    match status {
        AcpChildSessionStatus::Running => AcpSubagentUpdateStatus::Running,
        AcpChildSessionStatus::Completed => AcpSubagentUpdateStatus::Completed,
        AcpChildSessionStatus::Failed => AcpSubagentUpdateStatus::Failed,
        AcpChildSessionStatus::Cancelled => AcpSubagentUpdateStatus::Cancelled,
    }
}

fn task_text(subagent: &ActiveAcpSubagent, key: &str) -> Option<String> {
    subagent.task[key].as_str().map(str::to_owned)
}

fn task_is_terminal(subagent: &AcpSubagentRef) -> bool {
    acp_subagent_status_is_terminal(lock(subagent).task["status"].as_str().unwrap_or_default())
}

fn task_blocks_settlement(subagent: &AcpSubagentRef) -> bool {
    acp_subagent_status_blocks_turn_settlement(
        lock(subagent).task["status"].as_str().unwrap_or_default(),
    )
}

fn is_open(status: Option<AcpToolCallStatus>) -> bool {
    matches!(
        tool_status(status),
        AcpProjectedToolStatus::Pending | AcpProjectedToolStatus::Running
    )
}

/// The update that restates `subagent`'s task with another status and result.
fn restated_update(
    subagent: &ActiveAcpSubagent,
    native_task_id: String,
    child_session_id: Option<String>,
    status: AcpSubagentUpdateStatus,
    result: Option<String>,
) -> AcpAdapterV2SubagentUpdate {
    AcpAdapterV2SubagentUpdate {
        native_task_id,
        prompt: task_text(subagent, "prompt").unwrap_or_default(),
        title: task_text(subagent, "title"),
        model: task_text(subagent, "model"),
        status,
        child_session_id,
        result,
        suppress_normal_tool: true,
    }
}

fn working_descendant(children: &AcpOrderedMap<AcpNativeChildRef>, session_id: &str) -> bool {
    children.iter().any(|(id, child)| {
        let mut parent = {
            let child = lock(child);
            if id == session_id || child.status != AcpChildSessionStatus::Running {
                return false;
            }
            child.parent_session_id.clone()
        };
        let mut visited = HashSet::new();
        while let Some(current) = parent {
            if current == session_id {
                return true;
            }
            parent = children
                .get(&current)
                .and_then(|child| lock(child).parent_session_id.clone());
            if !visited.insert(current) {
                return false;
            }
        }
        false
    })
}

fn child_owner(state: &AcpSessionState, session_id: &str) -> Option<AcpNativeChildRef> {
    let mut visited = HashSet::new();
    let mut session_id = session_id.to_owned();
    loop {
        let child = state.native_children.get(&session_id)?;
        let parent = {
            let current = lock(child);
            if current.subagent.is_some() {
                return Some(Arc::clone(child));
            }
            current.parent_session_id.clone()?
        };
        if !visited.insert(session_id) {
            return None;
        }
        session_id = parent;
    }
}

impl AcpSession {
    /// `nativeChild`.
    pub fn native_child(&self, session_id: &str) -> AcpNativeChildRef {
        self.with_state(|state| {
            if let Some(child) = state.native_children.get(session_id) {
                return Arc::clone(child);
            }
            let child = Arc::new(Mutex::new(AcpNativeChildSession {
                parent_session_id: None,
                status: AcpChildSessionStatus::Running,
                result: None,
                delegation_id: None,
                prompt: String::new(),
                subagent: None,
                owner: None,
                pending: Vec::new(),
            }));
            state
                .native_children
                .insert(session_id.to_owned(), Arc::clone(&child));
            child
        })
    }

    /// `setNativeChildState`.
    pub async fn set_native_child_state(
        &self,
        child: &AcpNativeChildRef,
        status: AcpChildSessionStatus,
        result: Option<String>,
    ) {
        let restarted = {
            let child = lock(child);
            (child.status != AcpChildSessionStatus::Running
                && status == AcpChildSessionStatus::Running)
                .then(|| child.subagent.clone())
                .flatten()
        };
        if let Some(subagent) = restarted {
            self.flush_subagent_assistant(&subagent).await;
            // A new execution replaces its result; live ownership transfers keep their progress.
            let mut subagent = lock(&subagent);
            subagent.task["result"] = Value::Null;
            subagent.assistant_text.clear();
            subagent.assistant_messages.clear();
            subagent.pending_assistant_messages.clear();
        }
        let mut child = lock(child);
        child.status = status;
        child.result = result;
    }

    /// `nativeChildOwner`: the nearest child, from `session_id` upwards, that has a subagent.
    pub fn native_child_owner(&self, session_id: &str) -> Option<AcpNativeChildRef> {
        self.with_state(|state| child_owner(state, session_id))
    }

    /// `hasWorkingDescendant`.
    pub fn has_working_descendant(&self, session_id: &str) -> bool {
        self.with_state(|state| working_descendant(&state.native_children, session_id))
    }

    /// `publishNativeChildStatus`.
    pub async fn publish_native_child_status(
        self: &Arc<Self>,
        child: &AcpNativeChildRef,
        status: AcpSubagentUpdateStatus,
    ) {
        let (subagent, owner) = {
            let child = lock(child);
            (child.subagent.clone(), child.owner.clone())
        };
        let (Some(subagent), Some(owner)) = (subagent, owner) else {
            return;
        };
        if acp_subagent_status_is_terminal(status.as_str()) {
            self.terminalize_subagent_tools(&subagent);
        }
        let result = lock(child).result.clone();
        let update = {
            let subagent = lock(&subagent);
            restated_update(
                &subagent,
                subagent_native_task_id(&subagent),
                subagent.child_session_id.clone(),
                status,
                result,
            )
        };
        self.emit_subagent(&owner, &update).await;
    }

    /// Publishes a stopped child's status once nothing below it works any more.
    async fn publish_settled_native_child(self: &Arc<Self>, child: &AcpNativeChildRef) -> bool {
        let (status, subagent) = {
            let child = lock(child);
            (child.status, child.subagent.clone())
        };
        let session_id = subagent.and_then(|subagent| lock(&subagent).child_session_id.clone());
        let Some(session_id) = session_id else {
            return false;
        };
        if status == AcpChildSessionStatus::Running || self.has_working_descendant(&session_id) {
            return false;
        }
        self.publish_native_child_status(child, update_status(status))
            .await;
        true
    }

    fn native_children(&self) -> Vec<(String, AcpNativeChildRef)> {
        self.with_state(|state| {
            state
                .native_children
                .iter()
                .map(|(session_id, child)| (session_id.to_owned(), Arc::clone(child)))
                .collect()
        })
    }

    /// `syncNativeChildren`.
    pub async fn sync_native_children(self: &Arc<Self>, context: &AcpTurnRef) {
        let root_session_id = self.with_state(|state| state.active_session_id.clone());
        for (session_id, child) in self.native_children() {
            if lock(&child).parent_session_id == root_session_id {
                self.sync_native_child(context, &session_id, &child).await;
            }
        }
        for (session_id, child) in self.native_children() {
            let owner = self
                .native_child_owner(&session_id)
                .and_then(|owner| lock(&owner).owner.clone());
            let projects = owner.is_some_and(|owner| {
                Arc::ptr_eq(&owner, context)
                    || lock(&owner).finalized_status == Some(AcpTurnEndStatus::Completed)
            });
            if !projects {
                continue;
            }
            let pending = std::mem::take(&mut lock(&child).pending);
            for notification in &pending {
                self.project_native_child_frame(notification).await;
            }
            self.publish_settled_native_child(&child).await;
        }
    }

    /// The first loop's body of `syncNativeChildren`: links, transfers and prompts one child of
    /// the root session.
    async fn sync_native_child(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        session_id: &str,
        child: &AcpNativeChildRef,
    ) {
        let unlinked = {
            let child = lock(child);
            child
                .delegation_id
                .clone()
                .filter(|_| child.subagent.is_none())
        };
        if let Some(delegation_id) = unlinked {
            let subagent = lock(context).subagents.get(&delegation_id).cloned();
            if let Some(subagent) = subagent {
                let result = {
                    let mut child = lock(child);
                    child.subagent = Some(Arc::clone(&subagent));
                    child.owner = Some(Arc::clone(context));
                    child.result.clone()
                };
                let update = restated_update(
                    &lock(&subagent),
                    delegation_id,
                    Some(session_id.to_owned()),
                    AcpSubagentUpdateStatus::Running,
                    result,
                );
                self.emit_subagent(context, &update).await;
            }
        }
        let (subagent, delegation_id, was_running) = {
            let child = lock(child);
            let Some(subagent) = child.subagent.clone() else {
                return;
            };
            (
                subagent,
                child.delegation_id.clone(),
                child.status == AcpChildSessionStatus::Running,
            )
        };
        let prompt_item_id = delegation_id.filter(|delegation_id| {
            lock(&subagent)
                .task
                .pointer("/nativeTaskRef/nativeId")
                .and_then(Value::as_str)
                != Some(delegation_id)
        });
        let prompt_item_id =
            prompt_item_id.map(|delegation_id| format!("{session_id}:prompt:{delegation_id}"));
        let is_unprompted =
            |item_id: &String| !lock(&subagent).child_item_ordinals.contains_key(item_id);
        let new_delegation = prompt_item_id.as_ref().is_some_and(is_unprompted);
        if new_delegation && !was_running {
            self.set_native_child_state(child, AcpChildSessionStatus::Running, None)
                .await;
        }
        let (running, owner, has_pending) = {
            let child = lock(child);
            (
                child.status == AcpChildSessionStatus::Running,
                child.owner.clone(),
                !child.pending.is_empty(),
            )
        };
        let has_native_work = running || self.has_working_descendant(session_id);
        let transferable = !owner
            .as_ref()
            .is_some_and(|owner| Arc::ptr_eq(owner, context))
            && (new_delegation
                || owner.is_none_or(|owner| {
                    lock(&owner).finalized_status != Some(AcpTurnEndStatus::Completed)
                }));
        if (has_native_work && task_is_terminal(&subagent))
            || (transferable && (has_native_work || has_pending))
        {
            self.transfer_native_child(context, session_id, child, &subagent)
                .await;
        }
        if let Some(item_id) = prompt_item_id.filter(is_unprompted) {
            self.emit_native_child_prompt(child, &subagent, &item_id);
        }
    }

    async fn transfer_native_child(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        session_id: &str,
        child: &AcpNativeChildRef,
        subagent: &AcpSubagentRef,
    ) {
        // The ownership event precedes child tools so the old run can detach first.
        {
            let mut turn = lock(context);
            lock(child).owner = Some(Arc::clone(context));
            let native_task_id = {
                let mut current = lock(subagent);
                current.task["runId"] = json!(turn.input.run_id);
                current.task["parentNodeId"] = json!(turn.input.root_node_id);
                current.task["status"] = json!("running");
                current.task["completedAt"] = Value::Null;
                current.provider_turn_id.clone_from(&turn.provider_turn_id);
                let native_task_id = subagent_native_task_id(&current);
                current.turn_item_ordinal = resolve_item_ordinal(&mut turn, &native_task_id);
                current.terminal_status_projected = false;
                native_task_id
            };
            turn.subagents.insert(native_task_id, Arc::clone(subagent));
            turn.subagents_by_session_id
                .insert(session_id.to_owned(), Arc::clone(subagent));
        }
        self.publish_native_child_status(child, AcpSubagentUpdateStatus::Running)
            .await;
        let open: Vec<(String, AcpToolCallState)> = {
            let mut current = lock(subagent);
            let current = &mut *current;
            current
                .tool_state
                .tools
                .iter()
                .filter(|(_, tool)| is_open(tool.call.status))
                .filter_map(|(key, tool)| {
                    let session_id = current.tool_session_ids.get(key)?;
                    current.tool_state.tool_updates_skipped.remove(key);
                    Some((session_id.clone(), tool.call.clone()))
                })
                .collect()
        };
        for (tool_session_id, tool) in open {
            let status = tool_status(tool.status);
            self.project_subagent_tool(
                subagent,
                &tool_session_id,
                AcpSubagentToolUpdate::Call(tool),
                Some(status),
                Some(context),
            );
        }
    }

    fn emit_native_child_prompt(
        &self,
        child: &AcpNativeChildRef,
        subagent: &AcpSubagentRef,
        native_item_id: &str,
    ) {
        let ids = self.item_ids();
        let now = self.now();
        let text = lock(child).prompt.clone();
        let mut subagent = lock(subagent);
        let ordinal = resolve_subagent_child_ordinal(&mut subagent, native_item_id);
        let artifacts =
            make_subagent_conversation_artifacts(&MakeSubagentConversationArtifactsInput {
                message_id: ids.message(native_item_id),
                sender_thread_id: task_text(&subagent, "threadId"),
                turn_item_id: ids.turn_item(native_item_id),
                thread_id: subagent.child_thread_id.clone(),
                root_node_id: subagent.child_root_node_id.clone(),
                provider_thread_id: task_text(&subagent, "providerThreadId"),
                provider_turn_id: None,
                native_item_ref: Some(json!({
                    "driver": self.driver(),
                    "nativeId": native_item_id,
                    "strength": "weak",
                })),
                role: ConversationRole::User,
                text,
                workflow_script: None,
                ordinal: i64::try_from(ordinal).unwrap_or(i64::MAX),
                now: json!(now),
            });
        self.emit_message(artifacts.message);
        self.emit_turn_item(artifacts.turn_item);
    }

    /// `projectNativeChildFrame`; `notification` is a `SessionNotification`.
    pub async fn project_native_child_frame(self: &Arc<Self>, notification: &Value) {
        let session_id = notification["sessionId"].as_str().unwrap_or_default();
        let child = self.native_child(session_id);
        let (subagent, owner) = match self.native_child_owner(session_id) {
            Some(owner) => {
                let owner = lock(&owner);
                (owner.subagent.clone(), owner.owner.clone())
            }
            None => (None, None),
        };
        let target = subagent
            .as_ref()
            .zip(owner.as_ref())
            .filter(|(subagent, owner)| {
                let stopped = {
                    let owner = lock(owner);
                    owner.finalized && owner.finalized_status != Some(AcpTurnEndStatus::Completed)
                };
                let restarted = lock(&child).status == AcpChildSessionStatus::Running
                    && task_is_terminal(subagent);
                !stopped && !restarted
            });
        let Some((subagent, owner)) = target else {
            {
                let mut child = lock(&child);
                if child.pending.len() < PENDING_NATIVE_CHILD_NOTIFICATIONS {
                    child.pending.push(notification.clone());
                }
            }
            if subagent.is_some()
                && let Some(root) = self.with_state(|state| state.active_session_id.clone())
            {
                self.parts.offer_continuation_run(self, &root).await;
            }
            return;
        };
        if !matches!(
            notification["update"]["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            self.project_subagent_notification(subagent, notification, owner)
                .await;
            return;
        }
        for event in parse_session_update_event(notification).events {
            let AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. } = event else {
                continue;
            };
            let tool = match &self.flavor().normalize_tool_call {
                Some(normalize) => normalize(&tool_call),
                None => tool_call,
            };
            self.project_subagent_tool(
                subagent,
                session_id,
                AcpSubagentToolUpdate::Call(tool),
                None,
                Some(owner),
            );
        }
    }

    /// `followNativeChild`: `true` when `notification` belonged to a child session.
    pub async fn follow_native_child(
        self: &Arc<Self>,
        notification: &Value,
        context: Option<&AcpTurnRef>,
    ) -> bool {
        let Some(extract) = &self.flavor().extract_subagent_session_event else {
            return false;
        };
        let (follows, root, loading, quarantined) = self.with_state(|state| {
            (
                state.follows_agent_work_state,
                state.active_session_id.clone(),
                state.loading_session_id.clone(),
                state.stopped_run_quarantine,
            )
        });
        if !follows {
            return false;
        }
        if let Some(event) = extract(notification) {
            if !quarantined {
                self.apply_subagent_session_event(event, context, root.as_deref())
                    .await;
            }
            return true;
        }
        let session_id = notification["sessionId"].as_str().unwrap_or_default();
        if root.as_deref() == Some(session_id) || loading.as_deref() == Some(session_id) {
            return false;
        }
        if quarantined {
            return true;
        }
        let update = &notification["update"];
        if update["sessionUpdate"] == "state_update" {
            let (status, result) = if update["state"] == "idle" {
                let stop_reason = update["stopReason"].as_str();
                let unfinished = acp_unfinished_stop_message(stop_reason);
                let status = match stop_reason {
                    Some("error") => AcpChildSessionStatus::Failed,
                    _ if unfinished.is_some() => AcpChildSessionStatus::Failed,
                    Some("cancelled") => AcpChildSessionStatus::Cancelled,
                    _ => AcpChildSessionStatus::Completed,
                };
                let message = update["error"]["message"].as_str().or(unfinished);
                (status, message.map(str::to_owned))
            } else {
                (AcpChildSessionStatus::Running, None)
            };
            let child = self.native_child(session_id);
            self.set_native_child_state(&child, status, result).await;
        }
        if let Some(context) = context {
            self.sync_native_children(context).await;
        }
        self.project_native_child_frame(notification).await;
        if let Some(owner) = self.native_child_owner(session_id) {
            self.publish_settled_native_child(&owner).await;
        }
        true
    }

    async fn apply_subagent_session_event(
        self: &Arc<Self>,
        event: AcpSubagentSessionEvent,
        context: Option<&AcpTurnRef>,
        root: Option<&str>,
    ) {
        let child_session_id = match event {
            AcpSubagentSessionEvent::State {
                child_session_id,
                parent_session_id,
                status,
                result,
            } => {
                let child = self.native_child(&child_session_id);
                lock(&child).parent_session_id = Some(parent_session_id);
                self.set_native_child_state(&child, status, result).await;
                child_session_id
            }
            AcpSubagentSessionEvent::Delegation {
                child_session_id,
                parent_session_id,
                delegation_id,
                prompt,
            } => {
                let child = self.native_child(&child_session_id);
                let mut child = lock(&child);
                if parent_session_id.is_some() {
                    child.parent_session_id = parent_session_id;
                }
                child.delegation_id = Some(delegation_id);
                child.prompt = prompt;
                child_session_id
            }
        };
        if let Some(context) = context {
            self.sync_native_children(context).await;
        }
        let Some(owner) = self.native_child_owner(&child_session_id) else {
            return;
        };
        let subagent = {
            let owner = lock(&owner);
            owner.subagent.clone().filter(|_| owner.owner.is_some())
        };
        let Some(subagent) = subagent else {
            return;
        };
        if self.publish_settled_native_child(&owner).await || !task_is_terminal(&subagent) {
            return;
        }
        match (context, root) {
            (Some(context), _) => self.sync_native_children(context).await,
            (None, Some(root)) => {
                self.parts.offer_continuation_run(self, root).await;
            }
            (None, None) => {}
        }
    }

    /// `hasDeferredBackgroundWork`.
    pub fn has_deferred_background_work(
        &self,
        context: &AcpTurnRef,
        ignore_tool: Option<&(dyn Fn(&AcpToolCallState) -> bool + Send + Sync)>,
    ) -> bool {
        let flavor = self.flavor();
        if flavor.wake_on_detached_request
            && self.with_state(|state| !state.agent_requests.is_empty())
        {
            return true;
        }
        if let Some(outlives_prompt) = &flavor.tool_outlives_prompt {
            // A tool that never started has nothing to report later.
            let running: Vec<AcpToolCallState> = lock(context)
                .tool_state
                .tools
                .values()
                .filter(|tool| tool_status(tool.call.status) == AcpProjectedToolStatus::Running)
                .map(|tool| tool.call.clone())
                .collect();
            if running.iter().any(|tool| {
                !ignore_tool.is_some_and(|ignore| ignore(tool)) && outlives_prompt(tool)
            }) {
                return true;
            }
        }
        let turn = lock(context);
        if !turn.awaiting_background_hydration.is_empty()
            || !turn.pending_injected_report.is_empty()
        {
            return true;
        }
        let waits_for_task =
            turn.tool_call_ids_by_background_task_id
                .iter()
                .any(|(task_id, tool_call_id)| {
                    // Commands are as often a dev server as a wait; only their wake follows up.
                    !turn.persistent_background_task_ids.contains(task_id)
                        && !turn.background_commands.contains_key(task_id)
                        && turn
                            .tool_state
                            .tools
                            .get(tool_call_id)
                            .is_some_and(|tool| is_open(tool.call.status))
                });
        if waits_for_task {
            return true;
        }
        // finalizeTurn idles these subagents, so waiting on them would never settle.
        if flavor.subagents_idle_on_turn_completion && flavor.subagents_outliving_prompt.is_none() {
            return false;
        }
        turn.subagents.values().any(task_blocks_settlement)
    }

    /// `idleReportedSubagents`.
    pub async fn idle_reported_subagents(self: &Arc<Self>, context: &AcpTurnRef) {
        let Some(outliving) = &self.flavor().subagents_outliving_prompt else {
            return;
        };
        let (native_thread_id, running) = {
            let turn = lock(context);
            let running: Vec<(String, AcpSubagentRef)> = turn
                .subagents
                .values()
                .filter(|subagent| task_blocks_settlement(subagent))
                .map(|subagent| {
                    (
                        subagent_native_task_id(&lock(subagent)),
                        Arc::clone(subagent),
                    )
                })
                .collect();
            (turn.native_thread_id.clone(), running)
        };
        if running.is_empty() {
            return;
        }
        let task_ids = running.iter().map(|(task_id, _)| task_id.clone()).collect();
        let at_work = outliving(native_thread_id, task_ids).await;
        if lock(context).finalized {
            return;
        }
        for (task_id, subagent) in running {
            if at_work.contains(&task_id) || !task_blocks_settlement(&subagent) {
                continue;
            }
            let update = {
                let subagent = lock(&subagent);
                restated_update(
                    &subagent,
                    task_id,
                    subagent.child_session_id.clone(),
                    AcpSubagentUpdateStatus::Idle,
                    None,
                )
            };
            self.emit_subagent(context, &update).await;
        }
    }

    /// `hasSurvivingBackgroundWork`.
    pub fn has_surviving_background_work(&self, context: &AcpTurnRef) -> bool {
        let turn = lock(context);
        turn.tool_call_ids_by_background_task_id
            .values()
            .any(|tool_call_id| {
                turn.tool_state
                    .tools
                    .get(tool_call_id)
                    .is_some_and(|tool| is_open(tool.call.status))
            })
            || turn.subagents.values().any(task_blocks_settlement)
    }

    /// `rearmDeferredFinalize`.
    pub async fn rearm_deferred_finalize(self: &Arc<Self>, context: &AcpTurnRef) {
        if !self.with_state(|state| state.defers_finalize_for_background_work) {
            return;
        }
        let waits = {
            let turn = lock(context);
            turn.prompt_settled && !turn.finalized
        };
        if waits && !self.has_deferred_background_work(context, None) {
            self.parts.schedule_deferred_finalize(self, context).await;
        }
    }

    /// `markAwaitingBackgroundHydration`: waits up to a minute for the task's output.
    pub fn mark_awaiting_background_hydration(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        task_id: &str,
    ) {
        if !lock(context)
            .awaiting_background_hydration
            .insert(task_id.to_owned())
        {
            return;
        }
        let (session, context, task_id) =
            (Arc::clone(self), Arc::clone(context), task_id.to_owned());
        self.session_scope.fork_in(async move {
            session.host.sleep(BACKGROUND_HYDRATION_TIMEOUT).await;
            let open = {
                let mut turn = lock(&context);
                if turn.finalized || !turn.awaiting_background_hydration.remove(&task_id) {
                    return;
                }
                turn.tool_call_ids_by_background_task_id
                    .get(&task_id)
                    .and_then(|tool_call_id| turn.tool_state.tools.get(tool_call_id))
                    .filter(|tool| is_open(tool.call.status))
                    .map(|tool| tool.call.clone())
            };
            if let Some(mut tool) = open {
                tool.status = Some(AcpToolCallStatus::Completed);
                session
                    .parts
                    .emit_tool(&session, &context, tool, None, None)
                    .await;
            }
            session.rearm_deferred_finalize(&context).await;
        });
    }
}

impl AcpNativeChildPart for AcpAdapterParts {
    fn has_working_descendant(&self, session: &AcpSessionRef, session_id: &str) -> bool {
        session.has_working_descendant(session_id)
    }
    fn publish_native_child_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        child: &'a AcpNativeChildRef,
        status: AcpSubagentUpdateStatus,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.publish_native_child_status(child, status))
    }
    fn sync_native_children<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.sync_native_children(context))
    }
    fn follow_native_child<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        context: Option<&'a AcpTurnRef>,
    ) -> BoxFuture<'a, bool> {
        Box::pin(session.follow_native_child(notification, context))
    }
    fn has_deferred_background_work(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        ignore_tool: Option<&(dyn Fn(&AcpToolCallState) -> bool + Send + Sync)>,
    ) -> bool {
        session.has_deferred_background_work(context, ignore_tool)
    }
    fn idle_reported_subagents<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.idle_reported_subagents(context))
    }
    fn has_surviving_background_work(&self, session: &AcpSessionRef, context: &AcpTurnRef) -> bool {
        session.has_surviving_background_work(context)
    }
    fn rearm_deferred_finalize<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.rearm_deferred_finalize(context))
    }
    fn mark_awaiting_background_hydration<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()> {
        session.mark_awaiting_background_hydration(context, task_id);
        Box::pin(std::future::ready(()))
    }
}

#[cfg(test)]
#[path = "native_child_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
