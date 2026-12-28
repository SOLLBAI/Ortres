//! `/goal`, which Codex runs natively.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use ortres_orchestration::orchestrator::parse_goal_command;
use ortres_provider::adapter_event::SettledTurnStatus;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2InterruptInput, ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage,
};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::super::CodexFailure;
use super::super::params::native_thread_id_of;
use super::super::state::{GoalHold, TurnContext, provider_goal};
use super::{CodexSession, require_native_thread_id};

/// `CODEX_GOAL_CONTINUATION_GRACE`: Codex starts the next goal turn milliseconds after the last one
/// completes.
const CONTINUATION_GRACE: Duration = Duration::from_secs(5);
const PAUSE_TIMEOUT: Duration = Duration::from_secs(10);
/// `MAX_THREAD_GOAL_OBJECTIVE_CHARS`.
const MAX_OBJECTIVE_CHARS: usize = 4_000;
const NO_GOAL: &str = "No goal is set.";

/// A thread whose goal a Stop or a pause is ending; no held run completes until it is dropped.
pub(super) struct GoalStop<'a> {
    session: &'a CodexSession,
    native_thread_id: Option<String>,
}

impl<'a> GoalStop<'a> {
    pub fn begin(session: &'a CodexSession, provider_thread: &Value) -> Self {
        let native_thread_id = native_thread_id_of(provider_thread).map(str::to_owned);
        if let Some(native_thread_id) = &native_thread_id {
            session.state().begin_goal_stop(native_thread_id);
        }
        Self {
            session,
            native_thread_id,
        }
    }

    /// The stop that claiming a hold began.
    fn of_claim(session: &'a CodexSession, native_thread_id: &str) -> Self {
        Self {
            session,
            native_thread_id: Some(native_thread_id.to_owned()),
        }
    }
}

impl Drop for GoalStop<'_> {
    fn drop(&mut self) {
        if let Some(native_thread_id) = &self.native_thread_id {
            self.session.state().end_goal_stop(native_thread_id);
        }
    }
}

/// Goal updates do not show until it is dropped.
struct HeldGoalUpdates<'a> {
    session: &'a CodexSession,
    native_thread_id: &'a str,
}

impl<'a> HeldGoalUpdates<'a> {
    fn hold(session: &'a CodexSession, native_thread_id: &'a str) -> Self {
        session.state().hold_goal_updates(native_thread_id);
        Self {
            session,
            native_thread_id,
        }
    }
}

impl Drop for HeldGoalUpdates<'_> {
    fn drop(&mut self) {
        self.session
            .state()
            .release_goal_updates(self.native_thread_id);
    }
}

/// Codex resumes an active goal's turns right after its answer to `thread/resume`, so the thread is
/// known as a root before. It stays one when the answer is lost, because Codex may still have
/// resumed it.
pub(super) struct ResumedRoot<'a> {
    updates: HeldGoalUpdates<'a>,
    previous: Option<Value>,
}

impl<'a> ResumedRoot<'a> {
    pub fn expect(
        session: &'a CodexSession,
        native_thread_id: &'a str,
        provider_thread: &Value,
    ) -> Self {
        let updates = HeldGoalUpdates::hold(session, native_thread_id);
        let previous = session
            .state()
            .set_root_thread(native_thread_id, provider_thread.clone());
        Self { updates, previous }
    }

    /// The record of the resumed thread, with the goal Codex reported meanwhile.
    pub fn resumed(mut self, provider_thread: Value) -> Value {
        self.previous = None;
        let HeldGoalUpdates {
            session,
            native_thread_id,
        } = self.updates;
        let mut state = session.state();
        state.set_root_thread(native_thread_id, provider_thread.clone());
        state.release_goal_updates(native_thread_id);
        state
            .root_thread(native_thread_id)
            .cloned()
            .unwrap_or(provider_thread)
    }
}

impl Drop for ResumedRoot<'_> {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            self.updates
                .session
                .state()
                .set_root_thread(self.updates.native_thread_id, previous);
        }
    }
}

struct Activation<'a> {
    session: &'a CodexSession,
    native_thread_id: &'a str,
    stopped: Arc<AtomicBool>,
}

impl Drop for Activation<'_> {
    fn drop(&mut self) {
        self.session
            .state()
            .end_activation(self.native_thread_id, &self.stopped);
    }
}

fn describe(goal: &Value) -> String {
    let status = goal["status"].as_str().unwrap_or_default();
    format!(
        "Goal {}: {}",
        status.replace('_', " "),
        goal["objective"].as_str().unwrap_or_default()
    )
}

impl CodexSession {
    /// Asks Codex about a thread's goal and remembers what `goal_of` reads from the answer. That
    /// happens before Codex's next notification is handled, which can bring a newer goal.
    async fn request_goal(
        &self,
        native_thread_id: &str,
        method: &'static str,
        params: &Value,
        goal_of: fn(&Value) -> Option<Value>,
    ) -> Result<Value, CodexFailure> {
        let session = Weak::clone(&self.this);
        let thread = native_thread_id.to_owned();
        let remember = Box::new(move |answer: &Value| {
            if let (Some(session), Some(goal)) = (session.upgrade(), goal_of(answer)) {
                session.state().set_goal(&thread, goal);
            }
        });
        let answer = self.request_then(method, params, remember).await?;
        if goal_of(&answer).is_none() {
            return Err(CodexFailure::InvalidResponse(method));
        }
        Ok(answer)
    }

    /// `thread/goal/set`; answers the goal the thread has now.
    async fn set_native_goal(
        &self,
        native_thread_id: &str,
        params: &Value,
    ) -> Result<Value, CodexFailure> {
        let goal_of = |answer: &Value| provider_goal(&answer["goal"]);
        let answer = self
            .request_goal(native_thread_id, "thread/goal/set", params, goal_of)
            .await?;
        Ok(goal_of(&answer).unwrap_or_default())
    }

    async fn set_goal_status(
        &self,
        native_thread_id: &str,
        status: &str,
    ) -> Result<Value, CodexFailure> {
        let params = json!({ "threadId": native_thread_id, "status": status });
        self.set_native_goal(native_thread_id, &params).await
    }

    /// The `/goal` command of a turn that is no continuation, or the turn that resumes a goal
    /// paused for it. False when it is an ordinary turn.
    pub(super) async fn start_goal_turn(
        &self,
        input: &Arc<ProviderAdapterV2TurnInput>,
    ) -> Result<bool, CodexFailure> {
        let message = json!({
            "text": input.message.text,
            "attachments": input.message.attachments,
        });
        if let Some(command) = parse_goal_command(&message) {
            self.run_goal_command(input, &command).await?;
            return Ok(true);
        }
        self.reject_if_retired()?;
        let Some(native_thread_id) = native_thread_id_of(&input.provider_thread) else {
            return Ok(false);
        };
        let resumes = self.state().resumes_goal(native_thread_id);
        if resumes {
            self.activate_goal(input, native_thread_id, Some(&input.message))
                .await?;
        }
        Ok(resumes)
    }

    /// `runGoalCommand`. Setting or resuming a goal starts the first goal turn with this run's turn
    /// configuration, since a turn Codex starts by itself reuses the last turn's settings.
    async fn run_goal_command(
        &self,
        input: &Arc<ProviderAdapterV2TurnInput>,
        command: &Value,
    ) -> Result<(), CodexFailure> {
        self.reject_if_retired()?;
        let objective = command["objective"].as_str();
        if let Some(objective) = objective {
            let length = objective.chars().count();
            if length > MAX_OBJECTIVE_CHARS {
                return Err(CodexFailure::ObjectiveTooLong {
                    length,
                    limit: MAX_OBJECTIVE_CHARS,
                });
            }
        }
        let native_thread_id = require_native_thread_id(&input.provider_thread)?;
        let thread = json!({ "threadId": native_thread_id });
        self.state()
            .set_root_thread(native_thread_id, input.provider_thread.clone());
        let goal_of = |answer: &Value| match answer.get("goal") {
            None | Some(Value::Null) => Some(Value::Null),
            Some(goal) => provider_goal(goal),
        };
        let answer = self
            .request_goal(native_thread_id, "thread/goal/get", &thread, goal_of)
            .await?;
        let current = goal_of(&answer).unwrap_or_default();
        let complete = |reply: Option<&str>| {
            self.state().complete_goal_command(Arc::clone(input), reply);
        };
        let kind = command["type"].as_str().unwrap_or_default();
        if kind == "show" {
            if current.is_null() {
                complete(Some(NO_GOAL));
            } else {
                complete(Some(&describe(&current)));
            }
            return Ok(());
        }
        self.state().forget_goal_wake(native_thread_id);
        if kind == "clear" {
            let goal_of = |answer: &Value| answer["cleared"].is_boolean().then_some(Value::Null);
            let answer = self
                .request_goal(native_thread_id, "thread/goal/clear", &thread, goal_of)
                .await?;
            complete((answer["cleared"] == false).then_some(NO_GOAL));
            return Ok(());
        }
        let Some(objective) = objective else {
            if current.is_null() {
                complete(Some(NO_GOAL));
            } else if kind == "pause" {
                self.set_goal_status(native_thread_id, "paused").await?;
                complete(None);
            } else {
                self.activate_goal(input, native_thread_id, None).await?;
            }
            return Ok(());
        };
        let _held = HeldGoalUpdates::hold(self, native_thread_id);
        if !current.is_null() {
            self.request("thread/goal/clear", &thread).await?;
        }
        // Paused until our turn starts, so that Codex cannot start one first.
        let params = json!({
            "threadId": native_thread_id,
            "objective": objective,
            "status": "paused",
        });
        self.set_native_goal(native_thread_id, &params).await?;
        // A bare objective gets echoed back, and "start this goal" gets a create_goal call that
        // Codex rejects because the goal already exists.
        let message = ProviderAdapterV2TurnMessage {
            text: format!(
                "This thread's goal is already set. Do not call create_goal. Start working on it now: {objective}"
            ),
            ..input.message.clone()
        };
        self.activate_goal(input, native_thread_id, Some(&message))
            .await
    }

    /// `activateGoal`: starts a turn and then activates its paused goal, unless a Stop comes first.
    async fn activate_goal(
        &self,
        input: &Arc<ProviderAdapterV2TurnInput>,
        native_thread_id: &str,
        message: Option<&ProviderAdapterV2TurnMessage>,
    ) -> Result<(), CodexFailure> {
        let stopped = {
            let mut state = self.state();
            state.forget_goal_wake(native_thread_id);
            state.begin_activation(native_thread_id)
        };
        let activation = Activation {
            session: self,
            native_thread_id,
            stopped,
        };
        let stopped = || activation.stopped.load(Ordering::SeqCst);
        if let Some(title) = input.app_thread["title"].as_str() {
            self.apply_thread_name(native_thread_id, title).await;
        }
        let codex_input = match message {
            Some(message) => self.to_codex_input(message).await?,
            None => Vec::new(),
        };
        self.start_native_turn(input, &codex_input).await?;
        if stopped() {
            return Ok(());
        }
        self.set_goal_status(native_thread_id, "active").await?;
        if stopped() {
            self.set_goal_status(native_thread_id, "paused").await?;
        }
        Ok(())
    }

    /// `resolveGoalStopTarget`: pauses the goal, then makes `input` name the turn to stop. Codex can
    /// settle the run or go on with a newer turn while it answers. Answers the turns of the run.
    pub(super) async fn resolve_goal_stop(
        &self,
        input: &mut ProviderAdapterV2InterruptInput,
    ) -> Vec<Arc<TurnContext>> {
        let Some(native_thread_id) = native_thread_id_of(&input.provider_thread) else {
            return Vec::new();
        };
        let (mut turns, goal_active) = {
            let state = self.state();
            let requested = state.latest_run_turn_id(&input.provider_turn_id);
            state.stop_activation(native_thread_id);
            (
                state.turns_to_stop(native_thread_id, &requested),
                state.goal_is_active(native_thread_id),
            )
        };
        if goal_active && let Err(failure) = self.set_goal_status(native_thread_id, "paused").await
        {
            tracing::warn!(cause = %failure.into_cause(), "Codex did not pause a goal.");
        }
        let mut state = self.state();
        let provider_turn_id = state.latest_run_turn_id(&input.provider_turn_id);
        turns.extend(state.turns_to_stop(native_thread_id, &provider_turn_id));
        let held = state.stop_held_run(native_thread_id, &provider_turn_id);
        drop(state);
        if held.is_some() {
            input.request_runtime_restart = Some(true);
        }
        input.provider_turn_id = provider_turn_id;
        let mut unique: Vec<Arc<TurnContext>> = Vec::new();
        for turn in turns {
            if !unique.iter().any(|known| Arc::ptr_eq(known, &turn)) {
                unique.push(turn);
            }
        }
        unique
    }

    /// Whether a delegated task will wake the thread of a turn that waits for its goal.
    pub(super) async fn goal_waits_for_wake(&self, native_turn_id: &str) -> bool {
        let thread_id = {
            let state = self.state();
            if !state.holds_for_goal(native_turn_id) {
                return false;
            }
            state.app_thread_of(native_turn_id)
        };
        let session = thread_id.and_then(|id| self.options.mcp_sessions.read(&id));
        match session.and_then(|session| session.has_pending_wake) {
            Some(has_pending_wake) => has_pending_wake().await,
            None => false,
        }
    }

    /// Ends the wait for a continuation that does not come.
    pub(super) async fn expire_goal_hold(&self, native_thread_id: &str, hold_id: u64) {
        tokio::time::sleep(CONTINUATION_GRACE).await;
        let claimed = self.state().claim_hold(native_thread_id, hold_id);
        if let Some(hold) = claimed {
            tracing::warn!(native_thread_id, "Codex did not continue a goal.");
            self.pause_claimed_goal(native_thread_id, hold, false).await;
        }
        self.state().release_hold(native_thread_id, Some(hold_id));
    }

    /// `pauseClaimedGoal`. The hold is claimed already, so an unanswered pause must not keep the run
    /// open.
    pub(super) async fn pause_claimed_goal(
        &self,
        native_thread_id: &str,
        hold: GoalHold,
        waits_for_wake: bool,
    ) {
        let _stop = GoalStop::of_claim(self, native_thread_id);
        let pause = self.set_goal_status(native_thread_id, "paused");
        let paused = timeout(PAUSE_TIMEOUT, pause)
            .await
            .unwrap_or(Err(CodexFailure::TimedOut(PAUSE_TIMEOUT)));
        let mut state = self.state();
        match paused {
            Ok(goal) => {
                if waits_for_wake && goal["status"] == "paused" {
                    state.goal_paused_for_wake(native_thread_id);
                }
                state.emit_goal_update(native_thread_id);
            }
            Err(failure) => {
                tracing::warn!(cause = %failure.into_cause(), "Codex did not pause a goal.");
            }
        }
        state.settle_hold(hold, SettledTurnStatus::Completed);
    }

    /// Stops a turn that Codex started for a goal without a run to own it.
    pub(super) async fn stop_orphan_goal_turn(
        &self,
        native_thread_id: &str,
        native_turn_id: &str,
    ) -> Result<(), CodexFailure> {
        let params = json!({ "threadId": native_thread_id, "status": "paused" });
        if let Err(failure) = self.request("thread/goal/set", &params).await {
            tracing::warn!(cause = %failure.into_cause(), "Codex did not pause a goal.");
        }
        let params = json!({ "threadId": native_thread_id, "turnId": native_turn_id });
        self.request("turn/interrupt", &params).await?;
        Ok(())
    }
}
