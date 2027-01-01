//! What the adapter around the runtime reads and records between turns: the seeding
//! `startTurn` does before the CLI is opened, applied session titles, the attachment budget the
//! prompt is built against, MCP app context already delivered, and the live query's permission
//! mode and end.

use serde_json::Value;

use super::{
    AttachmentBudget, CLAUDE_PROVIDER, ClaudePromptReservation, ClaudeSessionHost,
    ClaudeSessionRuntime, ClaudeSessionRuntimeError, TurnContext, native_thread_id_of, protocol,
    required_str, str_field,
};
use crate::adapter_event::{AppThreadCreated, ProviderAdapterV2Event};
use crate::claude_message_text::{ProviderGoal, normalize_claude_session_title};
use crate::claude_turn_usage::RuntimeTurnState;

/// App context entries by key, in the order they were offered.
pub type ClaudeAppContext = Vec<(String, String)>;

const CLAUDE_ATTACHMENT_MAX_BYTES: u64 = 28 * 1024 * 1024;
const CLAUDE_ATTACHMENT_MAX_PAGES: u64 = 100;
/// `CLAUDE_GOAL_DEFERRING_TASK_TYPES`.
const GOAL_DEFERRING_TASK_TYPES: [&str; 4] = [
    "local_agent",
    "remote_agent",
    "in_process_teammate",
    "local_workflow",
];

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// The head of `startTurn`, before anything suspends: refuses a second active turn, then
    /// remembers the thread and what it recorded about its native session. Returns the native
    /// thread id. [`Self::start_turn`] repeats it, which changes nothing.
    pub fn prepare_turn(&mut self, input: &Value) -> Result<String, ClaudeSessionRuntimeError> {
        let provider_thread = input
            .get("providerThread")
            .ok_or_else(|| ClaudeSessionRuntimeError::InvalidInput("providerThread".into()))?;
        let provider_thread_id = required_str(provider_thread, "id")?;
        let native_thread_id = native_thread_id_of(provider_thread).ok_or_else(|| {
            protocol(format!(
                "Provider thread {provider_thread_id} is missing a native Claude session id."
            ))
        })?;
        if let Some(current) = &self.active {
            return Err(ClaudeSessionRuntimeError::Protocol {
                detail: format!(
                    "Claude provider turn {} is still active.",
                    current.provider_turn_id
                ),
                reason: Some("previous_turn_active"),
            });
        }
        // A queued turn's snapshot can predate another task's exit.
        let owed = self.owed_wake_tasks(&native_thread_id);
        if owed.is_empty() {
            self.remember_provider_thread(provider_thread);
        } else {
            let mut provider_thread = provider_thread.clone();
            let mut tasks = provider_thread
                .get("pendingBackgroundTasks")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for task in owed {
                if !tasks
                    .iter()
                    .any(|known| known.get("taskId") == task.get("taskId"))
                {
                    tasks.push(task);
                }
            }
            provider_thread["pendingBackgroundTasks"] = Value::Array(tasks);
            self.remember_provider_thread(&provider_thread);
        }
        if !self.goals.contains_key(&native_thread_id) {
            let goal = provider_thread
                .get("goal")
                .filter(|goal| !goal.is_null())
                .and_then(|goal| serde_json::from_value::<ProviderGoal>(goal.clone()).ok());
            self.goals.insert(native_thread_id.clone(), goal);
        }
        if !self.budgets.contains_key(&native_thread_id) {
            let used = provider_thread
                .get("nativeMetadata")
                .and_then(|metadata| metadata.get("claudeAttachmentBudget"));
            let count = |key: &str| {
                used.and_then(|used| used.get(key))
                    .and_then(Value::as_f64)
                    .map_or(0, |value| value.max(0.0) as u64)
            };
            self.budgets.insert(
                native_thread_id.clone(),
                AttachmentBudget {
                    pages: count("pagesUsed"),
                    bytes: count("bytesUsed"),
                },
            );
        }
        if !self.applied_titles.contains_key(&native_thread_id) {
            self.adopt_recorded_title(provider_thread, &native_thread_id);
        }
        Ok(native_thread_id)
    }

    /// The title Ortres last gave the native session, as the thread recorded it.
    pub fn adopt_recorded_title(&mut self, provider_thread: &Value, native_thread_id: &str) {
        if let Some(Value::String(recorded)) = provider_thread
            .get("nativeMetadata")
            .and_then(|metadata| metadata.get("title"))
        {
            self.set_applied_session_title(native_thread_id, recorded);
        }
    }

    /// `rememberProviderThread`, for a thread the adapter created or resumed.
    pub fn remember_thread(&mut self, provider_thread: &Value) {
        self.remember_provider_thread(provider_thread);
    }

    /// `appliedSessionTitles.get`.
    pub fn applied_session_title(&self, native_thread_id: &str) -> Option<&str> {
        self.applied_titles
            .get(native_thread_id)
            .map(String::as_str)
    }

    /// `appliedSessionTitles.set`.
    pub fn set_applied_session_title(&mut self, native_thread_id: &str, title: &str) {
        self.applied_titles
            .insert(native_thread_id.to_owned(), title.to_owned());
    }

    /// A native `/rename` retitles the thread.
    pub(super) fn apply_native_rename(
        &mut self,
        context: &mut TurnContext,
        native_thread_id: &str,
        message: &Value,
    ) {
        let message_type = str_field(message, "type");
        let subtype = str_field(message, "subtype");
        if message_type == Some("system")
            && subtype == Some("session_title_changed")
            && let Some(title) = str_field(message, "title")
        {
            context.native_session_title = normalize_claude_session_title(Some(title));
        }
        if message_type != Some("result")
            || subtype != Some("success")
            || message.get("is_error") == Some(&Value::Bool(true))
            || str_field(message, "local_command") != Some("rename")
        {
            return;
        }
        let Some(title) = context.native_session_title.take() else {
            return;
        };
        // The native session already has this title; the next turn must not send it back.
        self.set_applied_session_title(native_thread_id, &title);
        if str_field(&context.app_thread, "title") == Some(title.as_str()) {
            return;
        }
        let mut app_thread = context.app_thread.clone();
        app_thread["title"] = Value::String(title);
        self.events
            .push(ProviderAdapterV2Event::AppThreadCreated(AppThreadCreated {
                driver: CLAUDE_PROVIDER.to_owned(),
                app_thread,
                create_only: None,
            }));
    }

    /// The outcome of `applySessionTitle`'s rename: a rename that failed forgets the applied
    /// title, so the next turn sends it again.
    pub fn record_session_title(&mut self, native_thread_id: &str, title: &str, renamed: bool) {
        if renamed {
            self.set_applied_session_title(native_thread_id, title);
        } else {
            self.applied_titles.remove(native_thread_id);
        }
        if let Some(remembered) = self.last_provider_thread.get(native_thread_id).cloned() {
            self.remember_provider_thread(&remembered);
        }
    }

    /// The native session of the live query, if one is open.
    pub fn live_native_thread_id(&self) -> Option<&str> {
        self.query
            .as_ref()
            .map(|query| query.native_thread_id.as_str())
    }

    /// The live query's current permission mode.
    pub fn live_permission_mode(&self) -> Option<&str> {
        self.query
            .as_ref()
            .and_then(|query| query.permission_mode.as_deref())
    }

    pub fn set_live_permission_mode(&mut self, permission_mode: &str) {
        if let Some(query) = self.query.as_mut() {
            query.permission_mode = Some(permission_mode.to_owned());
        }
    }

    /// The live query is being closed on purpose, so its end interrupts its turn.
    pub fn mark_query_stopping(&mut self) {
        if let Some(query) = self.query.as_mut() {
            query.stopping = true;
        }
    }

    /// Whether the live query is being closed (`false` without one).
    pub fn is_query_stopping(&self) -> bool {
        self.query.as_ref().is_some_and(|query| query.stopping)
    }

    /// The session `/clear` moved a native session's process to (`clearedNativeSessions`).
    pub fn cleared_native_session(&self, native_thread_id: &str) -> Option<&str> {
        self.cleared_native_sessions
            .get(native_thread_id)
            .map(String::as_str)
    }

    pub fn forget_cleared_native_session(&mut self, native_thread_id: &str) {
        self.cleared_native_sessions.remove(native_thread_id);
    }

    /// `liveProcessRunsBackgroundWork`: whether work the live process started is still running.
    pub fn runs_background_work(&self) -> bool {
        self.live_process_runs_work(false)
    }

    /// Whether running work keeps the native thread's goal open past its check.
    pub(super) fn background_work_defers_goal(&self, native_thread_id: &str) -> bool {
        !self.background.roster(native_thread_id).is_empty()
            || (self.live_native_thread_id() == Some(native_thread_id)
                && self.live_process_runs_work(true))
    }

    /// `for_goal_check` counts only the tasks for which Claude Code defers its own goal check.
    fn live_process_runs_work(&self, for_goal_check: bool) -> bool {
        let Some(query) = &self.query else {
            return false;
        };
        !self.background.roster(&query.native_thread_id).is_empty()
            || self.subagents.iter().any(|(task_id, subagent)| {
                subagent.status() == "running"
                    && !self.is_from_earlier_process(subagent)
                    && (!for_goal_check
                        || subagent
                            .native_task_type
                            .as_deref()
                            .is_none_or(|kind| GOAL_DEFERRING_TASK_TYPES.contains(&kind)))
                    && !self
                        .wakes
                        .holds_task_outcome(&query.native_thread_id, task_id)
            })
    }

    /// Whether Claude scheduled a wakeup of the native thread that has not fired.
    pub fn has_scheduled_wakeup(&self, native_thread_id: &str) -> bool {
        self.background.has_scheduled_wakeup(native_thread_id)
    }

    /// `hasPendingBackgroundWork`: scheduled wakeups, scheduled jobs, background tasks, running
    /// subagents, or output no turn has taken yet.
    pub fn has_pending_background_work(&self) -> bool {
        // A wakeup or scheduled job can be out past the idle timeout, and dies with the process.
        self.background.has_any_scheduled_wakeup()
            || self.background.has_any_session_cron()
            || self.background.has_any_roster()
            || self
                .subagents
                .iter()
                .any(|(_, subagent)| subagent.status() == "running")
            || self.wakes.holds_turn_output()
    }

    /// `hasPendingBackgroundWorkForThread`.
    pub fn has_pending_background_work_for_thread(
        &self,
        native_thread_id: &str,
        include_subagents: bool,
    ) -> bool {
        (include_subagents
            && self.live_native_thread_id() == Some(native_thread_id)
            && !self.is_query_stopping()
            && self.runs_background_work())
            || !self.background.roster(native_thread_id).is_empty()
    }

    /// The active turn's model selection and folder.
    pub fn active_turn_selection(&self) -> Option<(Value, Option<String>)> {
        self.active
            .as_ref()
            .map(|context| (context.model_selection.clone(), context.cwd.clone()))
    }

    /// Pages and bytes the native session's prompts may still add. A session no turn prepared
    /// has none left.
    pub fn remaining_attachment_budget(&self, native_thread_id: &str) -> ClaudePromptReservation {
        self.budgets
            .get(native_thread_id)
            .map(|used| ClaudePromptReservation {
                bytes: CLAUDE_ATTACHMENT_MAX_BYTES.saturating_sub(used.bytes),
                pages: CLAUDE_ATTACHMENT_MAX_PAGES.saturating_sub(used.pages),
            })
            .unwrap_or_default()
    }

    /// `persistAttachmentBudget`, for a prompt that was given up before it reserved anything.
    pub fn report_attachment_budget(&mut self, native_thread_id: &str) {
        self.persist_attachment_budget(native_thread_id);
    }

    /// Takes back what a prompt reserved when it could not be offered.
    pub fn release_prompt(&mut self, native_thread_id: &str, prompt: ClaudePromptReservation) {
        if let Some(budget) = self.budgets.get_mut(native_thread_id) {
            budget.bytes = budget.bytes.saturating_sub(prompt.bytes);
            budget.pages = budget.pages.saturating_sub(prompt.pages);
        }
        self.persist_attachment_budget(native_thread_id);
    }

    /// The app context the native session already holds: what the active turn offered, else what
    /// completed turns delivered.
    pub fn seen_app_context(&self, native_thread_id: &str) -> Option<&ClaudeAppContext> {
        self.active
            .as_ref()
            .filter(|context| context.native_thread_id == native_thread_id)
            .and_then(|context| context.app_context_offered.as_ref())
            .or_else(|| self.delivered_app_context.get(native_thread_id))
    }

    /// `context.appContextOffered = …`: the active turn's prompt carries these entries.
    pub fn offer_app_context(&mut self, app_context: ClaudeAppContext) {
        if let Some(context) = self.active.as_mut() {
            context.app_context_offered = Some(app_context);
        }
    }

    /// The rewound history may no longer hold the turns that carried app context.
    pub fn forget_delivered_app_context(&mut self, native_thread_id: &str) {
        self.delivered_app_context.remove(native_thread_id);
    }

    /// `reportStartupPhase`, for the phases of opening the CLI.
    pub fn note_startup_phase(&mut self, phase: Option<&str>) {
        self.report_startup_phase(phase);
    }

    /// `getModelContextWindow`.
    pub fn model_context_window(&self, model_selection: &Value) -> Option<u64> {
        self.context_window(model_selection)
    }

    /// The auto-compact window of the turns started from now on; empty when Claude would not
    /// compact at one.
    pub fn set_auto_compact_window(&mut self, auto_compact_window: String) {
        self.auto_compact_window = auto_compact_window;
    }

    /// Whether a continuation turn still waits for the wake it was started for.
    pub fn waits_for_wake(&self, provider_turn_id: &str) -> bool {
        self.active.as_ref().is_some_and(|context| {
            context.provider_turn_id == provider_turn_id
                && context.continuation
                && !context.native_wake_started
        }) && !self.is_query_stopping()
            && !self.interrupted_turns.contains(provider_turn_id)
    }

    /// Completes a continuation turn whose wake Claude never opened.
    pub fn complete_unopened_wake(&mut self, provider_turn_id: &str) {
        if self.waits_for_wake(provider_turn_id) {
            let completed_at = self.now();
            self.finalize_active_turn(RuntimeTurnState::Completed, completed_at, None, None);
        }
    }
}
