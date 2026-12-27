//! The `Workflows` service of one engine, as `make` returns it.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{Core, DOWN, Done, EngineTrigger, Fault};
use crate::scheduled_tasks::schedule::ScheduledTaskSchedule;
use crate::source_control::source_control_repository_service::format_duration;
use crate::workflows::workflow::ask_kinds::END_STEP;
use crate::workflows::workflow_store::{
    RunSummaryRow, RunsWhere, WorkflowRunReference, format_iso, json_text, json_value,
};
use crate::workflows::workflows::{
    Delivery, ListFilter, Reply, RunPredicate, SignalAddress, SignalOptions, SignalOutcome,
    StartOptions, StartResult, StoredValue, UnfinishedRun, WorkflowsService,
};

const WATCH_SETTLE: Duration = Duration::from_millis(100);
/// Ends of runs a cancel left, that a cleanup is still tried for.
const END_TRIES: i64 = 5;
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// A whole number as JSON writes it in Node, without a fraction.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn trigger_text(trigger: &EngineTrigger) -> String {
    match trigger {
        EngineTrigger::Webhook { name } => format!("webhook {name}"),
        EngineTrigger::Opened(trigger) => {
            let what = if trigger.kind == "issues" {
                "issues"
            } else {
                "pull requests"
            };
            format!("new {what} in {}", trigger.project)
        }
        EngineTrigger::Schedule(trigger) => match &trigger.schedule {
            ScheduledTaskSchedule::Interval { every_ms } => {
                let every = Duration::from_millis(u64::try_from(*every_ms).unwrap_or(0));
                format!("every {}", format_duration(every))
            }
            ScheduledTaskSchedule::FixedTime {
                time_of_day,
                weekdays,
            } => {
                let days = weekdays.as_ref().map(|days| {
                    let named = days.iter().map(|&day| {
                        let name = usize::try_from(day).ok().and_then(|day| WEEKDAYS.get(day));
                        name.map_or_else(|| day.to_string(), |&name| name.to_owned())
                    });
                    format!(" on {}", named.collect::<Vec<_>>().join(", "))
                });
                format!("daily at {time_of_day}{}", days.unwrap_or_default())
            }
            _ => String::new(),
        },
    }
}

fn reference_value(reference: WorkflowRunReference) -> Value {
    json!({
        "kind": reference.kind,
        "key": reference.key,
        "address": reference.address,
        "title": reference.title,
        "url": reference.url,
        "state": reference.state,
        "steps": reference.steps,
        "origin": reference.origin,
    })
}

impl Core {
    fn run_value(&self, row: &RunSummaryRow) -> Done<Value> {
        let resumes = match self.resumes_at(row) {
            Some(at) => Some(format_iso(at)?),
            None => None,
        };
        let result = row.result_json.as_deref().map(json_value).transpose()?;
        let mut run = json!({
            "runId": row.run_id,
            "workflow": row.workflow,
            "version": number(row.version),
            "title": row.title,
            "status": row.status,
            "detail": row.detail,
            "result": result.unwrap_or(Value::Null),
            "pauses": row.pauses,
            "retired": row.ended_at.is_none() && !self.by_tag.contains_key(&row.engine_tag),
            "resumesAt": resumes,
            "parentRunId": row.parent_run_id,
            "parentStep": row.parent_wait,
            "startedAt": row.started_at,
            "updatedAt": row.updated_at,
            "endedAt": row.ended_at,
        });
        // Left out of a run with none: most have none, and every run is sent on every change.
        if row.tags_json != "[]" {
            run["tags"] = json_value(&row.tags_json)?;
        }
        Ok(run)
    }

    fn run_values(&self, rows: &[RunSummaryRow]) -> Done<Vec<Value>> {
        rows.iter().map(|row| self.run_value(row)).collect()
    }

    async fn questions(&self) -> Done<Vec<Value>> {
        let mut questions = Vec::new();
        for wait in self.store.requests().await? {
            let Some(request) = &wait.request_json else {
                continue;
            };
            let request = json_value(request)?;
            let thread = self.store.latest_thread(&wait.run_id).await?;
            let thread = thread.map(|thread| {
                json!({
                    "threadId": thread.thread_id,
                    "environmentId": thread.environment_id,
                })
            });
            let mut question = json!({
                "runId": wait.run_id,
                "name": wait.name,
                "request": request,
                "askedAt": wait.opened_at,
                "thread": thread,
            });
            if let Some(kind) = request.get("kind").and_then(Value::as_str) {
                question["kind"] = json!(kind);
            }
            questions.push(question);
        }
        Ok(questions)
    }

    fn workflow_summaries(&self) -> Vec<Value> {
        (self.latest.iter())
            .map(|&at| {
                let registered = &self.registered[at];
                let triggers: Vec<String> = (registered.definition.triggers().iter())
                    .map(trigger_text)
                    .collect();
                let mut summary = json!({
                    "name": registered.name,
                    "version": registered.version,
                    "triggers": triggers,
                });
                let asks = registered.definition.asks();
                if !asks.is_empty() {
                    let asks: Vec<Value> = asks
                        .iter()
                        .map(|(kind, label)| json!({ "kind": kind, "label": label }))
                        .collect();
                    summary["asks"] = json!(asks);
                }
                summary
            })
            .collect()
    }

    async fn snapshot(&self) -> Done<Value> {
        let runs = self.store.runs(None).await?;
        Ok(json!({
            "workflows": self.workflow_summaries(),
            "runs": self.run_values(&runs)?,
            "questions": self.questions().await?,
        }))
    }

    async fn counts_value(&self) -> Done<Value> {
        let counts = self.store.counts().await?;
        Ok(json!({
            "needsYou": counts.needs_you,
            "active": counts.active,
            "total": counts.total,
        }))
    }

    async fn detail(&self, run_id: &str) -> Done<Value> {
        let row = self.require_run(run_id).await?;
        let mut steps = Vec::new();
        for step in self.store.steps(run_id).await? {
            let result = step.result_json.as_deref().map(json_value).transpose()?;
            steps.push(json!({
                "name": step.name,
                "kind": step.kind,
                "status": step.status,
                "attempts": step.attempts,
                "detail": step.detail,
                "threadId": step.thread_id,
                "environmentId": step.environment_id,
                "result": result.unwrap_or(Value::Null),
                "said": step.said,
                "startedAt": step.started_at,
                "endedAt": step.ended_at,
            }));
        }
        let references = self.store.references(run_id).await?;
        Ok(json!({
            "run": self.run_value(&row)?,
            "references": references.into_iter().map(reference_value).collect::<Vec<_>>(),
            "steps": steps,
        }))
    }

    async fn wait_for(&self, run_id: &str, done: RunPredicate) -> Done<Value> {
        // Subscribed before the first look, so a change in between is not missed.
        let mut changes = self.store.changes();
        loop {
            if let Some(row) = self.store.run(run_id).await? {
                let run = self.run_value(&row)?;
                if done(&run) {
                    return Ok(run);
                }
            }
            loop {
                match changes.recv().await {
                    Some(changed) if changed == run_id => break,
                    Some(_) => {}
                    None => return std::future::pending().await,
                }
            }
        }
    }

    async fn unfinished_runs(&self) -> Done<Vec<UnfinishedRun>> {
        let mut unfinished = self.store.unfinished().await?;
        // A cancelled run whose cleanup has not worked yet still needs its version to run it.
        for ending in self.store.runs_to_end(END_STEP, END_TRIES).await? {
            let cleans = self.definition_of(&ending.run.engine_tag);
            if cleans.is_some_and(|one| one.definition.has_on_end()) {
                unfinished.push(UnfinishedRun {
                    workflow: ending.run.workflow.clone(),
                    version: ending.run.version,
                });
            }
        }
        Ok(unfinished)
    }
}

type Look = fn(Arc<Core>) -> BoxFuture<'static, Done<Value>>;

/// A snapshot, then one more after each burst of changes, until the engine closes.
fn looks(core: Arc<Core>, look: Look) -> BoxStream<'static, Value> {
    // Subscribed before the first look, so a change in between is not missed.
    let changes: UnboundedReceiver<String> = core.store.changes();
    let closed = core.scope.closed();
    futures::stream::unfold(
        (core, changes, true),
        move |(core, mut changes, first)| async move {
            loop {
                if !first {
                    changes.recv().await?;
                    // A run writes several rows per step; one list answers a burst of them.
                    loop {
                        tokio::select! {
                            biased;
                            more = changes.recv() => {
                                more.as_ref()?;
                            }
                            () = (core.sleep)(WATCH_SETTLE) => break,
                        }
                    }
                }
                match look(Arc::clone(&core)).await {
                    Ok(value) => return Some((value, (core, changes, false))),
                    Err(fault) => {
                        let cause = fault.message();
                        tracing::warn!(cause, "Could not read the workflows to show");
                        changes.recv().await?;
                    }
                }
            }
        },
    )
    .take_until(closed)
    .boxed()
}

pub(super) struct Service {
    core: Arc<Core>,
}

impl Service {
    pub(super) fn new(core: Arc<Core>) -> Self {
        Self { core }
    }

    /// Runs what writes in the engine's scope: a caller going away leaves it to finish, and a
    /// closed engine writes nothing.
    fn owned<'a, T, W>(&self, work: impl FnOnce(Arc<Core>) -> W) -> Reply<'a, T>
    where
        T: Send + 'static,
        W: Future<Output = Done<T>> + Send + 'static,
    {
        let core = Arc::clone(&self.core);
        let work = work(Arc::clone(&core));
        async move {
            let done = core.scope.run(work).await;
            let done = done.unwrap_or_else(|| Err(Fault::input(DOWN)));
            done.map_err(Into::into)
        }
        .boxed()
    }

    fn read<'a, T, W>(&self, work: impl FnOnce(Arc<Core>) -> W) -> Reply<'a, T>
    where
        T: Send + 'a,
        W: Future<Output = Done<T>> + Send + 'a,
    {
        let work = work(Arc::clone(&self.core));
        async move { work.await.map_err(Into::into) }.boxed()
    }
}

impl WorkflowsService for Service {
    fn start<'a>(
        &'a self,
        workflow: &'a str,
        input: Value,
        options: StartOptions,
    ) -> Reply<'a, StartResult> {
        let workflow = workflow.to_owned();
        self.owned(|core| async move {
            core.start(&workflow, super::Payload::Raw(input), &options)
                .await
        })
    }

    fn signal<'a>(
        &'a self,
        address: SignalAddress,
        value: Value,
        options: SignalOptions,
    ) -> Reply<'a, SignalOutcome> {
        self.owned(|core| async move { core.signal(address, value, options).await })
    }

    fn answer<'a>(&'a self, run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()> {
        let (run_id, name) = (run_id.to_owned(), name.to_owned());
        self.owned(|core| async move { core.answer(&run_id, &name, value).await })
    }

    fn resume<'a>(&'a self, run_id: &'a str) -> Reply<'a, ()> {
        let run_id = run_id.to_owned();
        self.owned(|core| async move { core.resume_run(&run_id, None).await })
    }

    fn cancel<'a>(&'a self, run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()> {
        let (run_id, reason) = (run_id.to_owned(), reason.map(str::to_owned));
        self.owned(|core| async move { core.cancel(&run_id, reason.as_deref()).await })
    }

    fn get<'a>(&'a self, run_id: &'a str) -> Reply<'a, Value> {
        let run_id = run_id.to_owned();
        self.read(|core| async move { core.detail(&run_id).await })
    }

    fn list<'a>(&'a self, filter: Option<ListFilter>) -> Reply<'a, Vec<Value>> {
        self.read(|core| async move {
            let ListFilter { status, tag } = filter.unwrap_or_default();
            let rows = match tag {
                None => core.store.runs(status.as_deref()).await?,
                Some(tag) => {
                    let filter = RunsWhere {
                        status,
                        tag: Some(tag),
                        ..RunsWhere::default()
                    };
                    core.store.runs_where(&filter).await?
                }
            };
            core.run_values(&rows)
        })
    }

    fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value> {
        let (core, run_id) = (Arc::clone(&self.core), run_id.to_owned());
        async move {
            let closed = core.scope.closed();
            tokio::select! {
                biased;
                // Whoever waits asks the next engine.
                () = closed => std::future::pending().await,
                run = core.wait_for(&run_id, done) => run.map_err(Into::into),
            }
        }
        .boxed()
    }

    fn questions<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        self.read(|core| async move { core.questions().await })
    }

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Vec<UnfinishedRun>> {
        let core = Arc::clone(&self.core);
        async move {
            core.unfinished_runs().await.unwrap_or_else(|fault| {
                let cause = fault.message();
                tracing::warn!(cause, "Could not read the runs that have not ended");
                Vec::new()
            })
        }
        .boxed()
    }

    fn hooks<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        self.read(|core| async move {
            Ok((core.hooks.iter())
                .map(|hook| {
                    json!({
                        "workflow": core.registered[hook.at].name,
                        "name": hook.name,
                        "path": Core::hook_path(&hook.hook_id, &hook.token),
                    })
                })
                .collect())
        })
    }

    fn deliver<'a>(&'a self, delivery: Delivery) -> Reply<'a, Option<StartResult>> {
        self.owned(|core| async move { core.deliver(delivery).await })
    }

    fn stored<'a>(&'a self, prefix: &'a str) -> Reply<'a, Vec<StoredValue>> {
        let prefix = prefix.to_owned();
        self.read(|core| async move {
            (core.key_values.list(&prefix).await?)
                .into_iter()
                .map(|(key, value)| {
                    Ok(StoredValue {
                        key,
                        value: json_value(&value)?,
                    })
                })
                .collect()
        })
    }

    fn store_set<'a>(&'a self, key: &'a str, value: Value) -> Reply<'a, ()> {
        let key = key.to_owned();
        self.owned(|core| async move { Ok(core.key_values.set(&key, &json_text(&value)?).await?) })
    }

    fn store_delete<'a>(&'a self, key: &'a str) -> Reply<'a, ()> {
        let key = key.to_owned();
        self.owned(|core| async move { Ok(core.key_values.delete(&key).await?) })
    }

    fn watch(&self) -> BoxStream<'static, Value> {
        looks(Arc::clone(&self.core), |core| {
            async move { core.snapshot().await }.boxed()
        })
    }

    fn counts(&self) -> BoxStream<'static, Value> {
        let mut last: Option<Value> = None;
        // Most changes move no count, and a badge has no use for hearing of those.
        looks(Arc::clone(&self.core), |core| {
            async move { core.counts_value().await }.boxed()
        })
        .filter(move |counts| {
            let moved = last.as_ref() != Some(counts);
            last = Some(counts.clone());
            std::future::ready(moved)
        })
        .boxed()
    }

    fn sweep<'a>(&'a self) -> Reply<'a, ()> {
        self.owned(|core| async move { core.sweep().await })
    }
}
