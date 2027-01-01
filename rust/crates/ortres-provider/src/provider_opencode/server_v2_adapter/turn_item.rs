//! Port of `adapter.ts` lines 1601–2006 (part 5, #2630): compactions, retries, provider turns,
//! subagents, the roster of background tasks, and shell output.

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::replaying::{ToolResult, ordinal_of};
use super::wake::native_ref;
use super::{
    ActiveTurn, ActiveTurnFields, ImageJobStatus, OPENCODE_PROVIDER, OpenCode2Failure,
    OpenCode2Session, OrderedMap, SubagentCall, ThreadState, TrackedShellFields, TurnOwner,
    TurnRetry, TurnUsage, WorkStatus, now_iso, within,
};
use crate::adapter_event::{
    CommandOutputDelta, OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    OrchestrationV2ProviderRetry, ProviderAdapterV2Event, ProviderTurnUpdated, SubagentUpdated,
    TurnItemUpdated,
};
use crate::provider_core::server_id_allocator::derive;
use crate::provider_failure::{
    ProviderRetryTurnItemInput, RetryTurnItemStatus, make_provider_retry_turn_item,
};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_opencode::server_adapter::abort_descendants::spread;
use crate::provider_opencode::server_provider_error_message::readable_provider_error_message;

const OUTPUT_PAGE: u64 = 65_536;
const KEPT_OUTPUT: usize = 262_144;

/// `makeTurn`.
pub fn make_turn(
    owner: TurnOwner,
    provider_turn: Value,
    scope: &str,
    awaiting_start: bool,
) -> Arc<ActiveTurn> {
    let ordinal = provider_turn["ordinal"].as_u64().unwrap_or_default();
    Arc::new(ActiveTurn {
        input: owner,
        scope: scope.to_owned(),
        fields: Mutex::new(ActiveTurnFields {
            provider_turn,
            texts: OrderedMap::default(),
            answer: None,
            closing_text: None,
            tools: OrderedMap::default(),
            started_at: Default::default(),
            ordinals: Default::default(),
            next_ordinal: ordinal * 100 + 1,
            usage: TurnUsage::default(),
            started_steps: 0,
            missed_events: false,
            steps: 0,
            models: Vec::new(),
            last_step: None,
            before: None,
            compaction: None,
            compactions: 0,
            todo_plan_id: None,
            retry: None,
            interrupted: false,
            unsent: false,
            steers: Vec::new(),
            settled_inbox: Default::default(),
            taken_pages: Default::default(),
            taken_sent_messages: Default::default(),
            held_end: None,
            awaiting_start,
            used_subagents: false,
        }),
    })
}

/// `text.slice(-262144)`, without half a surrogate pair at its start.
fn kept_output(text: String) -> String {
    let mut units = 0;
    for (at, character) in text.char_indices().rev() {
        units += character.len_utf16();
        if units > KEPT_OUTPUT {
            return text[at + character.len_utf8()..].to_owned();
        }
    }
    text
}

/// The place `fetchShellOutput` reads on from, and what it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    pub cursor: u64,
    pub output: String,
}

fn same_task(left: &Value, right: &Value) -> bool {
    let child = |task: &Value| match task["kind"].as_str() {
        Some("subagent") => task["childThreadId"].clone(),
        _ => Value::Null,
    };
    left["taskId"] == right["taskId"]
        && left["description"] == right["description"]
        && left["awaited"] == right["awaited"]
        && child(left) == child(right)
}

impl OpenCode2Session {
    pub fn emit_compaction(
        &self,
        state: &Arc<ThreadState>,
        turn: &ActiveTurn,
        status: WorkStatus,
        summary: Option<&str>,
    ) {
        let Some(compaction) = turn.fields().compaction.clone() else {
            return;
        };
        let updated_at = now_iso();
        let completed_at = (status != WorkStatus::Running).then_some(updated_at.as_str());
        let base = self.item_base(
            state,
            turn,
            &compaction.native_id,
            status.as_str(),
            &compaction.started_at,
            completed_at,
            &updated_at,
        );
        let mut members = json!({
            "nodeId": turn.input.root_node_id,
            "type": "compaction",
            "driver": OPENCODE_PROVIDER,
            "title": match status {
                WorkStatus::Running => "Compacting context",
                WorkStatus::Completed => "Context compacted",
                WorkStatus::Failed => "Compaction failed",
                WorkStatus::Interrupted => "Compaction interrupted",
            },
        });
        if let Some(summary) = summary.filter(|summary| !summary.is_empty()) {
            members["summary"] = json!(summary);
        }
        self.events.turn_item(spread(&base, members));
        if status == WorkStatus::Completed {
            // The pre-compaction step would otherwise settle the turn as its newest usage.
            turn.fields().last_step = None;
            let usage = state.fields().provider_thread.get("contextUsage").cloned();
            if usage != Some(Value::Null) {
                let patch = json!({ "contextUsage": null, "updatedAt": updated_at });
                self.patch_provider_thread(state, patch);
            }
        }
        if status != WorkStatus::Running {
            turn.fields().compaction = None;
        }
    }

    pub fn emit_retry(
        &self,
        state: &ThreadState,
        turn: &ActiveTurn,
        status: WorkStatus,
        failure: Option<&OrchestrationV2ProviderFailure>,
    ) {
        let Some(retry) = turn.fields().retry.clone() else {
            return;
        };
        let provider_turn_id = turn.provider_turn_id();
        let item = make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
            id: None,
            driver: OPENCODE_PROVIDER,
            thread_id: &turn.input.thread_id,
            run_id: turn.input.run_id.as_deref(),
            node_id: Some(&turn.input.root_node_id),
            provider_thread_id: &state.provider_thread_id(),
            provider_turn_id: &provider_turn_id,
            item_ordinal: ordinal_of(turn, &format!("terminal-failure:{provider_turn_id}")),
            failure: failure.unwrap_or(&retry.failure),
            retry: &retry.retry,
            status: match status {
                WorkStatus::Running => RetryTurnItemStatus::Running,
                WorkStatus::Completed => RetryTurnItemStatus::Completed,
                WorkStatus::Failed => RetryTurnItemStatus::Failed,
                WorkStatus::Interrupted => RetryTurnItemStatus::Interrupted,
            },
            started_at: &retry.started_at,
            updated_at: &now_iso(),
        });
        self.events.turn_item(item);
    }

    /// `updateRetry`, with the `data` of a `session.retry.scheduled` event.
    pub fn update_retry(
        &self,
        state: &ThreadState,
        turn: &ActiveTurn,
        data: &Value,
        delay_ms: f64,
    ) {
        let error = &data["error"];
        let message = readable_provider_error_message(
            error["message"].as_str(),
            error["status"].as_f64(),
            error["response"]["body"].as_str(),
        );
        let class = if super::claude_usage_limit::is_usage_limit(error) {
            OrchestrationV2ProviderFailureClass::UsageLimit
        } else {
            OrchestrationV2ProviderFailureClass::ProviderError
        };
        let failure = make_provider_failure(&ProviderFailureInput {
            message: message.as_deref(),
            code: error["type"].as_str(),
            class: Some(class),
            retryable: Some(true),
            ..ProviderFailureInput::default()
        });
        let retry = OrchestrationV2ProviderRetry {
            // OpenCode counts the first request as attempt 1, so its first retry is attempt 2.
            attempt: data["attempt"]
                .as_u64()
                .unwrap_or_default()
                .saturating_sub(1)
                .max(1),
            max_attempts: None,
            retry_delay_ms: Some(delay_ms.trunc().max(0.0) as u64),
        };
        {
            let mut fields = turn.fields();
            let started_at = fields.retry.take().map(|retry| retry.started_at);
            fields.retry = Some(TurnRetry {
                retry,
                failure,
                started_at: started_at.unwrap_or_else(now_iso),
            });
        }
        self.emit_retry(state, turn, WorkStatus::Running, None);
    }

    /// `retainedRequestsOf`: a background child's question outlives its parent's turn; keep the
    /// ingestor from dismissing it.
    pub fn retained_requests_of(&self, turn: &Arc<ActiveTurn>) -> Option<Vec<String>> {
        let ids: Vec<String> = self
            .pending()
            .iter()
            .filter(|entry| Arc::ptr_eq(&entry.turn, turn))
            .map(|entry| super::text_at(&entry.request, "id"))
            .collect();
        (!ids.is_empty()).then_some(ids)
    }

    pub fn emit_provider_turn(&self, turn: &Arc<ActiveTurn>, provider_turn: Value) {
        let retained_runtime_request_ids = if provider_turn["completedAt"].is_null() {
            None
        } else {
            self.retained_requests_of(turn)
        };
        self.emit(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: OPENCODE_PROVIDER.to_owned(),
                thread_id: Some(turn.input.thread_id.clone()),
                provider_turn,
                retained_runtime_request_ids,
            },
        ));
    }

    pub fn emit_subagent(&self, call: &SubagentCall) {
        let updated_at = now_iso();
        let (turn, input) = (&call.turn, &call.turn.input);
        let fields = call.fields().clone();
        let node_id = derive::node_from_provider_item(OPENCODE_PROVIDER, &call.native_id);
        let status = fields.status.as_str();
        let completed_at = (!fields.status.is_active()).then(|| {
            fields
                .completed_at
                .clone()
                .unwrap_or_else(|| updated_at.clone())
        });
        let child_provider_thread_id = fields.child.as_ref().map(|it| it.provider_thread_id());
        let child_thread_id = fields.child.as_ref().and_then(|child| {
            let child = child.fields();
            let app_thread = &child.subagent.as_ref()?.app_thread;
            app_thread["id"].as_str().map(str::to_owned)
        });
        let own_provider_thread_id = call.state.provider_thread_id();
        let provider_turn_id = turn.provider_turn_id();
        self.events.node(json!({
            "id": node_id,
            "threadId": input.thread_id,
            "runId": input.run_id,
            "parentNodeId": input.root_node_id,
            "rootNodeId": input.root_node_id,
            "kind": "subagent",
            "status": status,
            "countsForRun": false,
            "providerThreadId": child_provider_thread_id.as_ref().unwrap_or(&own_provider_thread_id),
            "providerTurnId": provider_turn_id,
            "nativeItemRef": native_ref(&call.native_id),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": call.started_at,
            "completedAt": completed_at,
        }));
        let subagent = json!({
            "id": node_id,
            "threadId": input.thread_id,
            "runId": input.run_id,
            "parentNodeId": input.root_node_id,
            "origin": "provider_native",
            "createdBy": "agent",
            "driver": OPENCODE_PROVIDER,
            "providerInstanceId": self.instance_id,
            "providerThreadId": child_provider_thread_id,
            "childThreadId": child_thread_id,
            "nativeTaskRef": native_ref(&call.native_id),
            "prompt": fields.prompt,
            "title": fields.title,
            "model": fields.model,
            "status": status,
            "result": fields.result,
            "startedAt": call.started_at,
            "completedAt": completed_at,
            "updatedAt": updated_at,
        });
        self.emit(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
            driver: OPENCODE_PROVIDER.to_owned(),
            subagent,
        }));
        self.events.turn_item(json!({
            "id": derive::turn_item_from_provider_item(OPENCODE_PROVIDER, &call.native_id),
            "threadId": input.thread_id,
            "runId": input.run_id,
            "nodeId": node_id,
            "providerThreadId": own_provider_thread_id,
            "providerTurnId": provider_turn_id,
            "nativeItemRef": native_ref(&call.native_id),
            "parentItemId": null,
            "ordinal": call.ordinal,
            "status": status,
            "title": fields.title,
            "startedAt": call.started_at,
            "completedAt": completed_at,
            "updatedAt": updated_at,
            "type": "subagent",
            "subagentId": node_id,
            "origin": "provider_native",
            "driver": OPENCODE_PROVIDER,
            "providerInstanceId": self.instance_id,
            "childThreadId": child_thread_id,
            "prompt": fields.prompt,
            "result": fields.result,
        }));
        self.sync_roster_ancestors(&call.state);
    }

    /// The background tasks of a thread and the sessions below it.
    fn roster_of(&self, state: &Arc<ThreadState>) -> Vec<Value> {
        let mut roster = Vec::new();
        for call in self.running_calls(state) {
            let fields = call.fields().clone();
            if !fields.background {
                continue;
            }
            let mut task = json!({ "taskId": call.native_id, "kind": "subagent" });
            let title = fields.title.as_deref().map(js_trim).unwrap_or_default();
            if !title.is_empty() {
                task["description"] = json!(title);
            }
            if let Some(child) = &fields.child
                && let Some(subagent) = &child.fields().subagent
            {
                task["childThreadId"] = subagent.app_thread["id"].clone();
            }
            roster.push(task);
        }
        let sessions = self.sessions_of(state);
        for (task_id, shell) in self.shells() {
            let (running, awaited) = {
                let fields = shell.fields();
                (fields.running, fields.awaited)
            };
            if !running || !sessions.iter().any(|it| Arc::ptr_eq(it, &shell.state)) {
                continue;
            }
            let mut task =
                json!({ "taskId": task_id, "kind": "command", "description": shell.command });
            if awaited {
                task["awaited"] = json!(true);
            }
            if let Some(subagent) = &shell.state.fields().subagent {
                task["parentTaskId"] = json!(subagent.call.native_id);
            }
            roster.push(task);
        }
        for session in &sessions {
            for (task_id, job) in session.fields().image_jobs.iter() {
                if job.status == ImageJobStatus::Running {
                    roster.push(json!({
                        "taskId": task_id,
                        "kind": "background_task",
                        "description": format!("Image generation ({})", job.model),
                    }));
                }
            }
        }
        roster
    }

    pub fn sync_roster(&self, state: &Arc<ThreadState>) {
        let tasks = self.roster_of(state);
        let background = self.has_background(state);
        let unchanged = {
            let fields = state.fields();
            let current = fields.provider_thread["pendingBackgroundTasks"].as_array();
            let current = current.map_or(&[][..], Vec::as_slice);
            fields.published_background_work == Some(background)
                && current.len() == tasks.len()
                && current
                    .iter()
                    .zip(&tasks)
                    .all(|(old, new)| same_task(old, new))
        };
        if !unchanged {
            let patch = json!({ "pendingBackgroundTasks": tasks, "updatedAt": now_iso() });
            self.patch_provider_thread(state, patch);
        }
    }

    pub fn sync_roster_ancestors(&self, state: &Arc<ThreadState>) {
        let mut current = Some(Arc::clone(state));
        while let Some(state) = current {
            self.sync_roster(&state);
            current = state.parent();
        }
    }

    /// `fetchShellOutput`.
    pub fn fetch_shell_output(
        self: &Arc<Self>,
        id: &str,
        directory: &str,
        from: ShellOutput,
        settled: bool,
    ) -> BoxFuture<'static, Result<ShellOutput, OpenCode2Failure>> {
        let session = Arc::clone(self);
        let (id, directory) = (id.to_owned(), directory.to_owned());
        Box::pin(async move {
            let limit = session.timeouts.inventory;
            let read = async {
                let ShellOutput {
                    mut cursor,
                    mut output,
                } = from;
                // Bound each read and retained UI text; the native byte cursor must never use
                // string lengths.
                for _ in 0..if settled { 5 } else { 4 } {
                    let page = session
                        .client()
                        .shell_output(&id, &directory, cursor, OUTPUT_PAGE)
                        .await?;
                    output.push_str(page["output"].as_str().unwrap_or_default());
                    output = kept_output(output);
                    let previous = cursor;
                    let size = page["size"].as_u64().unwrap_or_default();
                    cursor = page["cursor"].as_u64().unwrap_or_default();
                    if cursor >= size || cursor <= previous {
                        break;
                    }
                    if settled && size - cursor > KEPT_OUTPUT as u64 {
                        cursor = size - KEPT_OUTPUT as u64;
                        output.clear();
                    }
                }
                Ok::<_, OpenCode2Failure>(ShellOutput { cursor, output })
            };
            within(limit, read).await
        })
    }

    pub fn read_shell_output(
        self: &Arc<Self>,
        id: &str,
        settled: bool,
    ) -> BoxFuture<'static, Result<(), OpenCode2Failure>> {
        let (session, id) = (Arc::clone(self), id.to_owned());
        Box::pin(async move {
            let Some(shell) = session.shell(&id) else {
                return Ok(());
            };
            let directory = shell.state.fields().directory.clone();
            let from = {
                let fields = shell.fields();
                ShellOutput {
                    cursor: fields.cursor,
                    output: fields.output.clone(),
                }
            };
            let read = session
                .fetch_shell_output(&id, &directory, from, settled)
                .await?;
            let mut fields = shell.fields();
            fields.cursor = read.cursor;
            fields.output = read.output;
            Ok(())
        })
    }

    pub fn emit_shell(&self, id: &str, status: WorkStatus, exit: Option<i64>) {
        let Some(shell) = self.shell(id) else {
            return;
        };
        let TrackedShellFields {
            output, started_at, ..
        } = shell.fields().clone();
        if let Some(launch) = &shell.launch {
            let mut metadata = json!({ "shellID": id });
            if let Some(exit) = exit {
                metadata["exit"] = json!(exit);
            }
            let result = ToolResult {
                output: Some(output),
                native_task_id: Some(id.to_owned()),
                metadata: Some(metadata),
                files: Vec::new(),
            };
            let (turn, tool_id) = (&launch.turn, launch.tool_id.as_str());
            turn.fields().tools.insert(tool_id, launch.tool.clone());
            self.emit_tool(&shell.state, turn, tool_id, status, Some(&result));
            turn.fields().tools.remove(tool_id);
        } else {
            let updated_at = now_iso();
            let completed_at = (status != WorkStatus::Running).then_some(&updated_at);
            let thread_id = shell.state.app_thread_id();
            let mut turn_item = json!({
                "id": derive::turn_item_from_provider_item(OPENCODE_PROVIDER, id),
                "threadId": thread_id.as_ref().unwrap_or(&self.input.thread_id),
                "runId": shell.recovered_run_id,
                "nodeId": null,
                "providerThreadId": shell.state.provider_thread_id(),
                "providerTurnId": null,
                "nativeItemRef": native_ref(id),
                "parentItemId": null,
                "ordinal": 0,
                "status": status.as_str(),
                "title": null,
                "startedAt": started_at.as_ref().unwrap_or(&updated_at),
                "completedAt": completed_at,
                "updatedAt": updated_at,
                "type": "command_execution",
                "input": shell.command,
                "output": output,
            });
            if let Some(exit) = exit {
                turn_item["exitCode"] = json!(exit);
            }
            self.emit(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
                driver: OPENCODE_PROVIDER.to_owned(),
                turn_item,
                session_scoped: Some(true),
            }));
        }
        shell.fields().published = true;
    }

    /// Publishes only the new bytes a poll read; the full output waits for the shell to end.
    pub fn emit_shell_delta(&self, id: &str, chunk: &str) {
        let Some(shell) = self.shell(id) else {
            return;
        };
        let thread_id = shell
            .state
            .app_thread_id()
            .unwrap_or_else(|| self.input.thread_id.clone());
        self.emit(ProviderAdapterV2Event::CommandOutputDelta(
            CommandOutputDelta {
                driver: OPENCODE_PROVIDER.to_owned(),
                thread_id,
                item_id: derive::turn_item_from_provider_item(OPENCODE_PROVIDER, id),
                chunk: chunk.to_owned(),
            },
        ));
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn keeps_the_end_of_a_long_output_in_utf16_units() {
        let long = format!("start{}", "a".repeat(KEPT_OUTPUT));
        assert_eq!(kept_output(long), "a".repeat(KEPT_OUTPUT));
        let pairs = "😀".repeat(KEPT_OUTPUT / 2);
        assert_eq!(kept_output(format!("😀{pairs}")), pairs);
        assert_eq!(kept_output("short".to_owned()), "short");
    }
}
