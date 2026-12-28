//! `interruptTurn`: stops a turn, the children that work for it and the commands they left running.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{join_all, try_join_all};
use ortres_provider::codex_app_server::errors::CodexAppServerError;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2InterruptInput;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::super::params::native_thread_id_of;
use super::super::state::{Signal, Terminal, TurnContext};
use super::super::{CODEX_PROVIDER, CodexFailure};
use super::goals::GoalStop;
use super::mcp::is_thread_not_found;
use super::{CodexSession, closed, protocol_error, provider_thread_id, require_native_thread_id};

/// `CODEX_STOP_CONFIRM_TIMEOUT_MS`.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// A turn that a Stop ends, and what says that it ended.
#[derive(Clone)]
struct Target {
    context: Arc<TurnContext>,
    ended: Signal,
}

/// One call of `interruptTurn`.
#[derive(Clone)]
struct Stop {
    /// The turn asked for and the others of its run; their children belong to the Stop too, also those that start later.
    roots: Vec<Arc<TurnContext>>,
    targets: Vec<Target>,
    /// Whether an earlier Stop already waits for one of the turns.
    joined: bool,
    attempted: HashSet<Terminal>,
    contained: HashSet<Terminal>,
}

enum Delivered {
    Confirmed,
    /// Codex has not ended the turn yet; whatever ends it later settles the rest of the Stop.
    Deferred,
}

impl Stop {
    fn contexts(&self) -> Vec<Arc<TurnContext>> {
        self.targets
            .iter()
            .map(|target| Arc::clone(&target.context))
            .collect()
    }

    fn tracks(&self, context: &TurnContext) -> bool {
        self.targets
            .iter()
            .any(|target| target.context.native_turn_id == context.native_turn_id)
    }

    fn is_root(&self, context: &Arc<TurnContext>) -> bool {
        self.roots.iter().any(|root| Arc::ptr_eq(root, context))
    }
}

async fn all_ended(targets: Vec<Target>) {
    for target in targets {
        target.ended.wait().await;
    }
}

impl CodexSession {
    /// `interruptTurn`. The Stop is a task of its own: when the caller gives up, it still settles
    /// what it began.
    pub async fn interrupt_turn(
        self: &Arc<Self>,
        input: ProviderAdapterV2InterruptInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let provider_thread_id = provider_thread_id(&input.provider_thread);
        let provider_turn_id = input.provider_turn_id.clone();
        let (caller, caller_gone) = oneshot::channel::<()>();
        let stopping = tokio::spawn(Arc::clone(self).stop(input, caller_gone)).await;
        drop(caller);
        let cause = match stopping {
            Ok(Ok(Delivered::Confirmed)) => return Ok(()),
            Ok(Ok(Delivered::Deferred)) => {
                return Err(ProviderAdapterV2Error::InterruptTimeout {
                    driver: CODEX_PROVIDER.to_owned(),
                    provider_thread_id,
                    provider_turn_id,
                    timeout_ms: CONFIRM_TIMEOUT.as_secs_f64() * 1000.0,
                });
            }
            Ok(Err(failure)) => failure.into_cause(),
            Err(_) => Box::new(json!({ "message": "The Stop ended early." })),
        };
        Err(ProviderAdapterV2Error::Interrupt {
            driver: CODEX_PROVIDER.to_owned(),
            provider_thread_id,
            provider_turn_id,
            cause: Some(cause),
        })
    }

    async fn stop(
        self: Arc<Self>,
        mut input: ProviderAdapterV2InterruptInput,
        mut caller_gone: oneshot::Receiver<()>,
    ) -> Result<Delivered, CodexFailure> {
        let starting = native_thread_id_of(&input.provider_thread).and_then(|native_thread_id| {
            let state = self.state();
            let latest = state.latest_run_turn_id(&input.provider_turn_id);
            state.starting_retry(native_thread_id, &latest)
        });
        if let Some((_, next)) = &starting {
            let started = tokio::select! {
                started = timeout(REQUEST_TIMEOUT, next.wait()) => started.is_ok(),
                _ = &mut caller_gone => return Ok(Delivered::Confirmed),
            };
            if !started {
                return Err(protocol_error(
                    "Codex did not start the capacity retry within 10 seconds; Stop could not be delivered.".to_owned(),
                )
                .into());
            }
        }
        let _goal_stop = GoalStop::begin(&self, &input.provider_thread);
        let mut goal_turns = tokio::select! {
            goal_turns = self.resolve_goal_stop(&mut input) => goal_turns,
            _ = &mut caller_gone => return Ok(Delivered::Confirmed),
        };
        if let Some((context, _)) = starting
            && !goal_turns.iter().any(|turn| Arc::ptr_eq(turn, &context))
        {
            goal_turns.push(context);
        }
        let Some(mut stop) = self.plan_stop(&input, goal_turns)? else {
            return Ok(Delivered::Confirmed);
        };
        let outcome = tokio::select! {
            outcome = self.deliver(&mut stop) => Some(outcome),
            _ = caller_gone => None,
        };
        match outcome {
            Some(Ok(Delivered::Deferred)) => Ok(Delivered::Deferred),
            Some(Ok(Delivered::Confirmed)) => {
                self.state().forget_stops(&stop.contexts());
                Ok(Delivered::Confirmed)
            }
            failed => {
                // Neither a caller's deadline nor a failed retry of a pending Stop confirms that
                // the turn ended.
                let waits = failed.is_none() || stop.joined;
                if !(waits && self.defer(&stop)) {
                    self.finish_lineage(&mut stop).await;
                    self.state().forget_stops(&stop.contexts());
                }
                failed.unwrap_or(Ok(Delivered::Confirmed))
            }
        }
    }

    /// The turns to stop; `None` when there are none and that is fine.
    fn plan_stop(
        &self,
        input: &ProviderAdapterV2InterruptInput,
        goal_turns: Vec<Arc<TurnContext>>,
    ) -> Result<Option<Stop>, CodexFailure> {
        let restart = input.request_runtime_restart == Some(true);
        let thread_id = provider_thread_id(&input.provider_thread);
        let mut state = self.state();
        let turns = state.turn_snapshot();
        let settled_of_thread =
            |context: &Arc<TurnContext>| restart && context.provider_thread_id() == thread_id;
        let root = turns
            .active
            .iter()
            .find(|context| context.provider_turn_id == input.provider_turn_id)
            .or_else(|| {
                turns
                    .settled
                    .iter()
                    .find(|context| settled_of_thread(context))
            })
            .cloned();
        let is_root = |context: &Arc<TurnContext>| {
            root.as_ref().is_some_and(|root| Arc::ptr_eq(root, context))
        };
        let mut stop = Stop {
            roots: goal_turns,
            targets: Vec::new(),
            joined: false,
            attempted: HashSet::new(),
            contained: HashSet::new(),
        };
        if let Some(root) = &root
            && !stop.is_root(root)
        {
            stop.roots.push(Arc::clone(root));
        }
        let mut contexts: Vec<_> = root.iter().cloned().collect();
        for context in &turns.active {
            if !is_root(context) && state.in_lineage(&stop.roots, context) {
                contexts.push(Arc::clone(context));
            }
        }
        for context in &turns.settled {
            if !is_root(context)
                && (settled_of_thread(context) || state.in_lineage(&stop.roots, context))
            {
                contexts.push(Arc::clone(context));
            }
        }
        if contexts.is_empty() {
            if restart {
                return Ok(None);
            }
            return Err(protocol_error(format!(
                "Provider turn {} is not active and cannot be interrupted.",
                input.provider_turn_id
            ))
            .into());
        }
        for context in contexts {
            let (ended, joined) = state.track_stop(&context);
            stop.joined |= joined;
            stop.targets.push(Target { context, ended });
        }
        Ok(Some(stop))
    }

    async fn deliver(self: &Arc<Self>, stop: &mut Stop) -> Result<Delivered, CodexFailure> {
        for context in stop.contexts() {
            if self.state().waits_for_capacity(&context) {
                self.state().interrupt(&context);
                continue;
            }
            // Codex accepted a queued turn; it can only be interrupted once it runs.
            if let Some(start) = &context.native_start
                && timeout(REQUEST_TIMEOUT, start.wait()).await.is_err()
            {
                return Err(protocol_error(
                    "Codex did not start the queued turn within 10 seconds; Stop could not be delivered.".to_owned(),
                )
                .into());
            }
            let runs = self.state().runs(&context);
            if runs {
                self.interrupt_native(&context).await?;
            }
        }
        let ended = all_ended(stop.targets.clone());
        let (_, confirmed) = tokio::join!(
            self.terminate_terminals(stop),
            timeout(CONFIRM_TIMEOUT, ended)
        );
        if confirmed.is_err() && self.defer(stop) {
            return Ok(Delivered::Deferred);
        }
        self.settle_stop(stop).await?;
        Ok(Delivered::Confirmed)
    }

    async fn interrupt_native(&self, context: &TurnContext) -> Result<(), CodexFailure> {
        let params = json!({
            "threadId": require_native_thread_id(&context.provider_thread)?,
            "turnId": context.native_turn_id,
        });
        self.request("turn/interrupt", &params).await?;
        Ok(())
    }

    /// `deferToActiveRoots`: false when no root turn runs any more.
    fn defer(self: &Arc<Self>, stop: &Stop) -> bool {
        let roots: Vec<Target> = {
            let state = self.state();
            let targets = stop.targets.iter();
            targets
                .filter(|target| stop.is_root(&target.context) && state.runs(&target.context))
                .cloned()
                .collect()
        };
        if roots.is_empty() {
            return false;
        }
        for root in &roots {
            tracing::warn!(
                provider_session_id = self.provider_session_id,
                provider_turn_id = root.context.provider_turn_id,
                native_turn_id = root.context.native_turn_id,
                "Codex has not confirmed a Stop."
            );
        }
        let session = Arc::downgrade(self);
        let is_closed = self.closed.subscribe();
        let mut stop = stop.clone();
        tokio::spawn(async move {
            let ended = tokio::select! {
                () = all_ended(roots) => true,
                () = closed(is_closed) => false,
            };
            let Some(session) = session.upgrade() else {
                return;
            };
            if ended && let Err(failure) = session.settle_stop(&mut stop).await {
                tracing::warn!(cause = %failure.into_cause(), "A late Codex Stop did not settle.");
            }
            session.state().forget_stops(&stop.contexts());
        });
        true
    }

    /// `settleInterruptedLineage`.
    async fn settle_stop(&self, stop: &mut Stop) -> Result<(), CodexFailure> {
        self.interrupt_late_children(stop).await?;
        self.finish_lineage(stop).await;
        self.terminate_terminals(stop).await?;
        self.state().stop_settled_work(&stop.contexts());
        Ok(())
    }

    /// The turns of the Stop that run, and those among them that began since it last looked. The
    /// Stop tracks the latter from now on.
    fn track_new(
        &self,
        stop: &mut Stop,
        with_roots: bool,
    ) -> (Vec<Arc<TurnContext>>, Vec<Arc<TurnContext>>) {
        let mut state = self.state();
        let mut lineage = state.turn_snapshot().active;
        lineage.retain(|context| {
            (with_roots || !stop.is_root(context)) && state.in_lineage(&stop.roots, context)
        });
        let mut fresh = Vec::new();
        for context in &lineage {
            if !stop.tracks(context) {
                let (ended, joined) = state.track_stop(context);
                stop.joined |= joined;
                stop.targets.push(Target {
                    context: Arc::clone(context),
                    ended,
                });
                fresh.push(Arc::clone(context));
            }
        }
        (lineage, fresh)
    }

    /// `interruptLateDescendants`.
    async fn interrupt_late_children(&self, stop: &mut Stop) -> Result<(), CodexFailure> {
        let (_, fresh) = self.track_new(stop, false);
        let mut interrupts = Vec::new();
        for context in &fresh {
            interrupts.push(self.interrupt_native(context));
        }
        match timeout(REQUEST_TIMEOUT, try_join_all(interrupts)).await {
            Ok(interrupted) => interrupted.map(|_| ()),
            Err(_) => {
                tracing::warn!("Codex did not answer the Stop of late child turns.");
                Ok(())
            }
        }
    }

    /// `finalizeRemainingInterruptLineage`: ends the turns that Codex does not end itself.
    async fn finish_lineage(&self, stop: &mut Stop) {
        loop {
            let (lineage, fresh) = self.track_new(stop, true);
            if lineage.is_empty() {
                return;
            }
            let mut interrupts = Vec::new();
            for context in &fresh {
                interrupts.push(self.interrupt_native(context));
            }
            match timeout(REQUEST_TIMEOUT, join_all(interrupts)).await {
                Ok(results) => {
                    for failure in results.into_iter().filter_map(Result::err) {
                        tracing::warn!(cause = %failure.into_cause(), "Codex did not stop a remaining turn.");
                    }
                }
                Err(_) => tracing::warn!("Codex did not answer the Stop of remaining turns."),
            }
            for context in &lineage {
                self.state().interrupt(context);
            }
        }
    }

    /// `terminateTrackedTerminals`: tries every terminal and answers the first failure.
    async fn terminate_terminals(&self, stop: &mut Stop) -> Result<(), CodexFailure> {
        let mut terminals = self.state().terminals_of(&stop.contexts());
        terminals.retain(|terminal| !stop.contained.contains(terminal));
        terminals.sort_by_key(|terminal| stop.attempted.contains(terminal));
        let mut result = Ok(());
        for terminal in terminals {
            stop.attempted.insert(terminal.clone());
            let terminated = timeout(REQUEST_TIMEOUT, self.terminate_terminal(&terminal))
                .await
                .unwrap_or(Err(CodexFailure::TimedOut(REQUEST_TIMEOUT)));
            match terminated {
                Ok(()) => {
                    stop.contained.insert(terminal);
                }
                Err(failure) => result = result.and(Err(failure)),
            }
        }
        result
    }

    /// `terminateBackgroundTerminal`.
    async fn terminate_terminal(&self, terminal: &Terminal) -> Result<(), CodexFailure> {
        let method = "thread/backgroundTerminals/terminate";
        let params = json!({
            "threadId": terminal.native_thread_id,
            "processId": terminal.process_id,
        });
        let answer = match self.request(method, &params).await {
            Ok(answer) => answer,
            // Terminals end with the app-server, and with their thread when it is unloaded.
            Err(CodexFailure::AppServer(
                CodexAppServerError::ProcessExited { .. } | CodexAppServerError::InputStreamEnded,
            )) => return Ok(()),
            Err(failure) if is_thread_not_found(&failure) => return Ok(()),
            Err(failure) => return Err(failure),
        };
        let terminated = answer["terminated"]
            .as_bool()
            .ok_or(CodexFailure::InvalidResponse(method))?;
        if terminated {
            return Ok(());
        }
        let process_id = &terminal.process_id;
        let live = self
            .live_terminals(&terminal.native_thread_id, Some(process_id))
            .await?;
        if live.contains(process_id) {
            return Err(protocol_error(format!(
                "Codex background terminal {process_id} remained active after termination."
            ))
            .into());
        }
        Ok(())
    }

    /// The process ids of a thread's background terminals, up to the page that has `wanted`.
    pub(super) async fn live_terminals(
        &self,
        native_thread_id: &str,
        wanted: Option<&str>,
    ) -> Result<HashSet<String>, CodexFailure> {
        let method = "thread/backgroundTerminals/list";
        let unreadable = || CodexFailure::InvalidResponse(method);
        let mut live = HashSet::new();
        let mut params = json!({ "threadId": native_thread_id });
        loop {
            let page = self.request(method, &params).await?;
            for terminal in page["data"].as_array().ok_or_else(unreadable)? {
                let process_id = terminal["processId"].as_str().ok_or_else(unreadable)?;
                live.insert(process_id.to_owned());
            }
            if wanted.is_some_and(|wanted| live.contains(wanted)) {
                return Ok(live);
            }
            match page.get("nextCursor") {
                Some(Value::Null) => return Ok(live),
                Some(Value::String(cursor)) => params["cursor"] = json!(cursor),
                _ => return Err(unreadable()),
            }
        }
    }
}
