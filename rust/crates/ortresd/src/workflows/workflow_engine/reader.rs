//! What a server shows of its workflow runs: their rows, read with the definitions registered now.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use super::scope::Scope;
use super::{Done, EngineTrigger, Registered};
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;
use crate::scheduled_tasks::schedule::ScheduledTaskSchedule;
use crate::source_control::source_control_repository_service::format_duration;
use crate::workflows::workflow::ask_kinds::{END_STEP, engine_tag};
use crate::workflows::workflow_store::{
    RunRow, RunSummaryRow, RunsWhere, WorkflowRunReference, WorkflowStore, format_iso, json_value,
};
use crate::workflows::workflows::{
    ListFilter, RunPredicate, UnfinishedRun, WorkflowRunNotFoundError,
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

pub(super) struct Reader {
    pub(super) registered: Vec<Registered>,
    /// The newest of each name, in the order the names were registered.
    pub(super) latest: Vec<usize>,
    pub(super) by_tag: HashMap<String, usize>,
    pub(super) store: WorkflowStore,
    pub(super) sleep: Sleep,
    pub(super) scope: Scope,
}

impl Reader {
    pub(super) fn new(registered: Vec<Registered>, store: WorkflowStore, sleep: Sleep) -> Self {
        let mut latest: Vec<usize> = Vec::new();
        let mut by_tag = HashMap::new();
        for (at, one) in registered.iter().enumerate() {
            match latest
                .iter_mut()
                .find(|kept| registered[**kept].name == one.name)
            {
                Some(kept) if registered[*kept].version < one.version => *kept = at,
                Some(_) => {}
                None => latest.push(at),
            }
            by_tag.insert(engine_tag(&one.name, one.version), at);
        }
        Self {
            registered,
            latest,
            by_tag,
            store,
            sleep,
            scope: Scope::default(),
        }
    }

    pub(super) fn definition_of(&self, tag: &str) -> Option<&Registered> {
        self.by_tag.get(tag).map(|&at| &self.registered[at])
    }

    pub(super) async fn require_run(&self, run_id: &str) -> Done<RunRow> {
        self.store.run(run_id).await?.ok_or_else(|| {
            WorkflowRunNotFoundError {
                run_id: run_id.to_owned(),
            }
            .into()
        })
    }

    /// When the sweep resumes a paused run; nothing once it has used up its tries.
    pub(super) fn resumes_at(&self, row: &RunSummaryRow) -> Option<i64> {
        if row.status != "paused" || row.held == 1 {
            return None;
        }
        let pause = usize::try_from(row.pauses.checked_sub(1)?).ok()?;
        let rest = (self.definition_of(&row.engine_tag)?.definition)
            .resume_after()
            .get(pause)?;
        let rest = i64::try_from(rest.as_millis()).ok()?;
        Some(date_parse(&row.updated_at)?.saturating_add(rest))
    }

    pub(super) async fn list(&self, filter: Option<ListFilter>) -> Done<Vec<Value>> {
        let ListFilter { status, tag } = filter.unwrap_or_default();
        let rows = match tag {
            None => self.store.runs(status.as_deref()).await?,
            Some(tag) => {
                let filter = RunsWhere {
                    status,
                    tag: Some(tag),
                    ..RunsWhere::default()
                };
                self.store.runs_where(&filter).await?
            }
        };
        self.run_values(&rows)
    }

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

    pub(super) fn run_values(&self, rows: &[RunSummaryRow]) -> Done<Vec<Value>> {
        rows.iter().map(|row| self.run_value(row)).collect()
    }

    pub(super) async fn questions(&self) -> Done<Vec<Value>> {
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
                    "version": number(registered.version),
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

    pub(super) async fn snapshot(&self) -> Done<Value> {
        let runs = self.store.runs(None).await?;
        Ok(json!({
            "workflows": self.workflow_summaries(),
            "runs": self.run_values(&runs)?,
            "questions": self.questions().await?,
        }))
    }

    pub(super) async fn counts_value(&self) -> Done<Value> {
        let counts = self.store.counts().await?;
        Ok(json!({
            "needsYou": counts.needs_you,
            "active": counts.active,
            "total": counts.total,
        }))
    }

    pub(super) async fn detail(&self, run_id: &str) -> Done<Value> {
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

    pub(super) async fn wait_for(&self, run_id: &str, done: RunPredicate) -> Done<Value> {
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

    pub(super) async fn unfinished_runs(&self) -> Done<Vec<UnfinishedRun>> {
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

type Look = fn(Arc<Reader>) -> BoxFuture<'static, Done<Value>>;

/// A snapshot, then one more after each burst of changes, until the engine closes.
fn looks(core: Arc<Reader>, look: Look) -> BoxStream<'static, Value> {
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

impl Reader {
    /// A snapshot, then one more after each burst of changes.
    pub(super) fn watch(self: &Arc<Self>) -> BoxStream<'static, Value> {
        looks(Arc::clone(self), |reader| {
            async move { reader.snapshot().await }.boxed()
        })
    }

    pub(super) fn counts(self: &Arc<Self>) -> BoxStream<'static, Value> {
        let mut last: Option<Value> = None;
        // Most changes move no count, and a badge has no use for hearing of those.
        looks(Arc::clone(self), |reader| {
            async move { reader.counts_value().await }.boxed()
        })
        .filter(move |counts| {
            let moved = last.as_ref() != Some(counts);
            last = Some(counts.clone());
            std::future::ready(moved)
        })
        .boxed()
    }

    /// [`Self::wait_for`] until the engine closes. Whoever waits then asks the next engine.
    pub(super) async fn wait_while_open(&self, run_id: &str, done: RunPredicate) -> Done<Value> {
        let closed = self.scope.closed();
        tokio::select! {
            biased;
            () = closed => std::future::pending().await,
            run = self.wait_for(run_id, done) => run,
        }
    }

    pub(super) async fn unfinished_or_none(&self) -> Vec<UnfinishedRun> {
        self.unfinished_runs().await.unwrap_or_else(|fault| {
            let cause = fault.message();
            tracing::warn!(cause, "Could not read the runs that have not ended");
            Vec::new()
        })
    }
}
