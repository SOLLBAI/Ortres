//! Background work of a native thread: the roster of opaque tasks (`local_bash`), Monitors, the
//! agent's scheduled wakeup, and what finished work owes the agent a wake
//! (`applyBackgroundTaskRosterMessage`, `trackClaudeMonitorCalls`, `trackClaudeScheduledWakeup`,
//! `owedWakeTasksForNativeThread`, `resetBackgroundTaskStateForNativeThreadProcess` and the wake
//! reports in `ClaudeAdapterV2.ts`).
//!
//! Wake eligibility is kept apart from the roster: an empty `background_tasks_changed` can precede
//! the notification that reports the task's end. The first idle notification consumes it and leaves
//! a tombstone, so a duplicate cannot buffer the wake again.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::{
    CLAUDE_PROVIDER, ClaudeSessionHost, ClaudeSessionRuntime, TurnContext, derive_id, goal_json,
    iso, js_trim, str_field,
};
use crate::adapter_event::{BackgroundWorkLost, ProviderAdapterV2Event};
use crate::claude_background_tasks::{
    CLAUDE_SCHEDULED_WAKEUP_EARLY_FIRE_MARGIN_MS, ClaudeSessionCron, PendingBackgroundTask,
    PendingBackgroundTaskKind, claude_pending_background_task,
    claude_pending_background_tasks_from_roster, claude_scheduled_wakeup_task,
    claude_session_cron_task, claude_session_crons_from_value, claude_task_type_from_sdk_message,
    is_claude_background_tasks_changed_message, is_claude_non_subagent_task, is_claude_sleep_timer,
    is_claude_turn_start_message, parse_claude_background_task_entry,
};
use crate::claude_result::is_claude_task_notification_origin_result;
use crate::claude_tool_input::{ClaudeToolItemType, first_string_input_field};
use crate::claude_tool_result::{
    claude_tool_result_blocks_from_assistant_message, claude_tool_result_blocks_from_user_message,
    claude_tool_use_blocks_from_assistant_message,
};
use crate::server_notification::{BackgroundWorkReport, NotificationOutcome};

/// How many ended tasks and task-to-tool-call links are remembered.
const REMEMBERED_TASK_CAP: usize = 64;

type TaskIdSets = HashMap<String, HashSet<String>>;

/// A task a `Monitor` call started.
#[derive(Debug, Clone)]
struct MonitorTask {
    tool_use_id: String,
    native_thread_id: String,
}

/// A report of finished work a wake has not named yet, and the user turn it came in.
#[derive(Debug, Clone)]
struct WakeReport {
    task_id: String,
    report: BackgroundWorkReport,
    turn: u64,
}

/// The session's background work, by native thread.
#[derive(Debug, Default)]
pub(super) struct SessionBackground {
    /// Insertion-ordered rosters; a thread without tasks has none.
    rosters: HashMap<String, Vec<PendingBackgroundTask>>,
    awaited: TaskIdSets,
    wake_eligible: TaskIdSets,
    replay_tombstones: TaskIdSets,
    /// `lastKnownOpaqueTasks`, oldest first.
    last_known: Vec<PendingBackgroundTask>,
    /// `toolUseIdsByTaskId`, oldest first.
    tool_use_ids: Vec<(String, String)>,
    monitor_calls: HashSet<String>,
    monitor_tasks: HashMap<String, MonitorTask>,
    schedule_wakeup_calls: HashSet<String>,
    /// When Claude starts its scheduled turn, in milliseconds since 1970.
    scheduled_wakeups: HashMap<String, f64>,
    /// CronCreate and /loop jobs of each native thread's process; each Stop hook replaces the list.
    session_crons: HashMap<String, Vec<ClaudeSessionCron>>,
    /// Native threads whose current turn Claude started by itself inside the early-fire margin.
    possible_early_wakes: HashSet<String>,
    user_turns: HashMap<String, u64>,
    reports: HashMap<String, Vec<WakeReport>>,
}

fn has_task_id(sets: &TaskIdSets, native_thread_id: &str, task_id: &str) -> bool {
    sets.get(native_thread_id)
        .is_some_and(|task_ids| task_ids.contains(task_id))
}

fn add_task_id(sets: &mut TaskIdSets, native_thread_id: &str, task_id: &str) {
    sets.entry(native_thread_id.to_owned())
        .or_default()
        .insert(task_id.to_owned());
}

fn clear_task_id(sets: &mut TaskIdSets, native_thread_id: &str, task_id: &str) {
    if let Some(task_ids) = sets.get_mut(native_thread_id) {
        task_ids.remove(task_id);
        if task_ids.is_empty() {
            sets.remove(native_thread_id);
        }
    }
}

/// `{ ...previous, ...task }`.
fn merged_task(
    previous: Option<&PendingBackgroundTask>,
    task: PendingBackgroundTask,
) -> PendingBackgroundTask {
    let Some(previous) = previous.cloned() else {
        return task;
    };
    PendingBackgroundTask {
        command: task.command.or(previous.command),
        item_id: task.item_id.or(previous.item_id),
        source_thread_id: task.source_thread_id.or(previous.source_thread_id),
        task_id: task.task_id,
        description: task.description.or(previous.description),
        parent_task_id: task.parent_task_id.or(previous.parent_task_id),
        native_item_id: task.native_item_id.or(previous.native_item_id),
        awaited: task.awaited.or(previous.awaited),
        kind: task.kind,
    }
}

/// The outcome a wake report names for a `task_notification`'s status.
pub(super) fn notification_outcome(status: Option<&str>) -> NotificationOutcome {
    match status {
        Some("completed") => NotificationOutcome::Completed,
        Some("stopped") => NotificationOutcome::Cancelled,
        _ => NotificationOutcome::Failed,
    }
}

impl SessionBackground {
    pub(super) fn roster(&self, native_thread_id: &str) -> &[PendingBackgroundTask] {
        self.rosters
            .get(native_thread_id)
            .map_or(&[], Vec::as_slice)
    }

    /// Whether any native thread has roster tasks.
    pub(super) fn has_any_roster(&self) -> bool {
        self.rosters.values().any(|roster| !roster.is_empty())
    }

    pub(super) fn has_any_scheduled_wakeup(&self) -> bool {
        !self.scheduled_wakeups.is_empty()
    }

    pub(super) fn has_scheduled_wakeup(&self, native_thread_id: &str) -> bool {
        self.scheduled_wakeups.contains_key(native_thread_id)
    }

    pub(super) fn has_any_session_cron(&self) -> bool {
        !self.session_crons.is_empty()
    }

    pub(super) fn has_session_cron(&self, native_thread_id: &str) -> bool {
        self.session_crons.contains_key(native_thread_id)
    }

    fn set_session_crons(&mut self, native_thread_id: &str, crons: Vec<ClaudeSessionCron>) {
        if crons.is_empty() {
            self.session_crons.remove(native_thread_id);
        } else {
            self.session_crons
                .insert(native_thread_id.to_owned(), crons);
        }
    }

    /// `hasPendingBackgroundTaskOnNativeThread`.
    pub(super) fn has_task(&self, native_thread_id: &str, task_id: &str) -> bool {
        self.roster(native_thread_id)
            .iter()
            .any(|task| task.task_id == task_id)
    }

    /// `isWakeEligibleOpaqueBackgroundTaskOnNativeThread`.
    pub(super) fn is_wake_eligible(&self, native_thread_id: &str, task_id: &str) -> bool {
        has_task_id(&self.wake_eligible, native_thread_id, task_id)
    }

    pub(super) fn has_replay_tombstone(&self, native_thread_id: &str, task_id: &str) -> bool {
        has_task_id(&self.replay_tombstones, native_thread_id, task_id)
    }

    /// `isKnownOpaqueBackgroundTaskOnNativeThread`.
    pub(super) fn is_known_opaque_task(&self, native_thread_id: &str, task_id: &str) -> bool {
        self.has_task(native_thread_id, task_id)
            || self.is_wake_eligible(native_thread_id, task_id)
            || self.has_replay_tombstone(native_thread_id, task_id)
    }

    /// `consumeWakeEligibilityForBufferedNotification`.
    pub(super) fn consume_wake_eligibility(&mut self, native_thread_id: &str, task_id: &str) {
        clear_task_id(&mut self.wake_eligible, native_thread_id, task_id);
        add_task_id(&mut self.replay_tombstones, native_thread_id, task_id);
    }

    /// `clearOpaqueBackgroundTaskReplayTombstone`.
    pub(super) fn clear_replay_tombstone(&mut self, native_thread_id: &str, task_id: &str) {
        clear_task_id(&mut self.replay_tombstones, native_thread_id, task_id);
    }

    /// What a retired wake leaves of the tasks it reported: nothing.
    pub(super) fn forget_reported_task(&mut self, native_thread_id: &str, task_id: &str) {
        self.clear_task(native_thread_id, task_id);
        clear_task_id(&mut self.wake_eligible, native_thread_id, task_id);
        self.clear_replay_tombstone(native_thread_id, task_id);
        self.monitor_tasks.remove(task_id);
    }

    /// `hasRunningClaudeMonitor`.
    pub(super) fn has_running_monitor(&self, native_thread_id: &str) -> bool {
        self.monitor_tasks
            .values()
            .any(|task| task.native_thread_id == native_thread_id)
    }

    /// `trackClaudeMonitorCalls`. Idle-wake Monitors report tasks before replaying their calls.
    fn track_monitor_calls(&mut self, message: &Value) {
        for tool_use in claude_tool_use_blocks_from_assistant_message(message) {
            if str_field(&tool_use, "name") != Some("Monitor") {
                continue;
            }
            if let Some(id) = str_field(&tool_use, "id")
                && !self
                    .monitor_tasks
                    .values()
                    .any(|task| task.tool_use_id == id)
            {
                self.monitor_calls.insert(id.to_owned());
            }
        }
        for tool_result in claude_tool_result_blocks_from_assistant_message(message)
            .iter()
            .chain(&claude_tool_result_blocks_from_user_message(message))
        {
            if let Some(id) = str_field(tool_result, "tool_use_id") {
                self.monitor_calls.remove(id);
            }
        }
    }

    /// `isClaudeMonitorTask`: whether a `Monitor` call started the task, which links the two.
    fn is_monitor_task(
        &mut self,
        native_thread_id: &str,
        task_id: &str,
        tool_use_id: Option<&str>,
    ) -> bool {
        if self.monitor_tasks.contains_key(task_id) {
            return true;
        }
        let Some(tool_use_id) = tool_use_id.filter(|id| self.monitor_calls.contains(*id)) else {
            return false;
        };
        self.monitor_calls.remove(tool_use_id);
        self.monitor_tasks.insert(
            task_id.to_owned(),
            MonitorTask {
                tool_use_id: tool_use_id.to_owned(),
                native_thread_id: native_thread_id.to_owned(),
            },
        );
        true
    }

    /// `trackClaudeScheduledWakeup`. Returns whether a due or nearly due wakeup may have started
    /// the turn this frame opens.
    fn track_scheduled_wakeup(
        &mut self,
        native_thread_id: &str,
        message: &Value,
        now: i64,
        has_active_turn: bool,
    ) -> bool {
        if is_claude_turn_start_message(message) {
            let Some(scheduled_for) = self.scheduled_wakeups.get(native_thread_id).copied() else {
                return false;
            };
            let now = now as f64;
            let in_margin =
                now >= scheduled_for - CLAUDE_SCHEDULED_WAKEUP_EARLY_FIRE_MARGIN_MS as f64;
            if now >= scheduled_for {
                self.scheduled_wakeups.remove(native_thread_id);
            } else if !has_active_turn && in_margin {
                self.possible_early_wakes
                    .insert(native_thread_id.to_owned());
            }
            return in_margin;
        }
        // A task notification also starts a turn by itself, so an early turn is the wake only when
        // its result is not a task notification's.
        if str_field(message, "type") == Some("result") {
            if self.possible_early_wakes.remove(native_thread_id)
                && !is_claude_task_notification_origin_result(message)
            {
                self.scheduled_wakeups.remove(native_thread_id);
            }
            return false;
        }
        for tool_use in claude_tool_use_blocks_from_assistant_message(message) {
            if str_field(&tool_use, "name") == Some("ScheduleWakeup")
                && let Some(id) = str_field(&tool_use, "id")
            {
                self.schedule_wakeup_calls.insert(id.to_owned());
            }
        }
        if str_field(message, "type") != Some("user") {
            return false;
        }
        let returned = claude_tool_result_blocks_from_user_message(message)
            .iter()
            .filter_map(|tool_result| str_field(tool_result, "tool_use_id"))
            .filter(|id| self.schedule_wakeup_calls.remove(*id))
            .count();
        if returned == 0 {
            return false;
        }
        let scheduled_for = (returned == 1)
            .then(|| {
                message
                    .get("tool_use_result")
                    .and_then(|result| result.get("scheduledFor"))
                    .and_then(Value::as_f64)
            })
            .flatten()
            .filter(|scheduled_for| *scheduled_for > 0.0);
        // `stop: true` reports 0. A failed call also clears: losing the hold early is recoverable,
        // a hold that outlives its wakeup is not.
        self.possible_early_wakes.remove(native_thread_id);
        match scheduled_for {
            Some(scheduled_for) => {
                self.scheduled_wakeups
                    .insert(native_thread_id.to_owned(), scheduled_for);
            }
            None => {
                self.scheduled_wakeups.remove(native_thread_id);
            }
        }
        false
    }

    /// `publishedPendingBackgroundTasks`.
    fn published_tasks(&self, native_thread_id: &str) -> Vec<Value> {
        let mut tasks = self.roster_with_awaited(native_thread_id);
        if self.has_scheduled_wakeup(native_thread_id) {
            tasks.push(claude_scheduled_wakeup_task());
        }
        if let Some(crons) = self.session_crons.get(native_thread_id) {
            tasks.extend(crons.iter().map(claude_session_cron_task));
        }
        tasks
            .iter()
            .filter_map(|task| serde_json::to_value(task).ok())
            .collect()
    }

    fn roster_with_awaited(&self, native_thread_id: &str) -> Vec<PendingBackgroundTask> {
        claude_pending_background_tasks_from_roster(
            self.roster(native_thread_id),
            self.awaited
                .get(native_thread_id)
                .unwrap_or(&HashSet::new()),
        )
    }

    fn remember_opaque_task(&mut self, task: &PendingBackgroundTask) {
        match self
            .last_known
            .iter_mut()
            .find(|known| known.task_id == task.task_id)
        {
            Some(known) => *known = task.clone(),
            None => self.last_known.push(task.clone()),
        }
        if self.last_known.len() > REMEMBERED_TASK_CAP {
            self.last_known.remove(0);
        }
    }

    /// `replacePendingBackgroundTasks`.
    fn replace_tasks(&mut self, native_thread_id: &str, tasks: Vec<PendingBackgroundTask>) {
        for task in &tasks {
            self.remember_opaque_task(task);
            add_task_id(&mut self.wake_eligible, native_thread_id, &task.task_id);
        }
        if let Some(awaited) = self.awaited.get_mut(native_thread_id) {
            awaited.retain(|task_id| tasks.iter().any(|task| task.task_id == *task_id));
            if awaited.is_empty() {
                self.awaited.remove(native_thread_id);
            }
        }
        let previous = self.rosters.remove(native_thread_id).unwrap_or_default();
        let mut roster: Vec<PendingBackgroundTask> = Vec::with_capacity(tasks.len());
        for task in tasks {
            let task = merged_task(
                previous.iter().find(|known| known.task_id == task.task_id),
                task,
            );
            match roster
                .iter_mut()
                .find(|known| known.task_id == task.task_id)
            {
                Some(known) => *known = task,
                None => roster.push(task),
            }
        }
        if !roster.is_empty() {
            self.rosters.insert(native_thread_id.to_owned(), roster);
        }
    }

    /// `upsertPendingBackgroundTask`.
    fn upsert_task(&mut self, native_thread_id: &str, task: PendingBackgroundTask) {
        self.remember_opaque_task(&task);
        add_task_id(&mut self.wake_eligible, native_thread_id, &task.task_id);
        let roster = self.rosters.entry(native_thread_id.to_owned()).or_default();
        let index = roster
            .iter()
            .position(|known| known.task_id == task.task_id);
        let previous = index.and_then(|index| roster.get(index));
        let started_wait = match task.kind {
            PendingBackgroundTaskKind::Monitor => {
                previous.is_none_or(|known| known.kind != PendingBackgroundTaskKind::Monitor)
            }
            PendingBackgroundTaskKind::Command => {
                previous.is_none_or(|known| known.command.is_none())
                    && task.command.as_deref().is_some_and(is_claude_sleep_timer)
            }
            PendingBackgroundTaskKind::BackgroundTask => false,
        };
        if started_wait {
            add_task_id(&mut self.awaited, native_thread_id, &task.task_id);
        }
        match index.and_then(|index| roster.get_mut(index)) {
            Some(known) => *known = task,
            None => roster.push(task),
        }
    }

    /// `clearPendingBackgroundTask`. Returns whether the roster listed the task.
    fn clear_task(&mut self, native_thread_id: &str, task_id: &str) -> bool {
        clear_task_id(&mut self.awaited, native_thread_id, task_id);
        let Some(roster) = self.rosters.get_mut(native_thread_id) else {
            return false;
        };
        let listed = roster.len();
        roster.retain(|task| task.task_id != task_id);
        let removed = roster.len() != listed;
        if roster.is_empty() {
            self.rosters.remove(native_thread_id);
        }
        removed
    }

    /// `clearPendingBackgroundTasksForNativeThread`, with the wake eligibility and tombstones.
    fn clear_tasks(&mut self, native_thread_id: &str) {
        self.rosters.remove(native_thread_id);
        self.awaited.remove(native_thread_id);
        self.session_crons.remove(native_thread_id);
        self.monitor_tasks
            .retain(|_, task| task.native_thread_id != native_thread_id);
        self.wake_eligible.remove(native_thread_id);
        self.replay_tombstones.remove(native_thread_id);
    }

    /// `recordWakeReport`.
    pub(super) fn record_wake_report(
        &mut self,
        native_thread_id: &str,
        task_id: &str,
        report: BackgroundWorkReport,
    ) {
        let turn = self
            .user_turns
            .get(native_thread_id)
            .copied()
            .unwrap_or_default();
        let entry = WakeReport {
            task_id: task_id.to_owned(),
            report,
            turn,
        };
        let reports = self.reports.entry(native_thread_id.to_owned()).or_default();
        match reports.iter_mut().find(|known| known.task_id == task_id) {
            Some(known) => *known = entry,
            None => reports.push(entry),
        }
    }

    /// `startUserTurnForWakeReports`: wake results lack task ids and can follow queued prompts, so
    /// a report is kept for one user turn.
    pub(super) fn start_user_turn(&mut self, native_thread_id: &str) {
        let turn = self
            .user_turns
            .entry(native_thread_id.to_owned())
            .or_default();
        *turn += 1;
        let turn = *turn;
        self.retain_reports(native_thread_id, |entry| entry.turn + 1 >= turn);
    }

    fn retain_reports(&mut self, native_thread_id: &str, keep: impl Fn(&WakeReport) -> bool) {
        if let Some(reports) = self.reports.get_mut(native_thread_id) {
            reports.retain(keep);
            if reports.is_empty() {
                self.reports.remove(native_thread_id);
            }
        }
    }

    pub(super) fn drop_wake_reports(&mut self, native_thread_id: &str, task_ids: &HashSet<String>) {
        self.retain_reports(native_thread_id, |entry| !task_ids.contains(&entry.task_id));
    }

    /// `takeWakeReports`.
    pub(super) fn take_wake_reports(
        &mut self,
        native_thread_id: &str,
    ) -> Vec<BackgroundWorkReport> {
        self.reports
            .remove(native_thread_id)
            .unwrap_or_default()
            .into_iter()
            .map(|entry| entry.report)
            .collect()
    }

    pub(super) fn has_wake_reports(&self, native_thread_id: &str) -> bool {
        self.reports.contains_key(native_thread_id)
    }

    /// Whether a report names the task as a finished subagent.
    pub(super) fn reports_subagent(&self, native_thread_id: &str, task_id: &str) -> bool {
        self.reports.get(native_thread_id).is_some_and(|reports| {
            reports
                .iter()
                .any(|entry| entry.task_id == task_id && entry.report.kind == "subagent")
        })
    }

    /// `opaqueTaskWakeReport`. It reads the roster, so call it before the notification clears the
    /// task from it.
    pub(super) fn opaque_task_report(
        &mut self,
        native_thread_id: &str,
        message: &Value,
    ) -> BackgroundWorkReport {
        let task_id = str_field(message, "task_id").unwrap_or_default();
        let known = self
            .last_known
            .iter()
            .position(|task| task.task_id == task_id)
            .map(|index| self.last_known.remove(index));
        let task = self
            .roster(native_thread_id)
            .iter()
            .find(|task| task.task_id == task_id)
            .cloned()
            .or(known);
        BackgroundWorkReport {
            kind: match task.as_ref().map(|task| task.kind) {
                Some(PendingBackgroundTaskKind::Monitor) => "monitor",
                Some(PendingBackgroundTaskKind::BackgroundTask) => "background_task",
                Some(PendingBackgroundTaskKind::Command) | None => "command",
            }
            .to_owned(),
            label: task.and_then(|task| task.description),
            child_thread_id: None,
            exit_code: None,
            outcome: notification_outcome(str_field(message, "status")),
        }
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// The tracking `handleSdkMessageFrame` does before it routes a frame.
    pub(super) fn track_background_frame(&mut self, native_thread_id: &str, message: &Value) {
        self.background.track_monitor_calls(message);
        let now = self.now();
        let has_active_turn = self.active.is_some();
        let possible_scheduled_start =
            self.background
                .track_scheduled_wakeup(native_thread_id, message, now, has_active_turn);
        self.wakes.possible_scheduled_start = possible_scheduled_start;
    }

    /// `owedWakeTasksForNativeThread`: tasks the thread still lists although the roster dropped
    /// them, because their end has not reached the agent.
    pub(super) fn owed_wake_tasks(&self, native_thread_id: &str) -> Vec<Value> {
        self.last_provider_thread
            .get(native_thread_id)
            .and_then(|thread| thread.get("pendingBackgroundTasks"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|task| {
                str_field(task, "taskId").is_some_and(|task_id| {
                    !self.background.has_task(native_thread_id, task_id)
                        && self
                            .background
                            .is_known_opaque_task(native_thread_id, task_id)
                })
            })
            .cloned()
            .collect()
    }

    /// `pendingBackgroundTasks` as it is published now, and whether a wake is owed.
    pub(super) fn published_background_tasks(&self, native_thread_id: &str) -> (Vec<Value>, bool) {
        let mut tasks = self.background.published_tasks(native_thread_id);
        let owed = self.owed_wake_tasks(native_thread_id);
        let owes_wake = !owed.is_empty();
        tasks.extend(owed);
        (tasks, owes_wake)
    }

    /// `emitProviderThreadRoster`.
    pub(super) fn emit_provider_thread_roster(
        &mut self,
        native_thread_id: &str,
        mut provider_thread: Value,
        status: Option<&str>,
    ) {
        let (tasks, owes_wake) = self.published_background_tasks(native_thread_id);
        let now = self.now();
        if let Some(object) = provider_thread.as_object_mut() {
            object.insert(
                "providerSessionId".to_owned(),
                json!(self.provider_session_id),
            );
            if let Some(status) = status {
                object.insert("status".to_owned(), json!(status));
            }
            object.insert("pendingBackgroundTasks".to_owned(), Value::Array(tasks));
            if let Some(goal) = self.goals.get(native_thread_id) {
                object.insert("goal".to_owned(), goal_json(goal.as_ref()));
            }
            object.insert("updatedAt".to_owned(), json!(iso(now)));
        }
        self.remember_provider_thread(&provider_thread);
        self.emit_provider_thread(provider_thread, Some(owes_wake));
    }

    /// `emitRosterUpdate`.
    fn emit_roster_update(&mut self, native_thread_id: &str, context: Option<&TurnContext>) {
        let Some(base) = context
            .map(|context| &context.provider_thread)
            .or_else(|| self.last_provider_thread.get(native_thread_id))
            .cloned()
        else {
            return;
        };
        let status = match (context, str_field(&base, "status")) {
            (None, _) => "idle",
            (Some(_), Some("idle") | None) => "active",
            (Some(_), Some(status)) => status,
        }
        .to_owned();
        self.emit_provider_thread_roster(native_thread_id, base, Some(&status));
    }

    /// `backgroundTaskLaunch`: the command, item and thread of the call that started a task. A
    /// background subagent keeps launching shells after the root turn settles.
    fn background_task_launch(
        &self,
        context: Option<&TurnContext>,
        tool_use_id: Option<&str>,
        mut task: PendingBackgroundTask,
    ) -> PendingBackgroundTask {
        let launch = tool_use_id.and_then(|id| {
            context
                .and_then(|context| context.tool_call(id))
                .or_else(|| self.subagents.find_tool_call(id))
        });
        if let Some(launch) = launch
            && (launch.classification.item_type == ClaudeToolItemType::CommandExecution
                || launch.tool_name == "Monitor")
            && let Some(command) = first_string_input_field(&launch.input, &["command"])
        {
            task.command = Some(command);
            task.item_id = Some(derive_id(&[
                "turn-item",
                "provider",
                CLAUDE_PROVIDER,
                "native-item",
                &launch.native_item_id,
            ]));
            task.source_thread_id = Some(launch.thread_id.clone());
        }
        task
    }

    /// `applyBackgroundTaskRosterMessage`. `context` is the turn the frame belongs to.
    pub(super) fn apply_background_roster(
        &mut self,
        native_thread_id: &str,
        message: &Value,
        context: Option<&TurnContext>,
    ) {
        let changed = if is_claude_background_tasks_changed_message(message) {
            self.apply_roster_level(native_thread_id, message, context)
        } else if str_field(message, "type") != Some("system") {
            false
        } else {
            match str_field(message, "subtype") {
                Some("task_started") => self.apply_roster_start(native_thread_id, message, context),
                Some("task_notification") => {
                    let task_id = str_field(message, "task_id").unwrap_or_default();
                    self.background.monitor_tasks.remove(task_id);
                    self.background.tool_use_ids.retain(|(id, _)| id != task_id);
                    let removed = self.background.clear_task(native_thread_id, task_id);
                    clear_task_id(
                        &mut self.background.wake_eligible,
                        native_thread_id,
                        task_id,
                    );
                    removed
                }
                _ => false,
            }
        };
        if changed {
            self.emit_roster_update(native_thread_id, context);
        }
    }

    /// `background_tasks_changed` replaces the roster.
    fn apply_roster_level(
        &mut self,
        native_thread_id: &str,
        message: &Value,
        context: Option<&TurnContext>,
    ) -> bool {
        let Some(entries) = message.get("tasks").and_then(Value::as_array) else {
            return false;
        };
        let listed: HashSet<&str> = entries
            .iter()
            .filter_map(|entry| str_field(entry, "task_id"))
            .collect();
        // The ended Monitors still name the kind of a task this level lists.
        let monitor_tasks: HashSet<String> = self
            .background
            .monitor_tasks
            .keys()
            .filter(|task_id| listed.contains(task_id.as_str()))
            .cloned()
            .collect();
        self.background.monitor_tasks.retain(|task_id, task| {
            task.native_thread_id != native_thread_id || listed.contains(task_id.as_str())
        });
        let mut tool_use_ids: HashMap<String, String> =
            self.background.tool_use_ids.iter().cloned().collect();
        // A live task keeps its tool call after the bounded list evicts it.
        for task in self.background.roster(native_thread_id) {
            if let Some(native_item_id) = &task.native_item_id {
                tool_use_ids
                    .entry(task.task_id.clone())
                    .or_insert_with(|| native_item_id.clone());
            }
        }
        let tasks = entries
            .iter()
            .filter_map(|entry| {
                parse_claude_background_task_entry(entry, &monitor_tasks, &tool_use_ids)
            })
            .map(|task| {
                // A foreground command Claude moved to the background first appears here.
                let tool_use_id = task.native_item_id.clone();
                self.background_task_launch(context, tool_use_id.as_deref(), task)
            })
            .collect();
        self.background.replace_tasks(native_thread_id, tasks);
        true
    }

    fn apply_roster_start(
        &mut self,
        native_thread_id: &str,
        message: &Value,
        context: Option<&TurnContext>,
    ) -> bool {
        if !is_claude_non_subagent_task(message) {
            return false;
        }
        let task_id = str_field(message, "task_id").unwrap_or_default();
        let sent_tool_use_id = str_field(message, "tool_use_id");
        let tool_use_id = sent_tool_use_id.map(js_trim).filter(|id| !id.is_empty());
        if let Some(tool_use_id) = tool_use_id {
            // A foreground command can move to the background later, so remember every one.
            let known = &mut self.background.tool_use_ids;
            match known.iter_mut().find(|(id, _)| id == task_id) {
                Some((_, linked)) => *linked = tool_use_id.to_owned(),
                None => known.push((task_id.to_owned(), tool_use_id.to_owned())),
            }
            if known.len() > REMEMBERED_TASK_CAP {
                known.remove(0);
            }
        }
        if message.get("is_backgrounded") == Some(&Value::Bool(false)) {
            return false;
        }
        let started_by_monitor =
            self.background
                .is_monitor_task(native_thread_id, task_id, sent_tool_use_id);
        let task = claude_pending_background_task(
            task_id,
            claude_task_type_from_sdk_message(message).as_deref(),
            started_by_monitor,
            str_field(message, "description"),
            message.get("parent_task_id"),
            tool_use_id,
        );
        let task = self.background_task_launch(context, sent_tool_use_id, task);
        self.background.upsert_task(native_thread_id, task);
        true
    }

    /// `awaitBackgroundTasks`: marks roster tasks as awaited by the agent, or not. Returns the
    /// tasks the roster lists.
    pub fn await_background_tasks(
        &mut self,
        native_thread_id: &str,
        task_ids: &[String],
        awaited: bool,
    ) -> Vec<String> {
        let mut matched: Vec<String> = Vec::new();
        for task_id in task_ids {
            if self.background.has_task(native_thread_id, task_id) && !matched.contains(task_id) {
                matched.push(task_id.clone());
            }
        }
        if matched.is_empty() {
            return matched;
        }
        for task_id in &matched {
            if awaited {
                add_task_id(&mut self.background.awaited, native_thread_id, task_id);
            } else {
                clear_task_id(&mut self.background.awaited, native_thread_id, task_id);
            }
        }
        let active = self.active.take();
        self.emit_roster_update(
            native_thread_id,
            active
                .as_ref()
                .filter(|context| context.native_thread_id == native_thread_id),
        );
        self.active = active;
        matched
    }

    /// The roster part of `finalizeActiveTurn` for a turn that did not complete and whose process
    /// does not keep its tasks.
    pub(super) fn clear_background_of_ended_turn(
        &mut self,
        native_thread_id: &str,
        cancels_wakeup: bool,
    ) {
        if cancels_wakeup {
            self.background.scheduled_wakeups.remove(native_thread_id);
        }
        self.background.clear_tasks(native_thread_id);
    }

    /// `onStop`'s `session_crons`: the live process's scheduled jobs replace the previous list.
    pub fn set_session_crons(&mut self, native_thread_id: &str, session_crons: &Value) {
        self.background.set_session_crons(
            native_thread_id,
            claude_session_crons_from_value(session_crons),
        );
    }

    /// `resetBackgroundTaskStateForNativeThreadProcess`. The CLI sends no initial roster, so the
    /// state starts over with each process. `exited_unexpectedly`: the process exited on its own,
    /// taking work whose outcome had not reached the agent.
    pub fn reset_background_state(
        &mut self,
        native_thread_id: &str,
        status: Option<&str>,
        exited_unexpectedly: bool,
    ) {
        let had_roster = !self.background.roster(native_thread_id).is_empty()
            || self.background.has_session_cron(native_thread_id);
        let buffered = self.wakes.buffered_notification_task_ids(native_thread_id);
        let kept_tombstones: HashSet<String> = self
            .background
            .replay_tombstones
            .get(native_thread_id)
            .into_iter()
            .flatten()
            .filter(|task_id| buffered.contains(*task_id))
            .cloned()
            .collect();
        // Idle outcomes reach Claude only through a wake; a requested one still delivers its
        // buffer.
        let wake_requested = self.wakes.has_latch(native_thread_id);
        let lost: Vec<Value> = if exited_unexpectedly {
            self.background
                .roster_with_awaited(native_thread_id)
                .iter()
                .filter_map(|task| serde_json::to_value(task).ok())
                .chain(self.owed_wake_tasks(native_thread_id))
                .filter(|task| {
                    !(wake_requested
                        && str_field(task, "taskId").is_some_and(|id| buffered.contains(id)))
                })
                .collect()
        } else {
            Vec::new()
        };
        self.background.scheduled_wakeups.remove(native_thread_id);
        self.background
            .possible_early_wakes
            .remove(native_thread_id);
        self.background.clear_tasks(native_thread_id);
        if !kept_tombstones.is_empty() {
            self.background
                .replay_tombstones
                .insert(native_thread_id.to_owned(), kept_tombstones);
        }
        let Some(remembered) = self.last_provider_thread.get(native_thread_id).cloned() else {
            return;
        };
        if !lost.is_empty()
            && let Some(thread_id) = str_field(&remembered, "appThreadId")
        {
            self.events.push(ProviderAdapterV2Event::BackgroundWorkLost(
                BackgroundWorkLost {
                    driver: CLAUDE_PROVIDER.to_owned(),
                    thread_id: thread_id.to_owned(),
                    provider_thread_id: str_field(&remembered, "id").unwrap_or_default().to_owned(),
                    tasks: lost,
                },
            ));
        }
        let had_persisted_roster = remembered
            .get("pendingBackgroundTasks")
            .and_then(Value::as_array)
            .is_some_and(|tasks| !tasks.is_empty());
        if !had_roster && !had_persisted_roster {
            return;
        }
        let status = match (status, str_field(&remembered, "status")) {
            (Some(status), _) => status,
            (None, _) if self.active.is_none() => "idle",
            (None, Some("idle") | None) => "active",
            (None, Some(status)) => status,
        }
        .to_owned();
        self.emit_provider_thread_roster(native_thread_id, remembered, Some(&status));
    }
}
