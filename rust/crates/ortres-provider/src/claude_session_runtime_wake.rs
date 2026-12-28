//! Wake buffers and continuation turns (`bufferWakeMessage`, `offerWakeContinuation`,
//! `markAbsorbedWake` and the continuation branch of `startTurn` in `ClaudeAdapterV2.ts`).
//!
//! Claude can run a turn of its own while no turn of ours is active: a peer message, a
//! background task's notification, a resumed subagent. Its frames are buffered per native thread
//! and the runtime asks orchestration for a continuation turn
//! ([`ClaudeSessionRuntime::take_continuation_requests`]); the continuation turn then replays the
//! buffer as its own output. A wake that ran before our prompt was echoed is buffered the same
//! way.
//!
//! Not ported yet: wake reports and the background-work notification they make, the background
//! roster and opaque background tasks, Monitor event wakes, and retiring an offered wake that never
//! started (`clearIfCurrent`/`onRunEndedWithoutStarting`). The caller owns the deadline after
//! which a continuation whose wake never opened completes
//! ([`ClaudeSessionRuntime::complete_unopened_wake`]).

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{ClaudeSessionHost, ClaudeSessionRuntime, number_field, str_field};
use crate::claude_background_tasks::{
    is_claude_non_subagent_task, is_claude_root_turn_frame, is_claude_turn_start_message,
};
use crate::claude_result::{
    ClaudeTerminalStatus, is_claude_empty_task_notification_success, terminal_status_from_result,
};
use crate::claude_turn_usage::RuntimeTurnState;

/// A continuation turn the runtime asks orchestration to start (`continuationRequests.offer`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeContinuationRequest {
    pub thread_id: String,
    pub provider_thread_id: String,
    /// The latest task notification's summary (`buffered.detail`).
    pub detail: Option<String>,
}

/// The frames of one native thread's wake (`wakeBuffers`).
#[derive(Debug, Clone, Default)]
struct WakeBuffer {
    messages: Vec<Value>,
    detail: Option<String>,
}

/// An offered continuation (`requestedContinuations`): `end` is the result that ends its wake.
#[derive(Debug, Clone, Default)]
struct ContinuationLatch {
    end: Option<Value>,
}

/// The session's wake state.
#[derive(Debug, Default)]
pub(super) struct SessionWakes {
    buffers: HashMap<String, WakeBuffer>,
    latches: HashMap<String, ContinuationLatch>,
    /// `absorbedWakes`: a user turn's result absorbed the wake buffered behind it.
    absorbed: HashSet<String>,
    /// `lastTurnRouteByNativeThread`: `(threadId, providerThreadId)`.
    routes: HashMap<String, (String, String)>,
    requests: Vec<ClaudeContinuationRequest>,
}

impl SessionWakes {
    /// Whether the native thread's wake buffer holds the task's start.
    pub(super) fn holds_task_start(&self, native_thread_id: &str, task_id: &str) -> bool {
        self.buffers.get(native_thread_id).is_some_and(|buffer| {
            buffer
                .messages
                .iter()
                .any(|entry| is_task_frame(entry, "task_started", task_id))
        })
    }

    /// Whether the native thread's wake buffer holds the task's outcome.
    pub(super) fn holds_task_outcome(&self, native_thread_id: &str, task_id: &str) -> bool {
        self.messages(native_thread_id)
            .iter()
            .any(|entry| is_task_frame(entry, "task_notification", task_id))
    }

    /// Whether any wake buffer holds a frame of a turn.
    pub(super) fn holds_turn_output(&self) -> bool {
        self.buffers.values().any(|buffer| {
            buffer.messages.iter().any(|entry| {
                matches!(
                    str_field(entry, "type"),
                    Some("user" | "assistant" | "result")
                )
            })
        })
    }

    pub(super) fn messages(&self, native_thread_id: &str) -> &[Value] {
        self.buffers
            .get(native_thread_id)
            .map_or(&[], |buffer| buffer.messages.as_slice())
    }
}

fn is_task_frame(message: &Value, subtype: &str, task_id: &str) -> bool {
    str_field(message, "type") == Some("system")
        && str_field(message, "subtype") == Some(subtype)
        && str_field(message, "task_id") == Some(task_id)
}

fn is_ending_result(message: &Value) -> bool {
    str_field(message, "type") == Some("result")
        && !is_claude_empty_task_notification_success(message)
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// The continuation turns the runtime asked for since the last call. The caller hands each
    /// to orchestration, which starts it with a provider-created message.
    pub fn take_continuation_requests(&mut self) -> Vec<ClaudeContinuationRequest> {
        std::mem::take(&mut self.wakes.requests)
    }

    /// `clearWakeStateForNativeThread`.
    pub fn clear_wake_state(&mut self, native_thread_id: &str) {
        self.wakes.buffers.remove(native_thread_id);
        self.wakes.latches.remove(native_thread_id);
        self.wakes.absorbed.remove(native_thread_id);
    }

    /// `holdsBufferedWake` for all the native thread's buffered frames.
    // TODO(#967): wake reports of subagents.
    pub fn holds_buffered_wake(&self, native_thread_id: &str) -> bool {
        let messages = self.wakes.messages(native_thread_id);
        // A lifecycle result ends no turn, and closes the root frames before it.
        let after_lifecycle = messages
            .iter()
            .rposition(is_claude_empty_task_notification_success)
            .map_or(0, |index| index + 1);
        messages[after_lifecycle..]
            .iter()
            .any(is_claude_root_turn_frame)
            || messages.iter().any(is_ending_result)
    }

    /// `lastTurnRouteByNativeThread`, recorded when a turn starts.
    pub(super) fn remember_turn_route(
        &mut self,
        native_thread_id: &str,
        thread_id: &str,
        provider_thread_id: &str,
    ) {
        self.wakes.routes.insert(
            native_thread_id.to_owned(),
            (thread_id.to_owned(), provider_thread_id.to_owned()),
        );
    }

    /// `bufferWakeMessage`.
    pub(super) fn buffer_wake_message(&mut self, native_thread_id: &str, message: &Value) {
        let message_type = str_field(message, "type");
        let subtype = str_field(message, "subtype");
        let is_notification =
            message_type == Some("system") && subtype == Some("task_notification");
        let task_id = str_field(message, "task_id").unwrap_or_default();
        // TODO(#967): notifications of opaque background tasks the roster owes a wake.
        let is_nested_subagent_notification = is_notification && self.subagents.is_nested(task_id);
        let is_pending_subagent_notification = is_notification
            && !is_nested_subagent_notification
            && (self
                .subagents
                .get(task_id)
                .is_some_and(|subagent| subagent.task["status"] == "running")
                || self.wakes.holds_task_start(native_thread_id, task_id));
        let is_task_started = message_type == Some("system") && subtype == Some("task_started");
        let is_new_subagent_task_started = is_task_started && !is_claude_non_subagent_task(message);
        let is_known_subagent_task_started =
            is_task_started && self.subagents.get(task_id).is_some();
        // TODO(#967): a completed subagent Claude resumes on its own reopens here, and its start
        // offers a continuation.
        let is_wake_turn_start = is_claude_turn_start_message(message);
        let is_wake_evidence = is_pending_subagent_notification
            || is_nested_subagent_notification
            || is_known_subagent_task_started
            || is_new_subagent_task_started
            || is_wake_turn_start
            || matches!(
                message_type,
                Some("assistant" | "user" | "result" | "rate_limit_event")
            );
        if !is_wake_evidence {
            return;
        }
        // TODO(#967): a retired wake's latch (`retired`) and wake reports.
        let notification_summary = if is_notification {
            str_field(message, "summary")
                .filter(|summary| !summary.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        if is_claude_root_turn_frame(message) {
            self.wakes.absorbed.remove(native_thread_id);
        }
        let buffer = self
            .wakes
            .buffers
            .entry(native_thread_id.to_owned())
            .or_default();
        buffer.messages.push(message.clone());
        if notification_summary.is_some() {
            buffer.detail = notification_summary;
        }
        if is_ending_result(message)
            && let Some(latch) = self.wakes.latches.get_mut(native_thread_id)
            && latch.end.is_none()
        {
            latch.end = Some(message.clone());
        }
        // Open continuations only after root init, user, assistant, or result frames prove a wake
        // began. Background child frames can stream while the root is idle.
        let has_buffered_notification = self.wakes.messages(native_thread_id).iter().any(|entry| {
            str_field(entry, "type") == Some("system")
                && str_field(entry, "subtype") == Some("task_notification")
        });
        let is_native_opaque_wake_frame = has_buffered_notification
            && matches!(message_type, Some("assistant" | "user"))
            && message.get("parent_tool_use_id").is_none_or(Value::is_null);
        if !is_pending_subagent_notification
            && !is_native_opaque_wake_frame
            && !is_wake_turn_start
            && message_type != Some("result")
        {
            return;
        }
        self.offer_wake_continuation(native_thread_id);
    }

    /// `offerWakeContinuation`.
    fn offer_wake_continuation(&mut self, native_thread_id: &str) {
        let Some((thread_id, provider_thread_id)) =
            self.wakes.routes.get(native_thread_id).cloned()
        else {
            // `claude-wake-turn-unroutable`
            return;
        };
        if self.wakes.latches.contains_key(native_thread_id) {
            return;
        }
        let buffer = self.wakes.buffers.get(native_thread_id);
        let end = buffer.and_then(|buffer| {
            buffer
                .messages
                .iter()
                .find(|entry| is_ending_result(entry))
                .cloned()
        });
        let detail = buffer.and_then(|buffer| buffer.detail.clone());
        self.wakes
            .latches
            .insert(native_thread_id.to_owned(), ContinuationLatch { end });
        // TODO(#967): the wake reports' background-work notification.
        self.wakes.requests.push(ClaudeContinuationRequest {
            thread_id,
            provider_thread_id,
            detail,
        });
    }

    /// `markAbsorbedWake`: a user turn's result absorbs the wake whose root frames follow the
    /// buffer's last result.
    pub(super) fn mark_absorbed_wake(&mut self, native_thread_id: &str) {
        // TODO(#967): a retired latch is released here.
        let messages = self.wakes.messages(native_thread_id);
        let last_result = messages
            .iter()
            .rposition(|entry| str_field(entry, "type") == Some("result"));
        let after = last_result.map_or(0, |index| index + 1);
        if !messages[after..].iter().any(is_claude_root_turn_frame) {
            return;
        }
        let last_root = messages
            .iter()
            .rev()
            .find(|entry| is_claude_root_turn_frame(entry))
            .cloned();
        self.wakes.absorbed.insert(native_thread_id.to_owned());
        if let Some(latch) = self.wakes.latches.get_mut(native_thread_id)
            && latch.end.is_none()
        {
            latch.end = last_root;
        }
    }

    /// The continuation branch of `startTurn`, once the turn is attached: replays the wake buffer
    /// as the turn's output.
    pub(super) fn drain_wake_buffer(&mut self, native_thread_id: &str, resume: bool) {
        // TODO(#967): a Monitor event wake leaves a later wake buffered for its own continuation.
        let drained = self
            .wakes
            .buffers
            .get(native_thread_id)
            .map(|buffer| buffer.messages.clone())
            .unwrap_or_default();
        self.wakes.latches.remove(native_thread_id);
        let wake_absorbed = self.wakes.absorbed.remove(native_thread_id);
        if drained.is_empty() {
            if !resume {
                let completed_at = self.now();
                self.finalize_active_turn(RuntimeTurnState::Completed, completed_at, None, None);
            }
            return;
        }
        // Replay results last to avoid rebuffering later frames. An empty turn's result must not
        // settle a newer running turn.
        let last_result_index = drained
            .iter()
            .rposition(|entry| str_field(entry, "type") == Some("result"));
        let empty_turn_before_next_turn = last_result_index.is_some_and(|index| {
            let tail = &drained[index];
            number_field(tail, "num_turns") == Some(0.0)
                && tail.get("is_error") != Some(&Value::Bool(true))
                && terminal_status_from_result(tail, None) == ClaudeTerminalStatus::Completed
                && drained[index + 1..]
                    .iter()
                    .any(is_claude_turn_start_message)
        });
        // The CLI can append empty task successes after a failure. Filter those for replay
        // without changing the raw-tail successor guard.
        let replay_result_index = drained.iter().rposition(is_ending_result);
        let last_result = replay_result_index
            .or(last_result_index)
            .map(|index| drained[index].clone());
        // TODO(#967): opaque background-task notifications (`hasOpaqueTaskNotification`).
        for entry in &drained {
            let Some(position) = self.wakes.buffers.get(native_thread_id).and_then(|buffer| {
                buffer
                    .messages
                    .iter()
                    .position(|buffered| buffered == entry)
            }) else {
                continue;
            };
            if str_field(entry, "type") != Some("result") {
                self.handle_message(entry);
            }
            if let Some(buffer) = self.wakes.buffers.get_mut(native_thread_id) {
                // Handling can rebuffer frames; drop this entry where it is now.
                let index = if buffer.messages.get(position) == Some(entry) {
                    Some(position)
                } else {
                    buffer
                        .messages
                        .iter()
                        .position(|buffered| buffered == entry)
                };
                if let Some(index) = index {
                    buffer.messages.remove(index);
                }
                if buffer.messages.is_empty() {
                    self.wakes.buffers.remove(native_thread_id);
                }
            }
        }
        if let Some(result) = last_result.filter(|_| !empty_turn_before_next_turn) {
            self.handle_message(&result);
            return;
        }
        if wake_absorbed {
            let completed_at = self.now();
            self.finalize_active_turn(RuntimeTurnState::Completed, completed_at, None, None);
        }
    }
}
