//! A thread's goal, and the runs that stay open while Codex works towards one turn after turn.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ortres_provider::adapter_event::{
    ProviderAdapterV2Event, ProviderThreadUpdated, SettledTurnStatus, TurnTerminal,
    TurnTerminalSettled,
};
use ortres_provider::provider_adapter_input::ProviderAdapterV2TurnInput;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::super::params::native_thread_id_of;
use super::super::{CODEX_PROVIDER, codex_timestamp, now_iso};
use super::turns::TurnContext;
use super::{ActiveTurn, Chore, State, text_of};

/// `CodexGoalHold`: a completed turn whose run waits for the next turn Codex starts for the goal.
pub struct GoalHold {
    id: u64,
    pub context: Arc<TurnContext>,
    terminal: TurnTerminalSettled,
    /// The turn's completed record, which shows once the wait is over.
    record: Value,
    /// Names the provider turn that continues the run; dropped when none does.
    next: watch::Sender<Option<String>>,
}

#[derive(Default)]
pub(super) struct Goals {
    /// `goalsByNativeThread`; null for a thread known to have none.
    by_thread: HashMap<String, Value>,
    /// `rootProviderThreads`.
    root_threads: HashMap<String, Value>,
    holds: HashMap<String, GoalHold>,
    last_hold_id: u64,
    /// `continuedRuns`: the turns of each run that has more than one, oldest first.
    runs: Vec<Vec<Arc<TurnContext>>>,
    /// `goalActivations`: whether a Stop came while a goal was being started.
    activations: HashMap<String, Arc<AtomicBool>>,
    /// `goalStops`: held runs must not complete while a Stop resolves its target.
    stops: HashMap<String, usize>,
    /// `goalsPausedForWake`: the next ordinary turn resumes these.
    paused_for_wake: HashSet<String>,
    /// `goalUpdatesHeld`: setting a goal passes through cleared and paused states; only the result
    /// shows.
    held_updates: HashSet<String>,
}

impl Goals {
    fn is_active(&self, native_thread_id: &str) -> bool {
        self.has_status(native_thread_id, "active")
    }

    fn has_status(&self, native_thread_id: &str, status: &str) -> bool {
        self.by_thread
            .get(native_thread_id)
            .is_some_and(|goal| goal["status"] == status)
    }

    fn run_of(&self, provider_turn_id: &str) -> Option<&Vec<Arc<TurnContext>>> {
        self.runs.iter().find(|run| {
            run.iter()
                .any(|turn| turn.provider_turn_id == provider_turn_id)
        })
    }
}

/// `providerGoalFromCodex`; `None` when Codex sent something else.
pub fn provider_goal(goal: &Value) -> Option<Value> {
    let objective = text_of(goal, "objective")?.trim();
    let status = match text_of(goal, "status")? {
        "usageLimited" => "usage_limited",
        "budgetLimited" => "budget_limited",
        status @ ("active" | "paused" | "blocked" | "complete") => status,
        _ => return None,
    };
    let tokens_used = goal["tokensUsed"].as_i64()?.max(0);
    let time_used_seconds = goal["timeUsedSeconds"].as_i64()?.max(0);
    if objective.is_empty() {
        return Some(Value::Null);
    }
    Some(json!({
        "objective": objective,
        "status": status,
        "tokensUsed": tokens_used,
        "tokenBudget": goal["tokenBudget"],
        "timeUsedSeconds": time_used_seconds,
    }))
}

impl State {
    // The goal of a thread.

    pub fn set_goal(&mut self, native_thread_id: &str, goal: Value) {
        self.goals
            .by_thread
            .insert(native_thread_id.to_owned(), goal);
    }

    pub fn goal_is_active(&self, native_thread_id: &str) -> bool {
        self.goals.is_active(native_thread_id)
    }

    /// `emitGoalUpdate`.
    pub fn emit_goal_update(&mut self, native_thread_id: &str) {
        if self.goals.held_updates.contains(native_thread_id) {
            return;
        }
        let (Some(goal), Some(provider_thread)) = (
            self.goals.by_thread.get(native_thread_id),
            self.goals.root_threads.get_mut(native_thread_id),
        ) else {
            return;
        };
        if provider_thread["goal"] == *goal {
            return;
        }
        provider_thread["goal"] = goal.clone();
        provider_thread["updatedAt"] = json!(now_iso());
        let provider_thread = provider_thread.clone();
        self.emit(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver: CODEX_PROVIDER.to_owned(),
                provider_thread,
                pending_background_work: None,
                session_scoped: None,
                retained_native_turn_ids: None,
            },
        ));
    }

    pub fn hold_goal_updates(&mut self, native_thread_id: &str) {
        self.goals.held_updates.insert(native_thread_id.to_owned());
    }

    /// `releaseGoalUpdates`.
    pub fn release_goal_updates(&mut self, native_thread_id: &str) {
        self.goals.held_updates.remove(native_thread_id);
        self.emit_goal_update(native_thread_id);
    }

    /// Answers the record that was known before.
    pub fn set_root_thread(
        &mut self,
        native_thread_id: &str,
        provider_thread: Value,
    ) -> Option<Value> {
        self.goals
            .root_threads
            .insert(native_thread_id.to_owned(), provider_thread)
    }

    pub fn root_thread(&self, native_thread_id: &str) -> Option<&Value> {
        self.goals.root_threads.get(native_thread_id)
    }

    /// `rememberRootProviderThread`.
    pub(super) fn remember_root_thread(&mut self, provider_thread: &Value) {
        if let Some(native_thread_id) = native_thread_id_of(provider_thread) {
            self.set_root_thread(native_thread_id, provider_thread.clone());
            self.emit_goal_update(native_thread_id);
        }
    }

    /// `thread/goal/updated`.
    pub fn goal_updated(&mut self, payload: &Value) {
        if let (Some(native_thread_id), Some(goal)) = (
            text_of(payload, "threadId"),
            provider_goal(&payload["goal"]),
        ) {
            self.set_goal(native_thread_id, goal);
            self.emit_goal_update(native_thread_id);
            if payload["goal"]["status"] != "active" {
                self.release_hold(native_thread_id, None);
            }
        }
    }

    /// `thread/goal/cleared`.
    pub fn goal_cleared(&mut self, payload: &Value) {
        if let Some(native_thread_id) = text_of(payload, "threadId") {
            self.set_goal(native_thread_id, Value::Null);
            self.emit_goal_update(native_thread_id);
            self.release_hold(native_thread_id, None);
        }
    }

    pub fn goal_paused_for_wake(&mut self, native_thread_id: &str) {
        self.goals
            .paused_for_wake
            .insert(native_thread_id.to_owned());
    }

    pub fn forget_goal_wake(&mut self, native_thread_id: &str) {
        self.goals.paused_for_wake.remove(native_thread_id);
    }

    /// Whether the next ordinary turn resumes the thread's goal.
    pub fn resumes_goal(&self, native_thread_id: &str) -> bool {
        self.goals.paused_for_wake.contains(native_thread_id)
            && self.goals.has_status(native_thread_id, "paused")
    }

    /// Fast first turns are held until the goal they are for is active.
    pub fn begin_activation(&mut self, native_thread_id: &str) -> Arc<AtomicBool> {
        let stopped = Arc::new(AtomicBool::new(false));
        self.goals
            .activations
            .insert(native_thread_id.to_owned(), Arc::clone(&stopped));
        stopped
    }

    pub fn end_activation(&mut self, native_thread_id: &str, activation: &Arc<AtomicBool>) {
        let current = self.goals.activations.get(native_thread_id);
        if current.is_some_and(|current| Arc::ptr_eq(current, activation)) {
            self.goals.activations.remove(native_thread_id);
        }
        if !self.goals.is_active(native_thread_id) {
            self.release_hold(native_thread_id, None);
        }
    }

    pub fn stop_activation(&self, native_thread_id: &str) {
        if let Some(stopped) = self.goals.activations.get(native_thread_id) {
            stopped.store(true, Ordering::SeqCst);
        }
    }

    pub fn begin_goal_stop(&mut self, native_thread_id: &str) {
        *self
            .goals
            .stops
            .entry(native_thread_id.to_owned())
            .or_default() += 1;
    }

    pub(super) fn goal_is_stopping(&self, native_thread_id: &str) -> bool {
        self.goals.stops.contains_key(native_thread_id)
    }

    pub fn end_goal_stop(&mut self, native_thread_id: &str) {
        if let Some(stops) = self.goals.stops.get_mut(native_thread_id) {
            *stops -= 1;
            if *stops == 0 {
                self.goals.stops.remove(native_thread_id);
            }
        }
    }

    // The runs that go on with another turn.

    /// `latestRunTurnId`.
    pub fn latest_run_turn_id(&self, provider_turn_id: &str) -> String {
        self.goals
            .run_of(provider_turn_id)
            .and_then(|run| run.last())
            .map_or(provider_turn_id, |turn| &turn.provider_turn_id)
            .to_owned()
    }

    /// The turns of the run that `context` belongs to.
    pub(super) fn run_turns(&self, context: &Arc<TurnContext>) -> Vec<Arc<TurnContext>> {
        self.goals
            .run_of(&context.provider_turn_id)
            .cloned()
            .unwrap_or_else(|| vec![Arc::clone(context)])
    }

    /// The turns of the run that a Stop names, also when the run settles before the Stop acts.
    pub fn turns_to_stop(
        &self,
        native_thread_id: &str,
        provider_turn_id: &str,
    ) -> Vec<Arc<TurnContext>> {
        let run = self.goals.run_of(provider_turn_id).into_iter().flatten();
        let active = self.turns.active.values().map(|turn| &turn.context);
        let held = self.goals.holds.get(native_thread_id);
        run.chain(
            active
                .chain(held.map(|hold| &hold.context))
                .filter(|context| context.provider_turn_id == provider_turn_id),
        )
        .cloned()
        .collect()
    }

    /// Whether a completed turn waits for the next one Codex starts for the thread's goal.
    pub fn holds_for_goal(&self, native_turn_id: &str) -> bool {
        let Some(turn) = self.turns.active.get(native_turn_id) else {
            return false;
        };
        let Some(native_thread_id) = turn.context.native_thread_id() else {
            return false;
        };
        let activates = self
            .goals
            .activations
            .get(native_thread_id)
            .is_some_and(|stopped| !stopped.load(Ordering::SeqCst));
        turn.context.subagent.is_none()
            && !self.interrupting.contains(native_turn_id)
            && (self.goals.is_active(native_thread_id) || activates)
    }

    pub(super) fn hold_run(
        &mut self,
        context: &Arc<TurnContext>,
        terminal: TurnTerminalSettled,
        record: Value,
        waits_for_wake: bool,
    ) {
        let Some(native_thread_id) = context.native_thread_id().map(str::to_owned) else {
            return;
        };
        self.goals.last_hold_id += 1;
        let id = self.goals.last_hold_id;
        let hold = GoalHold {
            id,
            context: Arc::clone(context),
            terminal,
            record,
            next: watch::Sender::new(None),
        };
        self.goals.holds.insert(native_thread_id.clone(), hold);
        // A continuation turn would only report that the delegated task is still running.
        let claimed = if waits_for_wake {
            self.claim_hold(&native_thread_id, id)
        } else {
            None
        };
        self.chore(match claimed {
            Some(hold) => Chore::PauseGoalForWake {
                native_thread_id,
                hold: Box::new(hold),
            },
            None => Chore::ExpireGoalHold {
                native_thread_id,
                hold_id: id,
            },
        });
    }

    /// `claimGoalHold`. A goal must not read as active once its run ends. Claiming the hold first
    /// makes a turn Codex starts during the pause an orphan, which is stopped. Whoever claims it
    /// ends the goal stop this begins.
    pub fn claim_hold(&mut self, native_thread_id: &str, id: u64) -> Option<GoalHold> {
        let goals = &mut self.goals;
        let held = goals.holds.get(native_thread_id)?;
        if held.id != id
            || goals.stops.contains_key(native_thread_id)
            || !goals.is_active(native_thread_id)
        {
            return None;
        }
        let hold = goals.holds.remove(native_thread_id);
        self.begin_goal_stop(native_thread_id);
        hold
    }

    /// `releaseGoalHold`: completes a held run, or only the hold with `id`.
    pub fn release_hold(&mut self, native_thread_id: &str, id: Option<u64>) {
        let goals = &mut self.goals;
        if goals.stops.contains_key(native_thread_id)
            || goals
                .holds
                .get(native_thread_id)
                .is_none_or(|hold| id.is_some_and(|id| hold.id != id))
        {
            return;
        }
        if let Some(hold) = goals.holds.remove(native_thread_id) {
            self.settle_hold(hold, SettledTurnStatus::Completed);
        }
    }

    /// Ends the held run when it is the one a Stop names.
    pub fn stop_held_run(
        &mut self,
        native_thread_id: &str,
        provider_turn_id: &str,
    ) -> Option<Arc<TurnContext>> {
        let held = self.goals.holds.get(native_thread_id)?;
        if held.context.provider_turn_id != provider_turn_id {
            return None;
        }
        let hold = self.goals.holds.remove(native_thread_id)?;
        let context = Arc::clone(&hold.context);
        self.settle_hold(hold, SettledTurnStatus::Interrupted);
        Some(context)
    }

    /// `settleGoalHold`, for a hold that nobody can adopt any more.
    pub fn settle_hold(&mut self, hold: GoalHold, status: SettledTurnStatus) {
        let GoalHold {
            context,
            mut terminal,
            record,
            ..
        } = hold;
        self.emit(context.updated(record));
        terminal.status = status;
        self.emit_root_terminal(&context, TurnTerminal::Settled(terminal));
        if status == SettledTurnStatus::Completed {
            self.chore(Chore::SamplePromptSuggestion { context });
        }
    }

    /// `heldGoalTurn`: what tells which turn continues a held run.
    pub fn held_run(
        &self,
        native_thread_id: &str,
        provider_turn_id: &str,
    ) -> Option<watch::Receiver<Option<String>>> {
        let hold = self.goals.holds.get(native_thread_id)?;
        (hold.context.provider_turn_id == provider_turn_id).then(|| hold.next.subscribe())
    }

    /// `turn/started` for a turn nobody asked for; false when it has nothing to do with a goal.
    pub(super) fn goal_turn_started(
        &mut self,
        native_thread_id: &str,
        native_turn_id: &str,
        started_at: &str,
    ) -> bool {
        if let Some(hold) = self.goals.holds.remove(native_thread_id) {
            let GoalHold {
                context,
                record,
                next,
                ..
            } = hold;
            self.emit(context.updated(record));
            let mut input: ProviderAdapterV2TurnInput = (*context.input).clone();
            input.provider_turn_ordinal = context.ordinal + 1;
            self.register_root_turn(
                Arc::new(input),
                native_turn_id,
                started_at.to_owned(),
                false,
            );
            if let Some(turn) = self.turns.active.get(native_turn_id) {
                let continued = Arc::clone(&turn.context);
                next.send_replace(Some(continued.provider_turn_id.clone()));
                self.continue_run(context, continued);
            }
            return true;
        }
        // Such a turn must not work without an owning run.
        let orphan = self.goals.root_threads.contains_key(native_thread_id)
            && (self.goals.is_active(native_thread_id)
                || self.goals.stops.contains_key(native_thread_id));
        if orphan {
            tracing::warn!(
                native_thread_id,
                native_turn_id,
                "Codex started a goal turn that belongs to no run."
            );
            self.chore(Chore::StopOrphanGoalTurn {
                native_thread_id: native_thread_id.to_owned(),
                native_turn_id: native_turn_id.to_owned(),
            });
        }
        orphan
    }

    /// Makes `next` the latest turn of the run that `previous` belongs to.
    pub(super) fn continue_run(&mut self, previous: Arc<TurnContext>, next: Arc<TurnContext>) {
        let run = self.goals.runs.iter_mut().find(|run| {
            run.iter()
                .any(|turn| turn.provider_turn_id == previous.provider_turn_id)
        });
        match run {
            Some(run) => run.push(next),
            None => self.goals.runs.push(vec![previous, next]),
        }
    }

    /// `emitRootTerminal`.
    pub(super) fn emit_root_terminal(
        &mut self,
        context: &Arc<TurnContext>,
        terminal: TurnTerminal,
    ) {
        let completed = matches!(
            &terminal,
            TurnTerminal::Settled(settled) if settled.status == SettledTurnStatus::Completed
        );
        let unpublished = if self.awaits_reset(context, &terminal) {
            Some(terminal)
        } else {
            self.publish_root_terminal(context, terminal);
            None
        };
        if !completed {
            let run = self.run_turns(context);
            self.terminalized_non_completed
                .extend(run.iter().map(|turn| turn.native_turn_id.clone()));
        }
        self.goals.runs.retain(|run| {
            !run.iter()
                .any(|turn| turn.provider_turn_id == context.provider_turn_id)
        });
        if let Some(thread) = context
            .native_thread_id()
            .and_then(|id| self.goals.root_threads.get_mut(id))
        {
            thread["status"] = json!("idle");
        }
        if let Some(terminal) = unpublished {
            self.chore(Chore::ReadUsageReset {
                context: Arc::clone(context),
                terminal: Box::new(terminal),
            });
        }
    }

    /// `completeGoalCommandTurn`: settles a `/goal` turn that never reaches Codex. State changes
    /// reply through the goal row, so they have no `reply`.
    pub fn complete_goal_command(
        &mut self,
        input: Arc<ProviderAdapterV2TurnInput>,
        reply: Option<&str>,
    ) {
        let now = now_iso();
        let native_id = format!("goal-command:{}", input.attempt_id);
        let context = Arc::new(TurnContext::of_root(
            input,
            &native_id,
            now.clone(),
            false,
            None,
        ));
        let record = |status: &str, completed_at: Option<&str>| {
            let mut record = context.record(status, completed_at);
            record["nativeTurnRef"] = Value::Null;
            context.updated(record)
        };
        self.emit(record("running", None));
        self.remember_root_thread(&context.provider_thread);
        let mut turn = ActiveTurn::new(Arc::clone(&context));
        if let Some(reply) = reply {
            turn.agent_message(&native_id, reply, true)
                .emit(&self.events, true);
        }
        self.emit(record("completed", Some(&now)));
        let terminal = self.root_terminal(&turn, "completed", &now, &Value::Null, None);
        self.emit_root_terminal(&context, terminal);
    }

    /// `turn/started` for whatever no `turn/start` of ours is waiting for.
    pub(super) fn unrequested_turn_started(
        &mut self,
        native_thread_id: &str,
        native_turn_id: &str,
        started_at: &Value,
    ) {
        let started_at = codex_timestamp(started_at);
        if !self.goal_turn_started(native_thread_id, native_turn_id, &started_at) {
            self.child_turn_started(native_thread_id, native_turn_id, started_at);
        }
    }
}
