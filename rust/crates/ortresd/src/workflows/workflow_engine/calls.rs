//! The calls of the service that change a run: signals and answers, cancel and resume, hooks, and
//! what the engine does for them.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_provider::provider_failure::encode_uri_component;
use serde_json::{Value, json};

use super::turns::{TurnWatch, settle_turn};
use super::{Core, DOWN, Done, Fault, Held, NOT_OUR_RUN, Payload, hold, lock, runs};
use crate::scheduled_tasks::webhook_verification::constant_time_equals;
use crate::workflows::options::{duration_of, format_iso_after, js_string};
use crate::workflows::run_references::step_references;
use crate::workflows::step_services::{EveryoneAt, RunFilter, RunSummary, for_step};
use crate::workflows::workflow::ask_kinds::{END_STEP, RunEnd};
use crate::workflows::workflow::{Cause, EndOutcome, text};
use crate::workflows::workflow_store::waits::MailPut;
use crate::workflows::workflow_store::{
    CurrentPause, MailDeliverOutcome, RunRow, RunningThread, WaitRow, json_text, json_value,
};
use crate::workflows::workflows::{
    Delivery, SignalAddress, SignalOptions, SignalOutcome, StartOptions, StartResult,
    WorkflowHookBusyError, WorkflowNotRegisteredError,
};

const DEFAULT_SIGNAL_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const RESUME_LOOK_EVERY: Duration = Duration::from_millis(25);
const RESUME_LOOKS: u32 = 80;
const CANCEL_WAITS: Duration = Duration::from_secs(30);
/// Delivery ids that common senders put on a request and keep when they send it again.
const DELIVERY_HEADERS: [&str; 6] = [
    "x-github-delivery",
    "x-gitea-delivery",
    "x-gitlab-event-uuid",
    "linear-delivery",
    "webhook-id",
    "idempotency-key",
];
/// The relay's limit for one hook, kept here too: a hook's URL can be called without the relay.
const HOOK_RUNS_PER_MINUTE: usize = 60;

impl Core {
    /// The engine would replay a paused run for the wake and run its failed step again unasked.
    /// The claim keeps the value, and the resume sends it.
    pub(super) async fn wake(self: &Arc<Self>, wait: &WaitRow, value: Value) -> Done<()> {
        if lock(&self.resuming).contains(&wait.run_id) {
            return Ok(());
        }
        let run = self.store.run(&wait.run_id).await?;
        if run.is_some_and(|run| run.status == "paused") {
            return Ok(());
        }
        Ok(runs::succeed(self, &wait.token, value).await?)
    }

    /// Whether a wait for `value` takes it, or what it does not fit.
    async fn fits(&self, wait: &WaitRow, value_json: &str) -> Done<Result<(), String>> {
        let schema = json_value(&wait.schema_json)?;
        Ok(self.schemas.check(schema, value_json.to_owned()).await)
    }

    pub(super) async fn signal(
        self: &Arc<Self>,
        address: SignalAddress,
        value: Value,
        options: SignalOptions,
    ) -> Done<SignalOutcome> {
        let id = &options.id;
        // A sender's retry of a signal that already woke a wait is not a second signal.
        if self.store.signal_seen(id).await? {
            return Ok(SignalOutcome::Delivered);
        }
        let value_json = json_text(&value)?;
        let woke = json!({ "expired": false, "value": value });
        // One signal per wait: a wait another signal took first sends this one to the next.
        while let Some(wait) = self.store.wait_at(&address).await? {
            if let Err(rejected) = self.fits(&wait, &value_json).await? {
                return Err(Fault::input(format!(
                    "The value does not fit what {} waits for. {rejected}",
                    wait.name
                )));
            }
            let claimed = (self.store).wait_signalled(&wait.run_id, &wait.name, &woke, Some(id));
            if claimed.await? {
                self.wake(&wait, woke).await?;
                return Ok(SignalOutcome::Delivered);
            }
            // Refused for its id: the same signal, sent again at once, woke a wait.
            if self.store.signal_seen(id).await? {
                return Ok(SignalOutcome::Delivered);
            }
        }
        let ttl = match &options.ttl {
            None => DEFAULT_SIGNAL_TTL.as_millis() as f64,
            // `fromInputUnsafe`, so not `durationOf`'s message.
            Some(ttl) => duration_of("signal's ttl", ttl)
                .map_err(|_| Fault::Broke(format!("Invalid Input: {}", js_string(ttl))))?,
        };
        let expires_at = format_iso_after((self.clock)(), ttl)
            .ok_or_else(|| Fault::Broke("Invalid time value".to_owned()))?;
        if self.store.signal_seen(id).await? {
            return Ok(SignalOutcome::Delivered);
        }
        let mail = MailPut {
            signal_id: id.clone(),
            address: address.clone(),
            value_json: value_json.clone(),
            expires_at,
        };
        self.store.mail_put(&mail).await?;
        // The wait may have opened and looked for mail between the look above and this write.
        loop {
            let Some(late) = self.store.wait_at(&address).await? else {
                return Ok(SignalOutcome::Buffered);
            };
            // Kept for a wait it fits; this one, the oldest on the channel, is not it.
            if self.fits(&late, &value_json).await?.is_err() {
                return Ok(SignalOutcome::Buffered);
            }
            let delivered = (self.store).mail_deliver(id, &late.run_id, &late.name, &woke);
            match delivered.await? {
                MailDeliverOutcome::Delivered => {
                    self.wake(&late, woke).await?;
                    return Ok(SignalOutcome::Delivered);
                }
                // The kept copy went to a wait that opened, or was dropped as already delivered.
                MailDeliverOutcome::Gone => return Ok(SignalOutcome::Delivered),
                MailDeliverOutcome::Claimed => {}
            }
        }
    }

    pub(super) async fn answer(
        self: &Arc<Self>,
        run_id: &str,
        name: &str,
        value: Value,
    ) -> Done<()> {
        let address = SignalAddress::Run {
            run_id: run_id.to_owned(),
            wait: name.to_owned(),
        };
        // Answered already, or never asked: kept, it would answer whatever asks there next.
        let Some(wait) = self.store.wait_at(&address).await? else {
            return Ok(());
        };
        if wait.request_json.is_none() {
            return Ok(());
        }
        // Named by this asking of the question, so every answer to it is one signal.
        let id = format!("answer:{}", wait.token);
        self.signal(address, value, SignalOptions { id, ttl: None })
            .await?;
        Ok(())
    }

    pub(super) async fn signal_all(
        self: &Arc<Self>,
        address: EveryoneAt,
        value: Value,
    ) -> Done<usize> {
        let value_json = json_text(&value)?;
        let mut woken = 0;
        let waits = (self.store).waits_on(&address.channel, address.workflow.as_deref());
        for wait in waits.await? {
            // A wait this value does not fit was not waiting for it; the others are still woken.
            if self.fits(&wait, &value_json).await?.is_err() {
                continue;
            }
            let woke = json!({ "expired": false, "value": value });
            let claimed = (self.store).wait_signalled(&wait.run_id, &wait.name, &woke, None);
            if !claimed.await? {
                continue;
            }
            self.wake(&wait, woke).await?;
            woken += 1;
        }
        Ok(woken)
    }

    /// Tell the run that invoked this one, if one did, how it ended.
    pub(super) async fn ended(self: &Arc<Self>, run_id: &str) -> Done<()> {
        let Some(row) = self.store.run(run_id).await? else {
            return Ok(());
        };
        let (Some(parent), Some(wait)) = (&row.parent_run_id, &row.parent_wait) else {
            return Ok(());
        };
        if row.ended_at.is_none() {
            return Ok(());
        }
        let result = row.result_json.as_deref().map(json_value).transpose()?;
        let mut told = json!({
            "outcome": row.status,
            "value": result.unwrap_or(Value::Null),
        });
        if let Some(detail) = &row.detail {
            told["reason"] = json!(detail);
        }
        let address = SignalAddress::Run {
            run_id: parent.clone(),
            wait: wait.clone(),
        };
        let id = format!("{run_id}/ended");
        // A parent that takes no such value is left to its own wait.
        let _ = self
            .signal(address, told, SignalOptions { id, ttl: None })
            .await;
        Ok(())
    }

    pub(super) async fn watch_turn(self: &Arc<Self>, run_id: &str, name: &str) -> Done<()> {
        let address = SignalAddress::Run {
            run_id: run_id.to_owned(),
            wait: name.to_owned(),
        };
        if let Some(wait) = self.store.wait_at(&address).await? {
            self.see_turn(wait);
        }
        Ok(())
    }

    /// The task lives in the engine's scope, so a reload stops it at once and the next engine
    /// picks the turn up from its open wait.
    pub(super) fn see_turn(self: &Arc<Self>, wait: WaitRow) {
        let id = format!("{}/{}", wait.run_id, wait.name);
        // Taken before the first await: the wait's own step and the sweep can both ask at once.
        if !lock(&self.watching_turns).insert(id.clone()) {
            return;
        }
        let watched = (wait.watch_json.as_deref())
            .and_then(|watch| serde_json::from_str::<TurnWatch>(watch).ok());
        let Some(watch) = watched else {
            lock(&self.watching_turns).remove(&id);
            return;
        };
        let core = Arc::clone(self);
        self.scope.fork(async move {
            let _held = Held {
                set: &core.watching_turns,
                name: id.clone(),
            };
            let seen = AssertUnwindSafe(core.turn_seen(&wait, &watch))
                .catch_unwind()
                .await;
            let cause = match seen {
                Ok(Ok(())) => return,
                Ok(Err(fault)) => fault.message(),
                Err(_) => "The watch of the turn broke.".to_owned(),
            };
            tracing::warn!(
                wait = id,
                cause,
                "A workflow could not see an agent's turn through"
            );
        });
    }

    async fn turn_seen(self: &Arc<Self>, wait: &WaitRow, watch: &TurnWatch) -> Done<()> {
        let references = step_references(
            Arc::new(self.store.clone()),
            wait.run_id.clone(),
            watch.agent.step.clone(),
        );
        let end = settle_turn(
            &watch.agent,
            self.agents.as_ref(),
            &references,
            &self.clock,
            &self.sleep,
        )
        .await;
        let end = serde_json::to_value(end).map_err(|error| Fault::Broke(error.to_string()))?;
        let woke = json!({ "expired": false, "value": end });
        let claimed = (self.store).wait_signalled(&wait.run_id, &wait.name, &woke, None);
        if claimed.await? {
            self.wake(wait, woke).await?;
        }
        Ok(())
    }

    /// A step in flight cannot be interrupted, so the agent it waits on is stopped instead.
    pub(super) async fn stop_steps(&self, run_id: &str, threads: &[RunningThread]) -> Done<()> {
        let mut stopped = Vec::new();
        for thread in threads {
            let result = self
                .agents
                .interrupt(
                    &thread.thread_id,
                    thread.environment.as_deref(),
                    thread.turn_id.as_deref(),
                )
                .await;
            match result {
                Ok(_) => stopped.push(thread.name.clone()),
                Err(error) => {
                    tracing::warn!(%error, run_id, "Could not stop a workflow step's agent");
                }
            }
        }
        Ok(self
            .store
            .steps_cancelled(run_id, END_STEP, &stopped)
            .await?)
    }

    /// A cancelled run's body is gone, so its `onEnd` runs here, outside the engine. The sweep
    /// asks again after a failure or a restart, and `ending` keeps the two from running it at
    /// once.
    pub(super) async fn end_cancelled(self: &Arc<Self>, row: &RunRow) -> Done<()> {
        let Some(registered) = self.definition_of(&row.engine_tag) else {
            return Ok(());
        };
        if !registered.definition.has_on_end() {
            return Ok(());
        }
        let Some(_ending) = hold(&self.ending, &row.run_id) else {
            return Ok(());
        };
        // A step still running would race the cleanup: a machine deleted before it is made.
        self.link.in_flight.settled(&row.run_id).await;
        // The body may have run its own `onEnd` just as the run was cancelled: once is enough.
        let steps = self.store.steps(&row.run_id).await?;
        if (steps.iter()).any(|step| step.name == END_STEP && step.status == "completed") {
            return Ok(());
        }
        self.store
            .step_started(&row.run_id, END_STEP, "step")
            .await?;
        let input = row.input_json.as_deref().map(json_value).transpose()?;
        let end = RunEnd {
            id: row.run_id.clone(),
            outcome: EndOutcome::Cancelled,
            reason: row.detail.clone(),
        };
        let services = for_step(
            &self.store,
            &self.key_values,
            &self.link,
            &self.forge,
            &row.run_id,
            END_STEP,
        );
        let cleaned = registered
            .definition
            .on_end(input.unwrap_or(Value::Null), end, services);
        let cleaned = match AssertUnwindSafe(cleaned).catch_unwind().await {
            Ok(cleaned) => cleaned,
            Err(_) => Err(Cause::die("The step broke.")),
        };
        let (status, detail) = match cleaned {
            Ok(()) => ("completed", None),
            Err(cause) => ("failed", Some(text(&cause))),
        };
        self.store
            .step_ended(&row.run_id, END_STEP, status, detail.as_deref())
            .await?;
        Ok(())
    }

    pub(super) fn cancel<'a>(
        self: &'a Arc<Self>,
        run_id: &'a str,
        reason: Option<&'a str>,
    ) -> BoxFuture<'a, Done<()>> {
        async move {
            let row = self.require_run(run_id).await?;
            if row.ended_at.is_some() {
                return Ok(());
            }
            let threads = self.store.running_threads(run_id).await?;
            let _cancelling = hold(&self.cancelling, run_id);
            // Ended first, so nothing the run still does can be recorded as its outcome. A run
            // that finished in the meantime keeps its own ending, and its cleanup is its own.
            let ended = (self.store).run_ended(run_id, "cancelled", reason, &Value::Null);
            if !ended.await? {
                return Ok(());
            }
            if self.definition_of(&row.engine_tag).is_some() {
                runs::interrupt(self, run_id).await?;
            }
            self.ended(run_id).await?;
            self.stop_steps(run_id, &threads).await?;
            // What this run invoked was part of it.
            for child in self.store.children(run_id).await? {
                if let Err(fault) = self.cancel(&child.run_id, reason).await {
                    let cause = fault.message();
                    tracing::warn!(cause, run_id, "Could not cancel an invoked run");
                }
            }
            // Waited for briefly, so the caller usually hears of a run that is cleaned up. A
            // cleanup can take minutes; it goes on by itself, and the sweep finishes one that is
            // cut short.
            let mut row = row;
            row.summary.detail = reason.map(str::to_owned);
            let core = Arc::clone(self);
            let (done, cleaned) = tokio::sync::oneshot::channel();
            self.scope.fork(async move {
                let cleaned = core.end_cancelled(&row).await;
                let _ = done.send(cleaned);
            });
            tokio::select! {
                biased;
                cleaned = cleaned => cleaned.unwrap_or_else(|_| Err(Fault::Broke(DOWN.to_owned()))),
                () = (self.sleep)(CANCEL_WAITS) => Ok(()),
            }
        }
        .boxed()
    }

    /// With `pause`, the sweep's own resume, which only resumes that pause and not a later one.
    pub(super) async fn resume_run(
        self: &Arc<Self>,
        run_id: &str,
        pause: Option<&RunRow>,
    ) -> Done<()> {
        let row = self.require_run(run_id).await?;
        if self.definition_of(&row.engine_tag).is_none() {
            return Err(WorkflowNotRegisteredError {
                workflow: row.engine_tag.clone(),
                version: None,
            }
            .into());
        }
        if row.ended_at.is_some() {
            return Ok(());
        }
        let stray = runs::is_stray(self, run_id).await?;
        if stray && !self.store.steps(run_id).await?.is_empty() {
            return Err(Fault::input(NOT_OUR_RUN));
        }
        let resuming = hold(&self.resuming, run_id);
        // Marked first: once the engine is resumed, the step may fail again and pause the run, and
        // that must be the last word. A crash in between leaves `running`, which the sweep
        // corrects.
        if row.status == "paused" {
            let current = pause.map(|pause| CurrentPause {
                pauses: pause.pauses,
                updated_at: pause.updated_at.clone(),
            });
            let unpaused = self.store.run_unpaused(run_id, current.as_ref()).await?;
            if !unpaused && pause.is_some() {
                return Ok(());
            }
        }
        if stray {
            // Never executed here and nothing done yet: there is nothing to resume.
            super::start_over(self, &row).await?;
        } else {
            // The step marks its run paused from inside the engine, a moment before the engine records
            // the failure. Resuming in that moment would do nothing, so the record is waited for.
            for look in 0..=RESUME_LOOKS {
                if look > 0 {
                    (self.sleep)(RESUME_LOOK_EVERY).await;
                }
                if matches!(runs::poll(self, run_id).await?, runs::Poll::Suspended(_)) {
                    break;
                }
            }
            runs::resume(self, run_id).await?;
        }
        self.store.run_unheld(run_id).await?;
        drop(resuming);
        // Read once `resuming` is clear, so a wake held back meanwhile is among them.
        for wait in self.store.waits_claimed(run_id).await? {
            let woke = json_value(wait.woke_json.as_deref().unwrap_or("null"))?;
            runs::succeed(self, &wait.token, woke).await?;
        }
        Ok(())
    }

    /// A run the engine holds as failed while its row says it goes on: paused, after all.
    pub(super) async fn reconcile(&self, row: &RunRow) -> Done<()> {
        if lock(&self.resuming).contains(&row.run_id) {
            return Ok(());
        }
        if self.definition_of(&row.engine_tag).is_none() {
            return Ok(());
        }
        let runs::Poll::Suspended(Some(cause)) = runs::poll(self, &row.run_id).await? else {
            return Ok(());
        };
        let cause = match cause.as_str() {
            "" => "A step failed.",
            cause => cause,
        };
        // Held as it was: a run that waited for a person still does.
        self.store.run_paused(&row.run_id, cause, None).await?;
        Ok(())
    }

    pub(super) async fn deliver(self: &Arc<Self>, delivery: Delivery) -> Done<Option<StartResult>> {
        let hook = (self.hooks.iter()).find(|hook| hook.hook_id == delivery.hook_id);
        // A wrong token reads the same as an unknown hook, so the URL does not say which exist.
        let Some(hook) = hook.filter(|hook| constant_time_equals(&delivery.token, &hook.token))
        else {
            return Ok(None);
        };
        let registered = &self.registered[hook.at];
        let request = &delivery.request;
        let authored = registered.definition.hook_key(&hook.name, request).await;
        let authored = authored.map_err(|problem| {
            Fault::input(format!(
                "The key of hook {} could not be read from the request: {problem}",
                hook.name
            ))
        })?;
        // A sender's own delivery id is kept on its retry, so the retry is the same run.
        let sent = DELIVERY_HEADERS.iter().find_map(|header| {
            let value = request["headers"][*header].as_str()?;
            (!value.is_empty()).then(|| format!("{header}:{value}"))
        });
        let key = authored
            .or(sent)
            .or_else(|| delivery.delivery_id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let idempotency_key = format!("hook:{}:{key}", hook.hook_id);
        let workflow = &registered.name;
        // A retry of a run that exists starts nothing, so it takes none of the minute.
        let earlier = self.store.run_by_key(workflow, &idempotency_key).await?;
        if earlier.is_none() {
            let now = (self.clock)();
            let mut starts = lock(&self.hook_starts);
            let recent = starts.entry(hook.hook_id.clone()).or_default();
            recent.retain(|at| now - at < 60_000);
            if recent.len() >= HOOK_RUNS_PER_MINUTE {
                return Err(WorkflowHookBusyError {
                    hook: hook.name.clone(),
                }
                .into());
            }
            recent.push(now);
        }
        let options = StartOptions {
            idempotency_key,
            parent: None,
            version: None,
        };
        let started = self.start(workflow, Payload::Raw(delivery.request), &options);
        Ok(Some(started.await?))
    }

    /// `path` of a hook, which holds its secret.
    pub(super) fn hook_path(hook_id: &str, token: &str) -> String {
        format!("/api/hooks/{}/{token}", encode_uri_component(hook_id))
    }

    pub(super) async fn summaries_of(&self, filter: &RunFilter) -> Done<Vec<RunSummary>> {
        let rows = self.store.runs_where(filter).await?;
        rows.into_iter()
            .map(|row| {
                let tags = serde_json::from_str(&row.tags_json).unwrap_or_default();
                Ok(RunSummary {
                    id: row.run_id,
                    workflow: row.workflow,
                    key: row.idempotency_key,
                    title: row.title,
                    status: row.status,
                    detail: row.detail,
                    tags,
                    started_at: row.started_at,
                    ended_at: row.ended_at,
                })
            })
            .collect()
    }
}
