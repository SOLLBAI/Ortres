//! Wake buffers and continuation turns (`bufferWakeMessage`, `offerWakeContinuation`,
//! `retireOfferedWake`, `markAbsorbedWake` and the continuation branch of `startTurn` in
//! `ClaudeAdapterV2.ts`).
//!
//! Claude can run a turn of its own while no turn of ours is active: a peer message, a
//! background task's notification, a Monitor event, a resumed subagent. Its frames are buffered
//! per native thread and the runtime asks orchestration for a continuation turn
//! ([`ClaudeSessionRuntime::take_continuation_requests`]); the continuation turn then replays the
//! buffer as its own output. A wake that ran before our prompt was echoed is buffered the same
//! way.
//!
//! A continuation that never starts is retired ([`ClaudeSessionRuntime::retire_offered_wake`]):
//! what it would have shown is dropped. The caller owns the deadline after which a continuation
//! whose wake never opened completes ([`ClaudeSessionRuntime::complete_unopened_wake`]).

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::background::notification_outcome;
use super::{ClaudeSessionHost, ClaudeSessionRuntime, iso, number_field, str_field};
use crate::claude_background_tasks::{
    is_claude_non_subagent_task, is_claude_root_turn_frame, is_claude_turn_start_message,
};
use crate::claude_result::{
    ClaudeTerminalStatus, is_claude_empty_task_notification_success,
    is_claude_task_notification_origin_result, terminal_status_from_result,
};
use crate::claude_subagent_text::{
    claude_settled_subagent_tool_use_ids, claude_wake_buffer_detail,
};
use crate::claude_tool_result::parent_tool_use_id_from_sdk_message;
use crate::claude_turn_usage::RuntimeTurnState;
use crate::server_notification::{
    BackgroundWorkReport, NotificationOutcome, background_work_notification,
};

/// A continuation turn the runtime asks orchestration to start (`continuationRequests.offer`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeContinuationRequest {
    pub thread_id: String,
    pub provider_thread_id: String,
    /// The latest task notification's summary (`buffered.detail`).
    pub detail: Option<String>,
    /// What the wake reports (`backgroundWorkNotification`).
    pub notification: Option<Value>,
    /// Names the offer to [`ClaudeSessionRuntime::retire_offered_wake`].
    pub native_thread_id: String,
    pub token: u64,
}

/// A frame of a wake. Frames are told apart by `id`: Claude can send equal ones.
#[derive(Debug, Clone)]
pub(super) struct BufferedFrame {
    id: u64,
    pub(super) message: Value,
    /// When a `result` arrived: a gateway's relative reset counts from then, not from its replay.
    arrived_at: Option<i64>,
    /// A turn start while a Monitor runs that no scheduled wakeup explains. A Monitor event wakes
    /// Claude with a bare turn and no notification.
    monitor_event_start: bool,
}

/// The frames of one native thread's wake (`wakeBuffers`).
#[derive(Debug, Clone, Default)]
struct WakeBuffer {
    frames: Vec<BufferedFrame>,
    detail: Option<String>,
}

/// A cancelled wake that has not ended. Claude may never open an unopened one, so a later task's
/// notification releases it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetiredWake {
    Unopened,
    Opened,
}

/// The offered wake's last frame: its result, or the last frame a user turn absorbed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WakeEnd {
    frame_id: u64,
    is_result: bool,
}

/// An offered continuation (`requestedContinuations`).
#[derive(Debug, Clone)]
struct ContinuationLatch {
    token: u64,
    end: Option<WakeEnd>,
    /// Set for a cancelled wake, whose root frames are dropped until it ends.
    retired: Option<RetiredWake>,
    /// Offered as Monitor progress, which starts no delegated follow-up.
    monitor_event: bool,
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
    next_id: u64,
    /// The buffered frame a continuation turn handles now.
    replaying: Option<u64>,
    /// When the buffered result a continuation turn handles now arrived.
    pub(super) replayed_result_arrival: Option<i64>,
    /// `possibleScheduledWakeStarts`, for the frame handled now.
    pub(super) possible_scheduled_start: bool,
}

impl SessionWakes {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn frames(&self, native_thread_id: &str) -> &[BufferedFrame] {
        self.buffers
            .get(native_thread_id)
            .map_or(&[], |buffer| buffer.frames.as_slice())
    }

    /// The native thread's buffered messages, oldest first.
    pub(super) fn messages(&self, native_thread_id: &str) -> impl Iterator<Item = &Value> {
        self.frames(native_thread_id)
            .iter()
            .map(|frame| &frame.message)
    }

    pub(super) fn has_latch(&self, native_thread_id: &str) -> bool {
        self.latches.contains_key(native_thread_id)
    }

    /// Whether the native thread's wake buffer holds the task's start.
    pub(super) fn holds_task_start(&self, native_thread_id: &str, task_id: &str) -> bool {
        self.messages(native_thread_id)
            .any(|entry| is_task_frame(entry, "task_started", task_id))
    }

    /// Whether the native thread's wake buffer holds the task's outcome.
    pub(super) fn holds_task_outcome(&self, native_thread_id: &str, task_id: &str) -> bool {
        self.messages(native_thread_id)
            .any(|entry| is_task_frame(entry, "task_notification", task_id))
    }

    /// The task's latest buffered start or outcome, when it is an outcome.
    pub(super) fn latest_task_outcome(
        &self,
        native_thread_id: &str,
        task_id: &str,
    ) -> Option<Value> {
        self.frames(native_thread_id)
            .iter()
            .rev()
            .map(|frame| &frame.message)
            .find(|entry| {
                is_task_frame(entry, "task_started", task_id)
                    || is_task_frame(entry, "task_notification", task_id)
            })
            .filter(|entry| str_field(entry, "subtype") == Some("task_notification"))
            .cloned()
    }

    pub(super) fn buffered_notification_task_ids(&self, native_thread_id: &str) -> HashSet<String> {
        self.messages(native_thread_id)
            .filter(|entry| is_system_frame(entry, "task_notification"))
            .filter_map(|entry| str_field(entry, "task_id"))
            .map(str::to_owned)
            .collect()
    }

    /// Whether any wake buffer holds a frame of a turn.
    pub(super) fn holds_turn_output(&self) -> bool {
        self.buffers.values().any(|buffer| {
            buffer.frames.iter().any(|frame| {
                matches!(
                    str_field(&frame.message, "type"),
                    Some("user" | "assistant" | "result")
                )
            })
        })
    }

    /// The index of the frame a continuation turn handles now, while it is still buffered.
    fn replay_index(&self, native_thread_id: &str) -> Option<usize> {
        let id = self.replaying?;
        self.frames(native_thread_id)
            .iter()
            .position(|frame| frame.id == id)
    }

    /// Drops the task's buffered frames of these subtypes that precede the frame handled now.
    pub(super) fn forget_earlier_task_frames(
        &mut self,
        native_thread_id: &str,
        task_id: &str,
        subtypes: &[&str],
    ) {
        let before = self.replay_index(native_thread_id).unwrap_or(usize::MAX);
        self.forget_task_frames(native_thread_id, task_id, subtypes, before);
    }

    /// `discardBufferedSubagentStarts` for an outcome that was just buffered itself: everything of
    /// the task before it goes.
    pub(super) fn forget_task_frames_before_outcome(
        &mut self,
        native_thread_id: &str,
        task_id: &str,
        outcome: &Value,
    ) {
        let before = self
            .frames(native_thread_id)
            .iter()
            .rposition(|frame| frame.message == *outcome)
            .unwrap_or(usize::MAX);
        self.forget_task_frames(
            native_thread_id,
            task_id,
            &["task_started", "task_progress"],
            before,
        );
    }

    fn forget_task_frames(
        &mut self,
        native_thread_id: &str,
        task_id: &str,
        subtypes: &[&str],
        before: usize,
    ) {
        let Some(buffer) = self.buffers.get_mut(native_thread_id) else {
            return;
        };
        let mut index = 0;
        buffer.frames.retain(|frame| {
            let earlier = index < before;
            index += 1;
            !(earlier
                && subtypes
                    .iter()
                    .any(|subtype| is_task_frame(&frame.message, subtype, task_id)))
        });
    }

    /// A task whose start still waits for the next continuation has no node to finish yet; its
    /// outcome waits behind that start.
    pub(super) fn hold_outcome_behind_start(&mut self, native_thread_id: &str, message: &Value) {
        let task_id = str_field(message, "task_id").unwrap_or_default();
        if self.replay_index(native_thread_id).is_some()
            || !self.holds_task_start(native_thread_id, task_id)
        {
            return;
        }
        let id = self.next_id();
        if let Some(buffer) = self.buffers.get_mut(native_thread_id) {
            buffer.frames.push(BufferedFrame {
                id,
                message: message.clone(),
                arrived_at: None,
                monitor_event_start: false,
            });
        }
    }
}

fn is_system_frame(message: &Value, subtype: &str) -> bool {
    str_field(message, "type") == Some("system") && str_field(message, "subtype") == Some(subtype)
}

fn is_task_frame(message: &Value, subtype: &str, task_id: &str) -> bool {
    is_system_frame(message, subtype) && str_field(message, "task_id") == Some(task_id)
}

fn is_result(message: &Value) -> bool {
    str_field(message, "type") == Some("result")
}

fn is_ending_result(message: &Value) -> bool {
    is_result(message) && !is_claude_empty_task_notification_success(message)
}

/// The frames after the last lifecycle result, which ends no turn and closes the root frames
/// before it.
fn after_lifecycle_result(frames: &[BufferedFrame]) -> &[BufferedFrame] {
    let start = frames
        .iter()
        .rposition(|frame| is_claude_empty_task_notification_success(&frame.message))
        .map_or(0, |index| index + 1);
    &frames[start..]
}

/// `isClaudeMonitorEventWake`: the buffer's first wake is a Monitor event. Its result, once known,
/// is a task notification's.
fn is_monitor_event_wake(frames: &[BufferedFrame]) -> bool {
    let Some(start) = frames
        .iter()
        .position(|frame| is_claude_turn_start_message(&frame.message))
    else {
        return false;
    };
    frames[start].monitor_event_start
        && frames[start + 1..]
            .iter()
            .find(|frame| is_ending_result(&frame.message))
            .is_none_or(|frame| is_claude_task_notification_origin_result(&frame.message))
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// The continuation turns the runtime asked for since the last call. The caller hands each
    /// to orchestration, which starts it with a provider-created message.
    pub fn take_continuation_requests(&mut self) -> Vec<ClaudeContinuationRequest> {
        std::mem::take(&mut self.wakes.requests)
    }

    /// `clearWakeStateForNativeThread`.
    pub fn clear_wake_state(&mut self, native_thread_id: &str) {
        self.background.take_wake_reports(native_thread_id);
        self.wakes.buffers.remove(native_thread_id);
        self.wakes.latches.remove(native_thread_id);
        self.wakes.absorbed.remove(native_thread_id);
    }

    /// `holdsBufferedWake` for all the native thread's buffered frames.
    pub fn holds_buffered_wake(&self, native_thread_id: &str) -> bool {
        self.frames_hold_wake(native_thread_id, self.wakes.frames(native_thread_id))
    }

    /// `holdsBufferedWake`.
    fn frames_hold_wake(&self, native_thread_id: &str, frames: &[BufferedFrame]) -> bool {
        after_lifecycle_result(frames)
            .iter()
            .any(|frame| is_claude_root_turn_frame(&frame.message))
            || frames.iter().any(|frame| {
                is_ending_result(&frame.message)
                    || (is_system_frame(&frame.message, "task_notification")
                        && str_field(&frame.message, "task_id").is_some_and(|task_id| {
                            self.background.reports_subagent(native_thread_id, task_id)
                        }))
            })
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

    /// A completed subagent that Claude resumes on its own (under its launch call, unlike
    /// `SendMessage`) has no live run left to show it while the root is idle; only a continuation
    /// does. Reopens the subagent and returns whether that is the case.
    fn reopen_resumed_subagent(&mut self, message: &Value) -> bool {
        let task_id = str_field(message, "task_id").unwrap_or_default();
        let Some(mut subagent) = self
            .subagents
            .get(task_id)
            .filter(|subagent| subagent.status() != "running")
            .cloned()
        else {
            return false;
        };
        let now = json!(iso(self.now()));
        let resumed = subagent.run_tool_use_id.is_some()
            && subagent.run_tool_use_id.as_deref() == str_field(message, "tool_use_id");
        subagent.confirmed_outcome = None;
        if let Some(run_id) = str_field(message, "run_id") {
            subagent.result_native_item_id = format!("task:{task_id}:result:{run_id}");
        }
        subagent.result_item_ordinal = None;
        let task: &mut Map<String, Value> = &mut subagent.task;
        task.remove("progress");
        for (key, value) in [
            ("status", json!("running")),
            ("result", Value::Null),
            ("startedAt", now.clone()),
            ("completedAt", Value::Null),
            ("updatedAt", now),
        ] {
            task.insert(key.to_owned(), value);
        }
        self.subagents.set(task_id, subagent);
        resumed
    }

    /// The report of a finished subagent the root did not wait for.
    pub(super) fn subagent_wake_report(
        &self,
        message: &Value,
        started_title: Option<String>,
    ) -> BackgroundWorkReport {
        let registered = str_field(message, "task_id").and_then(|id| self.subagents.get(id));
        BackgroundWorkReport {
            kind: "subagent".to_owned(),
            label: registered
                .and_then(|subagent| str_field_of(&subagent.task, "title"))
                .or(started_title),
            child_thread_id: registered.map(|subagent| subagent.child_thread_id.clone()),
            exit_code: None,
            outcome: notification_outcome(str_field(message, "status")),
        }
    }

    /// `bufferWakeMessage`.
    pub(super) fn buffer_wake_message(&mut self, native_thread_id: &str, message: &Value) {
        let possible_scheduled_start = std::mem::take(&mut self.wakes.possible_scheduled_start);
        let message_type = str_field(message, "type");
        let is_notification = is_system_frame(message, "task_notification");
        let task_id = str_field(message, "task_id").unwrap_or_default();
        let is_pending_task_notification =
            is_notification && self.background.is_wake_eligible(native_thread_id, task_id);
        let is_nested_subagent_notification =
            is_notification && !is_pending_task_notification && self.subagents.is_nested(task_id);
        let is_pending_subagent_notification = is_notification
            && !is_pending_task_notification
            && !is_nested_subagent_notification
            && (self
                .subagents
                .get(task_id)
                .is_some_and(|subagent| subagent.status() == "running")
                || self.wakes.holds_task_start(native_thread_id, task_id));
        let is_task_started = is_system_frame(message, "task_started");
        // A start must reach the continuation before child frames can find their owner.
        let is_new_subagent_task_started = is_task_started && !is_claude_non_subagent_task(message);
        let is_known_subagent_task_started =
            is_task_started && self.subagents.get(task_id).is_some();
        let is_resumed_subagent_task_started =
            is_known_subagent_task_started && self.reopen_resumed_subagent(message);
        let is_wake_turn_start = is_claude_turn_start_message(message);
        let is_wake_evidence = is_pending_task_notification
            || is_pending_subagent_notification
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
        let is_root_frame = is_claude_root_turn_frame(message);
        let retired = self
            .wakes
            .latches
            .get(native_thread_id)
            .and_then(|latch| latch.retired);
        if retired == Some(RetiredWake::Unopened)
            && (is_pending_task_notification || is_pending_subagent_notification)
        {
            self.wakes.latches.remove(native_thread_id);
        } else if retired.is_some()
            && (is_root_frame || matches!(message_type, Some("result" | "rate_limit_event")))
        {
            if is_claude_empty_task_notification_success(message) {
                self.set_retired_latch(native_thread_id, RetiredWake::Unopened);
            } else if message_type == Some("result") {
                self.wakes.latches.remove(native_thread_id);
                self.offer_buffered_wake(native_thread_id);
            } else if is_root_frame {
                self.set_retired_latch(native_thread_id, RetiredWake::Opened);
                self.drop_settled_subagents(
                    native_thread_id,
                    &claude_settled_subagent_tool_use_ids(std::slice::from_ref(message)),
                );
            }
            return;
        }
        if is_pending_task_notification {
            let report = self
                .background
                .opaque_task_report(native_thread_id, message);
            self.background
                .record_wake_report(native_thread_id, task_id, report);
        } else if is_pending_subagent_notification {
            let started_title = self
                .wakes
                .messages(native_thread_id)
                .find(|entry| is_task_frame(entry, "task_started", task_id))
                .and_then(|entry| str_field(entry, "description"))
                .map(str::to_owned);
            let report = self.subagent_wake_report(message, started_title);
            self.background
                .record_wake_report(native_thread_id, task_id, report);
        }
        let arrived_at = is_result(message).then(|| self.now());
        if is_root_frame {
            self.wakes.absorbed.remove(native_thread_id);
        }
        let id = self.wakes.next_id();
        let monitor_event_start = is_wake_turn_start
            && !possible_scheduled_start
            && self.background.has_running_monitor(native_thread_id);
        let buffer = self
            .wakes
            .buffers
            .entry(native_thread_id.to_owned())
            .or_default();
        buffer.frames.push(BufferedFrame {
            id,
            message: message.clone(),
            arrived_at,
            monitor_event_start,
        });
        if is_notification
            && let Some(summary) =
                str_field(message, "summary").filter(|summary| !summary.is_empty())
        {
            buffer.detail = Some(summary.to_owned());
        }
        if is_pending_task_notification {
            self.background
                .consume_wake_eligibility(native_thread_id, task_id);
        }
        if is_ending_result(message)
            && let Some(latch) = self.wakes.latches.get_mut(native_thread_id)
            && latch.end.is_none()
        {
            latch.end = Some(WakeEnd {
                frame_id: id,
                is_result: true,
            });
        }
        // Open continuations only after root init, user, assistant, or result frames prove a wake
        // began. Background child frames can stream while the root is idle.
        let is_native_opaque_wake_frame = matches!(message_type, Some("assistant" | "user"))
            && parent_tool_use_id_from_sdk_message(message).is_none()
            && self
                .wakes
                .messages(native_thread_id)
                .any(|entry| is_system_frame(entry, "task_notification"));
        if is_pending_subagent_notification
            || is_resumed_subagent_task_started
            || is_native_opaque_wake_frame
            || is_wake_turn_start
            || message_type == Some("result")
        {
            self.offer_wake_continuation(native_thread_id);
        }
    }

    /// `offerWakeContinuation`. Returns whether a continuation is offered now, or already was.
    pub(super) fn offer_wake_continuation(&mut self, native_thread_id: &str) -> bool {
        let Some((thread_id, provider_thread_id)) =
            self.wakes.routes.get(native_thread_id).cloned()
        else {
            // `claude-wake-turn-unroutable`
            return false;
        };
        if self.wakes.has_latch(native_thread_id) {
            return true;
        }
        let frames = self.wakes.frames(native_thread_id);
        // A recorded report names finished work, which outranks Monitor progress.
        let monitor_event =
            !self.background.has_wake_reports(native_thread_id) && is_monitor_event_wake(frames);
        let end = frames
            .iter()
            .find(|frame| is_ending_result(&frame.message))
            .map(|frame| WakeEnd {
                frame_id: frame.id,
                is_result: true,
            });
        let detail = self
            .wakes
            .buffers
            .get(native_thread_id)
            .and_then(|buffer| buffer.detail.clone());
        let token = self.wakes.next_id();
        self.wakes.latches.insert(
            native_thread_id.to_owned(),
            ContinuationLatch {
                token,
                end,
                retired: None,
                monitor_event,
            },
        );
        let reports = self.background.take_wake_reports(native_thread_id);
        let notification = if monitor_event {
            background_work_notification(&[BackgroundWorkReport {
                kind: "monitor".to_owned(),
                label: None,
                child_thread_id: None,
                exit_code: None,
                outcome: NotificationOutcome::Updated,
            }])
        } else {
            background_work_notification(&reports)
        };
        self.wakes.requests.push(ClaudeContinuationRequest {
            thread_id,
            provider_thread_id,
            detail,
            notification,
            native_thread_id: native_thread_id.to_owned(),
            token,
        });
        true
    }

    /// `retireOfferedWake`: drops what the unstarted continuation `token` names would have shown.
    /// Starts of subagents still running stay, because later child frames and notifications
    /// resolve their owner from them. A process reset can clear and offer the thread's wake again,
    /// so an outdated token retires nothing.
    pub fn retire_offered_wake(&mut self, native_thread_id: &str, token: u64) {
        let Some(latch) = self
            .wakes
            .latches
            .get(native_thread_id)
            .filter(|latch| latch.token == token)
            .cloned()
        else {
            return;
        };
        let frames = self.wakes.frames(native_thread_id);
        let retired_len = match latch.end {
            None => frames.len(),
            Some(end) => frames
                .iter()
                .position(|frame| frame.id == end.frame_id)
                .map_or(0, |index| index + 1),
        };
        let (retired, later) = frames.split_at(retired_len);
        let retired_messages: Vec<Value> =
            retired.iter().map(|frame| frame.message.clone()).collect();
        let retired_task_ids: HashSet<String> = retired_messages
            .iter()
            .filter(|entry| is_system_frame(entry, "task_notification"))
            .filter_map(|entry| str_field(entry, "task_id"))
            .map(str::to_owned)
            .collect();
        let settled = claude_settled_subagent_tool_use_ids(&retired_messages);
        let opened = after_lifecycle_result(retired)
            .iter()
            .any(|frame| is_claude_root_turn_frame(&frame.message));
        let kept: Vec<BufferedFrame> = retired
            .iter()
            .filter(|frame| {
                is_system_frame(&frame.message, "task_started")
                    && str_field(&frame.message, "task_id")
                        .is_none_or(|task_id| !retired_task_ids.contains(task_id))
                    && str_field(&frame.message, "tool_use_id")
                        .is_none_or(|tool_use_id| !settled.contains(tool_use_id))
            })
            .chain(later)
            .cloned()
            .collect();
        self.replace_wake_buffer(native_thread_id, kept, &retired_task_ids);
        for task_id in &retired_task_ids {
            self.background
                .forget_reported_task(native_thread_id, task_id);
        }
        if let Some(provider_thread) = self.last_provider_thread.get(native_thread_id).cloned() {
            self.emit_provider_thread_roster(native_thread_id, provider_thread, None);
        }
        if latch.end.is_none() {
            self.set_retired_latch(
                native_thread_id,
                if opened {
                    RetiredWake::Opened
                } else {
                    RetiredWake::Unopened
                },
            );
            return;
        }
        self.wakes.latches.remove(native_thread_id);
        self.wakes.absorbed.remove(native_thread_id);
        self.offer_buffered_wake(native_thread_id);
    }

    fn set_retired_latch(&mut self, native_thread_id: &str, retired: RetiredWake) {
        if let Some(latch) = self.wakes.latches.get_mut(native_thread_id) {
            latch.retired = Some(retired);
        }
    }

    /// `replaceWakeBuffer`.
    fn replace_wake_buffer(
        &mut self,
        native_thread_id: &str,
        frames: Vec<BufferedFrame>,
        dropped_task_ids: &HashSet<String>,
    ) {
        if frames.is_empty() {
            self.wakes.buffers.remove(native_thread_id);
        } else {
            let messages: Vec<Value> = frames.iter().map(|frame| frame.message.clone()).collect();
            let detail = claude_wake_buffer_detail(&messages);
            self.wakes
                .buffers
                .insert(native_thread_id.to_owned(), WakeBuffer { frames, detail });
        }
        self.background
            .drop_wake_reports(native_thread_id, dropped_task_ids);
    }

    /// A retired wake's dropped tool results still settle the subagents it kept for later frames.
    fn drop_settled_subagents(&mut self, native_thread_id: &str, settled: &BTreeSet<String>) {
        if settled.is_empty() {
            return;
        }
        let frames = self.wakes.frames(native_thread_id);
        let settled_task_ids: HashSet<String> = frames
            .iter()
            .map(|frame| &frame.message)
            .filter(|entry| {
                is_system_frame(entry, "task_started")
                    && str_field(entry, "tool_use_id").is_some_and(|id| settled.contains(id))
            })
            .filter_map(|entry| str_field(entry, "task_id"))
            .map(str::to_owned)
            .collect();
        let kept: Vec<BufferedFrame> = frames
            .iter()
            .filter(|frame| {
                parent_tool_use_id_from_sdk_message(&frame.message)
                    .is_none_or(|parent| !settled.contains(&parent))
                    && !(str_field(&frame.message, "type") == Some("system")
                        && str_field(&frame.message, "task_id")
                            .is_some_and(|task_id| settled_task_ids.contains(task_id)))
            })
            .cloned()
            .collect();
        if kept.len() != frames.len() {
            self.replace_wake_buffer(native_thread_id, kept, &settled_task_ids);
        }
    }

    /// `offerBufferedWake`: after a retired wake releases its latch, a wake buffered behind it has
    /// had no offer of its own.
    fn offer_buffered_wake(&mut self, native_thread_id: &str) {
        if self.holds_buffered_wake(native_thread_id) {
            self.offer_wake_continuation(native_thread_id);
        }
    }

    /// `markAbsorbedWake`: Claude runs one root turn at a time, so a user turn's result also ends
    /// a wake turn it folded in. The continuation replays that wake's buffered frames but gets no
    /// result of its own.
    pub(super) fn mark_absorbed_wake(&mut self, native_thread_id: &str) {
        if self
            .wakes
            .latches
            .get(native_thread_id)
            .is_some_and(|latch| latch.retired.is_some())
        {
            self.wakes.latches.remove(native_thread_id);
            return;
        }
        let frames = self.wakes.frames(native_thread_id);
        let after = frames
            .iter()
            .rposition(|frame| is_result(&frame.message))
            .map_or(0, |index| index + 1);
        let Some(last_root) = frames[after..]
            .iter()
            .rev()
            .find(|frame| is_claude_root_turn_frame(&frame.message))
            .map(|frame| frame.id)
        else {
            return;
        };
        self.wakes.absorbed.insert(native_thread_id.to_owned());
        if let Some(latch) = self.wakes.latches.get_mut(native_thread_id)
            && latch.end.is_none()
        {
            latch.end = Some(WakeEnd {
                frame_id: last_root,
                is_result: false,
            });
        }
    }

    /// The continuation branch of `startTurn`, once the turn is attached: replays the wake buffer
    /// as the turn's output.
    pub(super) fn drain_wake_buffer(&mut self, native_thread_id: &str, resume: bool) {
        let buffered = self.wakes.frames(native_thread_id);
        let latch = self.wakes.latches.get(native_thread_id).cloned();
        // This run carries the Monitor tag, which starts no delegated follow-up, so a wake buffered
        // behind the Monitor event is left for a continuation of its own.
        let split = latch
            .as_ref()
            .filter(|latch| latch.monitor_event)
            .and_then(|latch| latch.end)
            .and_then(|end| {
                let index = buffered.iter().position(|frame| frame.id == end.frame_id)?;
                self.frames_hold_wake(native_thread_id, &buffered[index + 1..])
                    .then_some((index, end))
            });
        let drained: Vec<BufferedFrame> = match split {
            Some((index, _)) => buffered[..=index].to_vec(),
            None => buffered.to_vec(),
        };
        self.wakes.latches.remove(native_thread_id);
        // A root frame clears the absorbed marker, so behind a split it is the later wake's and
        // stays; the split wake was absorbed when its end is not a result.
        let wake_absorbed = match split {
            Some((_, end)) => !end.is_result,
            None => self.wakes.absorbed.remove(native_thread_id),
        };
        if drained.is_empty() {
            if !resume && !self.has_held_permissions(native_thread_id) {
                let completed_at = self.now();
                self.finalize_active_turn(RuntimeTurnState::Completed, completed_at, None, None);
            }
            return;
        }
        // Replay results last to avoid rebuffering later frames. An empty turn's result must not
        // settle a newer running turn.
        let last_result_index = drained.iter().rposition(|frame| is_result(&frame.message));
        let empty_turn_before_next_turn = last_result_index.is_some_and(|index| {
            let tail = &drained[index].message;
            number_field(tail, "num_turns") == Some(0.0)
                && tail.get("is_error") != Some(&Value::Bool(true))
                && terminal_status_from_result(tail, None) == ClaudeTerminalStatus::Completed
                && drained[index + 1..]
                    .iter()
                    .any(|frame| is_claude_turn_start_message(&frame.message))
        });
        // The CLI can append empty task successes after a failure. Filter those for replay
        // without changing the raw-tail successor guard.
        let last_result = drained
            .iter()
            .rposition(|frame| is_ending_result(&frame.message))
            .or(last_result_index)
            .map(|index| drained[index].clone());
        let has_opaque_task_notification = drained.iter().any(|frame| {
            is_system_frame(&frame.message, "task_notification")
                && str_field(&frame.message, "task_id").is_some_and(|task_id| {
                    self.background
                        .has_replay_tombstone(native_thread_id, task_id)
                })
        });
        for frame in &drained {
            let still_buffered = |wakes: &SessionWakes| {
                wakes
                    .frames(native_thread_id)
                    .iter()
                    .position(|buffered| buffered.id == frame.id)
            };
            if still_buffered(&self.wakes).is_none() {
                continue;
            }
            if !is_result(&frame.message) {
                self.wakes.replaying = Some(frame.id);
                self.handle_message(&frame.message);
                self.wakes.replaying = None;
            }
            if let Some(index) = still_buffered(&self.wakes)
                && let Some(buffer) = self.wakes.buffers.get_mut(native_thread_id)
            {
                buffer.frames.remove(index);
                if buffer.frames.is_empty() {
                    self.wakes.buffers.remove(native_thread_id);
                }
            }
        }
        if let Some(result) = last_result.filter(|_| !empty_turn_before_next_turn) {
            self.wakes.replayed_result_arrival = result.arrived_at;
            self.handle_message(&result.message);
            self.wakes.replayed_result_arrival = None;
        } else if wake_absorbed
            || (has_opaque_task_notification
                && self
                    .active
                    .as_ref()
                    .is_some_and(|context| !context.native_wake_started))
        {
            let completed_at = self.now();
            self.finalize_active_turn(RuntimeTurnState::Completed, completed_at, None, None);
        } else {
            return;
        }
        if split.is_some() {
            self.offer_buffered_wake(native_thread_id);
        }
    }
}

fn str_field_of(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_owned)
}
