//! `sweep`: what only the passing of time or a look outside brings on, and what a crash cut short.

use std::sync::Arc;
use std::time::Duration;

use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};

use super::{Core, Done, EngineTrigger, Fault, Payload, lock, runs};
use crate::issue::issue_service::IssueListEntry;
use crate::scheduled_tasks::schedule::{DateTime, is_missed_fixed_time_run, next_scheduled_run_at};
use crate::server_issue_tracker::{IssueListSort, IssueListState};
use crate::workflows::run_references::{
    IssueRef, IssueSeen, IssueState, PullRequestRef, PullRequestSeen, ReferenceInput,
    issue_reference, note_for, step_references,
};
use crate::workflows::triggers::OpenedTrigger;
use crate::workflows::workflow::ask_kinds::END_STEP;
use crate::workflows::workflow_forge::{
    IssueQuery, PullRequestQuery, PullRequestWatch, StandingChecks, is_settled,
    pull_request_reference_of, standing_of,
};
use crate::workflows::workflow_store::{RunSummaryRow, WaitRow, format_iso, json_value};
use crate::workflows::workflows::{StartOptions, WorkflowError};

const SWEEP_EVERY: Duration = Duration::from_secs(15);
const LOOK_EVERY_MS: i64 = 60_000;
const LOOK_AT_MOST: u32 = 100;
const END_TRIES: i64 = 5;
/// How long a cancelled run's cleanup rests after each failed try before the sweep tries again.
const END_AFTER: [i64; 4] = [5 * 60_000, 20 * 60_000, 80 * 60_000, 5 * 60 * 60_000];
/// An ended run's engine journal only answers replays that will not come; the run's own rows stay.
const PRUNE_AFTER_MS: i64 = 60 * 60_000;
const PRUNE_BATCH: i64 = 100;
/// Skipped runs deleted per sweep, small enough that the writer lock is never held for long.
const SKIPPED_PRUNE_BATCH: i64 = 500;
/// `DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT`.
const DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT: i64 = 500;

/// Sweeps now and from then on, for as long as the engine's scope is open.
pub(super) fn every(core: &Arc<Core>) {
    let weak = Arc::downgrade(core);
    let sleep = Arc::clone(&core.sleep);
    core.scope.fork(async move {
        loop {
            let Some(core) = weak.upgrade() else {
                return;
            };
            if let Err(fault) = core.sweep().await {
                let cause = fault.message();
                tracing::warn!(cause, "Workflow sweep failed");
            }
            drop(core);
            sleep(SWEEP_EVERY).await;
        }
    });
}

impl Core {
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

    pub(super) async fn sweep(self: &Arc<Self>) -> Done<()> {
        for wait in self.store.waits_past_deadline().await? {
            let woke = json!({ "expired": true, "value": null });
            let claimed = (self.store).wait_signalled(&wait.run_id, &wait.name, &woke, None);
            if claimed.await? {
                self.wake(&wait, woke).await?;
            }
        }
        // A claim whose wake a crash swallowed: the wake is made again. Waking twice is harmless.
        for wait in self.store.waits_to_wake().await? {
            let Some(woke) = &wait.woke_json else {
                continue;
            };
            let woke = json_value(woke)?;
            self.wake(&wait, woke).await?;
        }
        // A cancel that was cut short before it reached what the run had invoked.
        for child in self.store.orphans().await? {
            let cancelled =
                self.cancel(&child.run_id, Some("the run that invoked it was cancelled"));
            if let Err(fault) = cancelled.await {
                let cause = fault.message();
                tracing::warn!(cause, "Could not cancel an invoked run");
            }
        }
        // A cancel cut short after the run was ended: what it had not stopped yet is stopped here.
        for row in self.store.cancels_cut_short(END_STEP).await? {
            if lock(&self.cancelling).contains(&row.run_id)
                || lock(&self.ending).contains(&row.run_id)
            {
                continue;
            }
            if self.definition_of(&row.engine_tag).is_some() {
                runs::interrupt(self, &row.run_id).await?;
            }
            let threads = self.store.running_threads(&row.run_id).await?;
            self.stop_steps(&row.run_id, &threads).await?;
        }
        // A run that ended without its parent hearing of it. Telling twice is harmless.
        for child in self.store.untold().await? {
            self.ended(&child.run_id).await?;
        }
        self.store.mail_expire().await?;
        self.fire_schedules().await?;
        self.fire_opened().await?;
        self.fire_watches().await?;
        let at = (self.clock)();
        // A run with a step still going is ended by its cancel, which waits for that step.
        for row in self.store.runs_to_end(END_STEP, END_TRIES).await? {
            let tried = usize::try_from(row.end_attempts.unwrap_or(0) - 1).ok();
            let rest = tried.and_then(|tried| END_AFTER.get(tried));
            let ended = row.end_ended_at.as_deref().and_then(date_parse);
            if let (Some(ended), Some(rest)) = (ended, rest)
                && at < ended.saturating_add(*rest)
            {
                continue;
            }
            if !self.link.in_flight.busy(&row.run.run_id) {
                self.end_cancelled(&row.run).await?;
            }
        }
        for status in ["running", "waiting"] {
            for row in self.store.every_run(status).await? {
                self.reconcile(&row).await?;
            }
        }
        for row in self.store.every_run("paused").await? {
            if self.resumes_at(&row).is_none_or(|due| at < due) {
                continue;
            }
            if let Err(fault) = self.resume_run(&row.run_id, Some(&row)).await {
                let cause = fault.message();
                tracing::warn!(cause, "Could not resume a paused workflow run");
            }
        }
        self.prune(at).await
    }

    async fn prune(&self, at: i64) -> Done<()> {
        if self.registered.is_empty() {
            return Ok(());
        }
        // A test clock starts at the epoch, and there is no text for a time before it.
        let before = format_iso((at - PRUNE_AFTER_MS).max(0))?;
        for (run_id, _) in self.store.prunable(&before, PRUNE_BATCH).await? {
            let pruned = match runs::clear(self, &run_id).await {
                Ok(()) => self.store.engine_pruned(&run_id).await,
                Err(error) => Err(error),
            };
            // Left unmarked, so the next sweep tries it again.
            if let Err(error) = pruned {
                tracing::warn!(%error, "Could not prune a workflow run's engine journal");
            }
        }
        let kept = match &self.skipped_runs_kept {
            None => None,
            Some(read) => read().await,
        };
        let kept = kept.unwrap_or(DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT);
        self.store.prune_skipped(kept, SKIPPED_PRUNE_BATCH).await?;
        Ok(())
    }

    /// Start what each schedule is due for, once, however long ago that was.
    async fn fire_schedules(self: &Arc<Self>) -> Done<()> {
        let now = (self.clock)();
        for &at in &self.latest {
            let registered = &self.registered[at];
            for trigger in registered.definition.triggers() {
                let EngineTrigger::Schedule(trigger) = trigger else {
                    continue;
                };
                let id = format!("{}/{}", registered.name, trigger.id);
                if let Some(due) = self.store.trigger_next(&id).await? {
                    let due_at = date_parse(&due).unwrap_or(i64::MIN / 2);
                    if now < due_at {
                        continue;
                    }
                    if !is_missed_fixed_time_run(&trigger.schedule, DateTime(due_at), DateTime(now))
                    {
                        // The key is the time it was due, so a crash before the next line starts
                        // no second run.
                        let options = StartOptions {
                            idempotency_key: format!("trigger:{id}:{due}"),
                            parent: None,
                            version: None,
                        };
                        let input = Payload::Raw(json!({ "scheduledAt": due }));
                        // Not moved past a time it has not started: the next sweep tries that one
                        // again.
                        if let Err(fault) = self.start(&registered.name, input, &options).await {
                            let error = fault.message();
                            tracing::warn!(
                                trigger = id,
                                error,
                                "A scheduled workflow run did not start"
                            );
                            continue;
                        }
                    }
                }
                let next = next_scheduled_run_at(&trigger.schedule, DateTime(now), &self.zone);
                if let Some(next) = next {
                    self.store.trigger_set(&id, &format_iso(next.0)?).await?;
                }
            }
        }
        Ok(())
    }

    /// Start a run for each issue or pull request opened since the trigger last looked. The first
    /// look only notes the time, so a workflow never starts on everything that was already there.
    async fn fire_opened(self: &Arc<Self>) -> Done<()> {
        let now = (self.clock)();
        for &at in &self.latest {
            let registered = &self.registered[at];
            for trigger in registered.definition.triggers() {
                let EngineTrigger::Opened(trigger) = trigger else {
                    continue;
                };
                let id = format!("{}/{}", registered.name, trigger.id);
                let Some(since) = self.store.trigger_next(&id).await? else {
                    self.store.trigger_set(&id, &format_iso(now)?).await?;
                    continue;
                };
                {
                    let mut looked_at = lock(&self.looked_at);
                    if looked_at
                        .get(&id)
                        .is_some_and(|last| now - last < LOOK_EVERY_MS)
                    {
                        continue;
                    }
                    looked_at.insert(id.clone(), now);
                }
                let since = date_parse(&since).unwrap_or(now);
                let looked = self.look(&registered.name, &id, &trigger, since).await;
                if let Err(fault) = looked {
                    let error = fault.message();
                    tracing::warn!(
                        trigger = id,
                        error,
                        "A workflow could not look for new work"
                    );
                }
            }
        }
        Ok(())
    }

    async fn found(&self, trigger: &OpenedTrigger) -> Done<Vec<Value>> {
        let broke = |error: String| Fault::Broke(error);
        if trigger.kind == "issues" {
            let query = IssueQuery {
                project: trigger.project.clone(),
                // Closed ones too: an item can open and close between two looks.
                state: Some(IssueListState::All),
                sort: Some(IssueListSort::Created),
                limit: Some(LOOK_AT_MOST),
                labels: trigger.labels.clone(),
                query: trigger.query.clone(),
                assignee: None,
            };
            let entries: Vec<IssueListEntry> =
                (self.forge.issues_list(&query).await).map_err(|error| broke(error.reason))?;
            return (entries.iter())
                .map(|entry| serde_json::to_value(entry).map_err(|error| broke(error.to_string())))
                .collect();
        }
        let query = PullRequestQuery {
            project: trigger.project.clone(),
            state: Some("all".to_owned()),
            limit: Some(LOOK_AT_MOST),
            query: trigger.query.clone(),
        };
        (self.forge.pull_requests_list(&query).await).map_err(|error| broke(error.reason))
    }

    async fn look(
        self: &Arc<Self>,
        workflow: &str,
        id: &str,
        trigger: &OpenedTrigger,
        since: i64,
    ) -> Done<()> {
        let entries = self.found(trigger).await?;
        let read = entries.len();
        // From the mark on, not after it: two items can share a moment. As times, since a host
        // writes them in its own format and the mark is ours.
        let mut fresh: Vec<(Value, i64)> = entries
            .into_iter()
            .filter_map(|entry| {
                let created = date_parse(entry["createdAt"].as_str()?)?;
                (created >= since).then_some((entry, created))
            })
            .collect();
        fresh.sort_by_key(|(_, created)| *created);
        if read >= LOOK_AT_MOST as usize && fresh.len() == read {
            tracing::warn!(
                trigger = id,
                read,
                "More new items than one look reads; older ones among them start no run"
            );
        }
        for (entry, created) in fresh {
            // The key is the address, so an issue seen twice is still one run. One the workflow
            // turns down is passed over, so it does not hold back the ones after it.
            let url = entry["url"].as_str().unwrap_or_default().to_owned();
            let key = format!("trigger:{id}:{url}");
            let new = !lock(&self.turned_down).contains(&key)
                && self.store.run_by_key(workflow, &key).await?.is_none();
            if new {
                let reference = self.reference_of(&entry);
                let options = StartOptions {
                    idempotency_key: key.clone(),
                    parent: None,
                    version: None,
                };
                match self.start(workflow, Payload::Raw(entry), &options).await {
                    // What started the run is the first thing it touched.
                    Ok(started) => {
                        note_for(&self.store, &started.run_id, None, reference).await;
                    }
                    Err(Fault::Refused(WorkflowError::Input(error))) => {
                        lock(&self.turned_down).insert(key);
                        tracing::warn!(
                            trigger = id,
                            item = url,
                            %error,
                            "A workflow turned down an item it was started on"
                        );
                    }
                    Err(fault) => return Err(fault),
                }
            }
            self.store.trigger_set(id, &format_iso(created)?).await?;
        }
        Ok(())
    }

    fn reference_of(&self, entry: &Value) -> ReferenceInput {
        let text = |key: &str| entry[key].as_str().unwrap_or_default().to_owned();
        let said = |key: &str| entry[key].as_str().map(str::to_owned);
        if entry.get("tracker").is_some() {
            let issue = IssueRef {
                project_id: text("projectId"),
                tracker: text("tracker"),
                host: said("host"),
                scope: text("scope"),
                key: text("key"),
            };
            let category = entry["state"]["category"].as_str().unwrap_or_default();
            let seen = IssueSeen {
                title: text("title"),
                url: text("url"),
                state: IssueState {
                    category: category.to_owned(),
                },
            };
            return issue_reference(&issue, Some(&seen));
        }
        let pull_request = PullRequestRef {
            project_id: text("projectId"),
            host: text("host"),
            repository: text("repository"),
            number: entry["number"].as_u64().unwrap_or_default(),
        };
        let seen = PullRequestSeen {
            title: said("title"),
            url: said("url"),
            state: said("state"),
        };
        pull_request_reference_of(&self.hosts, &pull_request, Some(&seen))
    }

    /// End each wait on a pull request that has got where the wait wanted it.
    async fn fire_watches(self: &Arc<Self>) -> Done<()> {
        let now = (self.clock)();
        for wait in self.store.watches().await? {
            let watched = json_value(wait.watch_json.as_deref().unwrap_or("null"))?;
            // An agent's turn is watched by a task of its own, started again here after a reload.
            if watched.get("agent").is_some() {
                self.see_turn(wait);
                continue;
            }
            let id = format!("watch:{}/{}", wait.run_id, wait.name);
            {
                let mut looked_at = lock(&self.looked_at);
                if looked_at
                    .get(&id)
                    .is_some_and(|last| now - last < LOOK_EVERY_MS)
                {
                    continue;
                }
                looked_at.insert(id.clone(), now);
            }
            // The wait's own timeout is what ends a wait on something that cannot be read.
            if let Err(fault) = self.watch_pull_request(&wait, &id, watched, now).await {
                let error = fault.message();
                tracing::warn!(
                    wait = id,
                    error,
                    "A workflow could not look at a pull request"
                );
            }
        }
        Ok(())
    }

    async fn watch_pull_request(
        self: &Arc<Self>,
        wait: &WaitRow,
        id: &str,
        watched: Value,
        now: i64,
    ) -> Done<()> {
        let broke = |error: serde_json::Error| Fault::Broke(error.to_string());
        let PullRequestWatch::PullRequest {
            until,
            pull_request,
        } = serde_json::from_value(watched).map_err(broke)?;
        // Each look keeps where the pull request stands on the wait's own step.
        let references = step_references(
            Arc::new(self.store.clone()),
            wait.run_id.clone(),
            wait.name.clone(),
        );
        let forge = self.forge.with_step_references(references);
        let detail = (forge.pull_requests_read(&pull_request).await)
            .map_err(|error| Fault::Broke(error.reason))?;
        let standing = standing_of(&detail).map_err(broke)?;
        // How long the host has listed no checks, not how long the wait is open: a push can clear
        // the list for a moment in the middle of a long wait.
        let without = {
            let mut since = lock(&self.no_checks_since);
            if standing.checks == StandingChecks::None {
                now - *since.entry(id.to_owned()).or_insert(now)
            } else {
                since.remove(id);
                0
            }
        };
        if !is_settled(until, &standing, without) {
            return Ok(());
        }
        let value = serde_json::to_value(&standing).map_err(broke)?;
        let woke = json!({ "expired": false, "value": value });
        let claimed = (self.store).wait_signalled(&wait.run_id, &wait.name, &woke, None);
        if !claimed.await? {
            return Ok(());
        }
        lock(&self.looked_at).remove(id);
        lock(&self.no_checks_since).remove(id);
        self.wake(wait, woke).await
    }
}
