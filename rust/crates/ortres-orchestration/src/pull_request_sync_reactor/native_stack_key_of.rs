//! One sweep over the linked pull requests: which are due, what their hosts answer, and what that
//! changes in the links.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, join_all};
use ortres_shared::date_parse::date_parse;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_pull_requests::{
    normalize_thread_pull_request_key, thread_pull_request_keys_equal, visible_thread_pull_requests,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::inputs::{SourceControlDefinitions, SummaryOptions};
use super::start::{FailedRead, Reactor, ReactorState};
use super::support::{Failure, caught, for_each, link_key_of, link_key_source};
use super::{
    CLOSED_FINAL_AFTER_MS, FAILED_READ_BACKOFF_MS, QUIET_AFTER_MS, QUIET_SYNC_INTERVAL_MS,
    SLOW_SYNC_INTERVAL_MS, snapshot_fields_equal, snapshot_fields_of, stacks_equal,
    with_known_mergeability,
};
use crate::orchestrator::helpers::{list, spread, text};

/// Wider than one summary batch, so reads that finish their cache checks at different times still
/// share batches.
const BATCHED_WIDTH: usize = 100;
/// One read per pull request, often a CLI process, so these keep the narrower width.
const UNBATCHED_WIDTH: usize = 25;

/// JavaScript's `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SweepScope {
    All,
    Requested,
}

struct LinkEntry {
    thread: Arc<Value>,
    link: Value,
}

/// The links to one pull request from the threads of one project. Reads depend on the project's
/// checkout and credentials, including their failures.
struct Group {
    key: String,
    pull_request_key: String,
    /// Pauses and batching both belong to a project's host.
    pause_key: String,
    /// `referenceOf` the first entry.
    reference: Value,
    entries: Vec<LinkEntry>,
}

impl Group {
    fn project_id(&self) -> &str {
        text(&self.reference, "projectId").unwrap_or_default()
    }

    /// The first entry's link; a group has at least one.
    fn link(&self) -> &Value {
        self.entries
            .first()
            .map_or(&Value::Null, |entry| &entry.link)
    }
}

/// `isUnsettled`.
fn is_unsettled(thread: &Value) -> bool {
    thread["settledOverride"] != "settled" && thread["settledAt"].is_null()
}

/// `isDue`.
fn is_due(state: &ReactorState, group: &Group, now_ms: i64) -> bool {
    let key = &group.key;
    let failed = state.failed_reads.get(key);
    if failed.is_some_and(|failed| failed.retry_at_ms > now_ms) {
        return false;
    }
    if state.requested.contains(key) {
        return true;
    }
    let mut snapshots = Vec::new();
    for entry in &group.entries {
        if is_unsettled(&entry.thread) {
            snapshots.push(&entry.link["snapshot"]);
        }
    }
    if snapshots.is_empty() {
        return false;
    }
    let last = state.last_synced_at.get(key);
    let has_waited = |interval_ms: i64| last.is_none_or(|last| now_ms - last >= interval_ms);
    if state.missing.contains(key) {
        return has_waited(SLOW_SYNC_INTERVAL_MS);
    }
    if state.retry_stacks.contains(key) || snapshots.iter().any(|snapshot| snapshot.is_null()) {
        return true;
    }
    let is_older_than = |snapshot: &Value, key: &str, age_ms: i64| {
        let at_ms = text(snapshot, key).and_then(date_parse);
        at_ms.is_some_and(|at_ms| now_ms - at_ms >= age_ms)
    };
    // Merged snapshots without mergedAt cannot settle threads; reread slowly until supplied.
    let is_final = |snapshot: &Value| match text(snapshot, "state") {
        Some("merged") => !snapshot["mergedAt"].is_null(),
        Some("closed") => is_older_than(snapshot, "closedAt", CLOSED_FINAL_AFTER_MS),
        _ => false,
    };
    if snapshots.iter().all(|snapshot| is_final(snapshot)) {
        return false;
    }
    snapshots.retain(|snapshot| snapshot["state"] == "open");
    if snapshots.is_empty() {
        return has_waited(SLOW_SYNC_INTERVAL_MS);
    }
    let is_quiet = snapshots
        .iter()
        .all(|snapshot| is_older_than(snapshot, "updatedAt", QUIET_AFTER_MS));
    !is_quiet || has_waited(QUIET_SYNC_INTERVAL_MS)
}

fn is_paused(state: &ReactorState, pause_key: &str, at_ms: i64) -> bool {
    state
        .paused_until
        .get(pause_key)
        .is_some_and(|until_ms| *until_ms > at_ms)
}

/// `siblingChangeRequestUrl`: another layer of the stack `url` belongs to, in its host's canonical
/// shape.
fn sibling_change_request_url(
    hosts: &dyn SourceControlDefinitions,
    url: &str,
    number: u64,
) -> Option<String> {
    if !(1..=MAX_SAFE_INTEGER).contains(&number) {
        return None;
    }
    hosts.change_request_url(&hosts.parse_change_request(url)?, number)
}

/// `nativeStackKeyOf`. Stack ids are unique only within a repository, e.g. GitHub's fallback to the
/// stack number.
fn native_stack_key_of(
    hosts: &dyn SourceControlDefinitions,
    link: &Value,
    stack: &Value,
) -> String {
    let key = normalize_thread_pull_request_key(hosts, &link_key_source(link));
    let id = text(stack, "id").unwrap_or_default();
    format!("{}/{}#stack:{id}", key.host, key.repository)
}

/// `sameLayerNumbers`.
fn same_layer_numbers(left: &Value, right: &Value) -> bool {
    let numbers = |stack: &Value| -> Vec<Value> {
        let layers = list(stack, "layers").iter();
        layers.map(|layer| layer["number"].clone()).collect()
    };
    numbers(left) == numbers(right)
}

/// `rateLimitRetryAt`.
fn rate_limit_retry_at(cause: &Failure) -> Option<i64> {
    let Failure::Encoded(error) = cause else {
        return None;
    };
    let mut error = Some(error);
    while let Some(current) = error.filter(|error| error.is_object()) {
        if current["_tag"] == "PullRequestProviderError" && current["reason"] == "rate-limited" {
            let retry_at = &current["retryAt"];
            return retry_at
                .as_i64()
                .or_else(|| retry_at.as_f64().map(|at_ms| at_ms.ceil() as i64));
        }
        error = current.get("cause");
    }
    None
}

/// What one sweep keeps.
struct Sweep<'a> {
    reactor: &'a Reactor,
    now_ms: i64,
    groups: Vec<Group>,
    /// Fresh stack reads by group, so a member flagged by a sibling is compared against what the
    /// host answered this sweep, not the saved layers that sibling is about to replace.
    stacks_read: Mutex<HashMap<String, Value>>,
    /// `linkedThisSweep`. One entry at a time holds it while it is persisted.
    persistence: tokio::sync::Mutex<HashSet<String>>,
    /// Why reads were skipped: the reason, how often, and the first group's key.
    skips: Mutex<Vec<(String, usize, String)>>,
}

impl Reactor {
    /// `sweep`.
    pub(super) async fn sweep(&self, scope: SweepScope) -> Result<(), Failure> {
        let threads = self
            .services
            .projections
            .get_threads_with_pull_requests(None, false)
            .await?;
        let now_ms = self.services.clock.now();
        let sweep = Sweep {
            reactor: self,
            now_ms,
            groups: self.groups_of(threads),
            stacks_read: Mutex::default(),
            persistence: tokio::sync::Mutex::default(),
            skips: Mutex::default(),
        };
        let mut by_host: Vec<Vec<&Group>> = Vec::new();
        {
            let mut state = self.state();
            state.begin_sweep(&sweep.groups, now_ms);
            let mut hosts: HashMap<&str, usize> = HashMap::new();
            for group in &sweep.groups {
                if scope == SweepScope::Requested && !state.requested.contains(&group.key) {
                    continue;
                }
                let index = *hosts.entry(&group.pause_key).or_insert(by_host.len());
                match by_host.get_mut(index) {
                    Some(host) => host.push(group),
                    None => by_host.push(vec![group]),
                }
            }
        }
        let batched = Semaphore::new(BATCHED_WIDTH);
        let unbatched = Semaphore::new(UNBATCHED_WIDTH);
        let mut reads: Vec<BoxFuture<'_, ()>> = Vec::new();
        for host in &by_host {
            reads.push(Box::pin(sweep.read_host(host, &batched, &unbatched)));
        }
        join_all(reads).await;
        let skips = sweep.skips.into_inner();
        for (reason, count, key) in skips.unwrap_or_else(PoisonError::into_inner) {
            tracing::warn!(count, key, reason, "pull request sync skipped");
        }
        Ok(())
    }

    fn groups_of(&self, threads: Vec<Value>) -> Vec<Group> {
        let hosts = &*self.services.source_control;
        let mut groups: Vec<Group> = Vec::new();
        let mut index_by_key: HashMap<String, usize> = HashMap::new();
        for thread in threads {
            let thread = Arc::new(thread);
            let project_id = text(&thread, "projectId").unwrap_or_default();
            for link in visible_thread_pull_requests(list(&thread, "pullRequests")) {
                let pull_request_key = link_key_of(hosts, &link);
                let key = format!("{project_id}\0{pull_request_key}");
                let index = *index_by_key.entry(key.clone()).or_insert(groups.len());
                let entry = LinkEntry {
                    thread: Arc::clone(&thread),
                    link,
                };
                if let Some(group) = groups.get_mut(index) {
                    group.entries.push(entry);
                    continue;
                }
                let link = &entry.link;
                let host = normalize_thread_pull_request_key(hosts, &link_key_source(link)).host;
                groups.push(Group {
                    key,
                    pull_request_key,
                    pause_key: format!("{project_id}\0{host}"),
                    reference: json!({
                        "projectId": project_id,
                        "host": host,
                        "repository": link["repository"],
                        "number": link["number"],
                    }),
                    entries: vec![entry],
                });
            }
        }
        groups
    }
}

impl ReactorState {
    /// Takes the requests since the last sweep, and forgets the pull requests that nothing links.
    fn begin_sweep(&mut self, groups: &[Group], now_ms: i64) {
        // A host-level refresh reaches every project, each retaining its own pending retry.
        for group in groups {
            if !self.pending_requests.contains(&group.pull_request_key) {
                continue;
            }
            self.requested.insert(group.key.clone());
            // A new request reads at once; a failure after it backs off further, not from the start.
            if let Some(failed) = self.failed_reads.get_mut(&group.key) {
                failed.retry_at_ms = now_ms;
            }
        }
        self.pending_requests.clear();
        let keys: HashSet<&str> = groups.iter().map(|group| group.key.as_str()).collect();
        self.last_synced_at
            .retain(|key, _| keys.contains(key.as_str()));
        self.failed_reads
            .retain(|key, _| keys.contains(key.as_str()));
        self.retry_stacks.retain(|key| keys.contains(key.as_str()));
        self.missing.retain(|key| keys.contains(key.as_str()));
        self.requested.retain(|key| keys.contains(key.as_str()));
    }
}

impl Sweep<'_> {
    async fn read_host(&self, groups: &[&Group], batched: &Semaphore, unbatched: &Semaphore) {
        let Some(first) = groups.first() else {
            return;
        };
        // A host paused or with nothing due skips the lookup. Stack retries only flag groups on
        // the flagging group's own host, so nothing on it becomes due this sweep.
        {
            let state = self.reactor.state();
            if is_paused(&state, &first.pause_key, self.now_ms)
                || !groups
                    .iter()
                    .any(|group| is_due(&state, group, self.now_ms))
            {
                return;
            }
        }
        let pull_requests = &self.reactor.services.pull_requests;
        let (width, slots) = if pull_requests.batches_reads(first.reference.clone()).await {
            (BATCHED_WIDTH, batched)
        } else {
            (UNBATCHED_WIDTH, unbatched)
        };
        let mut reads: Vec<BoxFuture<'_, ()>> = Vec::new();
        for group in groups.iter().copied() {
            reads.push(Box::pin(self.read_if_due(group, slots)));
        }
        for_each(width, reads).await;
    }

    /// `readIfDue`. Judged once a slot is free, so a stack retry a sibling flags meanwhile still
    /// counts, and pauses set during the sweep apply at once.
    async fn read_if_due(&self, group: &Group, slots: &Semaphore) {
        let _slot = slots.acquire().await;
        let started_at_ms = self.reactor.services.clock.now();
        let is_read = {
            let state = self.reactor.state();
            is_due(&state, group, self.now_ms) && !is_paused(&state, &group.key, started_at_ms)
        };
        if is_read {
            self.read_group(group).await;
        }
    }

    async fn read_group(&self, group: &Group) {
        let Err(cause) = caught(self.sync_group(group)).await else {
            return;
        };
        let mut state = self.reactor.state();
        if let Some(retry_at_ms) = rate_limit_retry_at(&cause) {
            let paused_until = state.paused_until.entry(group.pause_key.clone());
            let until_ms = paused_until.or_insert(retry_at_ms);
            *until_ms = retry_at_ms.max(*until_ms);
        } else {
            let previous = state.failed_reads.get(&group.key);
            let backoff_ms = previous.map_or(FAILED_READ_BACKOFF_MS, |previous| {
                (previous.backoff_ms * 2).min(SLOW_SYNC_INTERVAL_MS)
            });
            let failed = FailedRead {
                retry_at_ms: self.now_ms + backoff_ms,
                backoff_ms,
            };
            state.failed_reads.insert(group.key.clone(), failed);
        }
        drop(state);
        let reason = cause.to_string();
        let mut skips = self.skips.lock().unwrap_or_else(PoisonError::into_inner);
        match skips.iter_mut().find(|(known, _, _)| *known == reason) {
            Some((_, count, _)) => *count += 1,
            None => skips.push((reason, 1, group.key.clone())),
        }
    }

    /// `syncGroup`.
    async fn sync_group(&self, group: &Group) -> Result<(), Failure> {
        let Group { key, reference, .. } = group;
        let pull_requests = &self.reactor.services.pull_requests;
        // A held merged summary is served without asking the host, so a snapshot still missing its
        // merge time has to drop it or the slow-cadence re-read would hand back the same gap.
        let is_missing_merged_at = group.entries.iter().any(|entry| {
            let snapshot = &entry.link["snapshot"];
            snapshot["state"] == "merged" && snapshot["mergedAt"].is_null()
        });
        let (is_refresh_requested, is_stack_retry) = {
            let state = self.reactor.state();
            (
                state.requested.contains(key),
                state.retry_stacks.contains(key),
            )
        };
        // A stack retry reads past the cache, or it could get back the layer list it is retrying.
        let is_invalidated = is_refresh_requested || is_missing_merged_at || is_stack_retry;
        if is_invalidated {
            pull_requests.invalidate(reference.clone()).await;
        }
        let options = SummaryOptions {
            recover_transient_failure: false,
            bypass_cache: false,
        };
        let summary = match pull_requests.summary(reference.clone(), options).await {
            Ok(summary) => summary,
            Err(error) => {
                if error["reason"] == "not-found" || error["_tag"] == "PullRequestUnavailableError"
                {
                    // Not-found, or a host this server cannot read, won't change by asking again
                    // next sweep: it consumes the refresh and starts the backoff.
                    let mut state = self.reactor.state();
                    state.missing.insert(key.clone());
                    state.last_synced_at.insert(key.clone(), self.now_ms);
                    state.requested.remove(key);
                }
                return Err(Failure::Encoded(error));
            }
        };
        self.reactor.state().missing.remove(key);
        let fields = snapshot_fields_of(&summary);
        let is_changed = group.entries.iter().any(|entry| {
            let snapshot = &entry.link["snapshot"];
            snapshot.is_null()
                || !snapshot_fields_equal(
                    snapshot,
                    &with_known_mergeability(snapshot, &fields, &summary["provider"]),
                )
                || summary
                    .get("stack")
                    .is_some_and(|stack| entry.link["stack"]["number"] != stack["number"])
        });
        let is_known_unstacked = summary.get("stack").is_some_and(Value::is_null)
            && group
                .entries
                .iter()
                .all(|entry| entry.link["stack"].is_null());
        // A sibling can flag this group while its summary read is in flight.
        let is_flagged = self.reactor.state().retry_stacks.contains(key);
        let needs_stack = is_refresh_requested || is_flagged || is_changed;
        if !is_invalidated && is_flagged && !is_known_unstacked {
            pull_requests.invalidate(reference.clone()).await;
        }
        let fetched_stack = if needs_stack {
            // The retry this read answers is consumed before the read, not after it: a sibling may
            // flag this group again while the read is in flight, and that flag must survive to the
            // next sweep because the answer below may predate the sibling's layers.
            self.reactor.state().retry_stacks.remove(key);
            let stack = if is_known_unstacked {
                Some(Value::Null)
            } else {
                self.fetch_stack(group).await?
            };
            let Some(stack) = stack else {
                self.reactor.state().retry_stacks.insert(key.clone());
                return Ok(());
            };
            self.flag_stale_siblings(group, &stack);
            Some(stack)
        } else {
            None
        };
        {
            // The host answered, so the cadence clock ticks even if a dispatch below is rejected.
            let mut state = self.reactor.state();
            state.last_synced_at.insert(key.clone(), self.now_ms);
            state.failed_reads.remove(key);
            state.requested.remove(key);
        }
        for entry in &group.entries {
            let synced =
                self.sync_entry(entry, &fields, fetched_stack.as_ref(), &summary["provider"]);
            if let Err(cause) = caught(synced).await {
                self.reactor.state().retry_stacks.insert(key.clone());
                let thread_id = text(&entry.thread, "id");
                tracing::warn!(thread_id, key, %cause, "pull request sync skipped");
            }
        }
        Ok(())
    }

    /// The stack the host has, `null` for none, or `None` when the read failed.
    async fn fetch_stack(&self, group: &Group) -> Result<Option<Value>, Failure> {
        let pull_requests = &self.reactor.services.pull_requests;
        let read = async { Ok(pull_requests.stack(group.reference.clone()).await?) };
        match caught(read).await {
            Ok(None) => Ok(Some(Value::Null)),
            Ok(Some(stack)) => Ok(Some(spread(&json!({ "kind": "native" }), stack))),
            Err(cause) if rate_limit_retry_at(&cause).is_some() => {
                let mut state = self.reactor.state();
                state.retry_stacks.insert(group.key.clone());
                Err(cause)
            }
            Err(cause) => {
                tracing::warn!(key = group.key, %cause, "pull request stack lookup failed");
                Ok(None)
            }
        }
    }

    /// New upper layers leave older members' fields unchanged; differing layer lists need a stack
    /// read. Only flags siblings in the same project: different credentials can yield lists that
    /// never agree.
    fn flag_stale_siblings(&self, group: &Group, fetched: &Value) {
        let mut stacks_read = self
            .stacks_read
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        stacks_read.insert(group.key.clone(), fetched.clone());
        if fetched.is_null() {
            return;
        }
        let hosts = &*self.reactor.services.source_control;
        let fetched_key = native_stack_key_of(hosts, group.link(), fetched);
        for sibling in &self.groups {
            if sibling.key == group.key || sibling.project_id() != group.project_id() {
                continue;
            }
            let read_this_sweep = stacks_read.get(&sibling.key);
            let is_stale = sibling.entries.iter().any(|entry| {
                let stack = read_this_sweep
                    .filter(|stack| stack.is_null())
                    .unwrap_or(&entry.link["stack"]);
                !stack.is_null()
                    && !same_layer_numbers(stack, fetched)
                    && native_stack_key_of(hosts, &entry.link, stack) == fetched_key
            });
            if is_stale {
                let mut state = self.reactor.state();
                state.retry_stacks.insert(sibling.key.clone());
            }
        }
    }

    /// `syncEntry`.
    async fn sync_entry(
        &self,
        entry: &LinkEntry,
        host_fields: &Value,
        fetched_stack: Option<&Value>,
        provider: &Value,
    ) -> Result<(), Failure> {
        let services = &self.reactor.services;
        let hosts = &*services.source_control;
        let LinkEntry { thread, link } = entry;
        let mut linked_this_sweep = self.persistence.lock().await;
        let thread_id = text(thread, "id").unwrap_or_default();
        let fields = with_known_mergeability(&link["snapshot"], host_fields, provider);
        let next_stack = fetched_stack.unwrap_or(&link["stack"]);
        let is_changed = link["snapshot"].is_null()
            || !snapshot_fields_equal(&link["snapshot"], &fields)
            || !stacks_equal(&link["stack"], next_stack);
        let host = normalize_thread_pull_request_key(hosts, &link_key_source(link)).host;
        // Persist siblings before terminal snapshots trigger settlement; settled threads get
        // snapshots without new links.
        let layers = fetched_stack
            .filter(|_| is_unsettled(thread))
            .map(|stack| list(stack, "layers"))
            .unwrap_or_default();
        for layer in layers {
            let layer_key = json!({
                "host": host,
                "repository": link["repository"],
                "number": layer["number"],
            });
            let dedupe_key = format!("{thread_id}:{}", link_key_of(hosts, &layer_key));
            if linked_this_sweep.contains(&dedupe_key) {
                continue;
            }
            // Tombstones count as present: a dismissed layer is never re-added.
            let mut existing = list(thread, "pullRequests").iter();
            if existing.any(|link| thread_pull_request_keys_equal(hosts, link, &layer_key)) {
                continue;
            }
            let url = text(link, "url").unwrap_or_default();
            let url = layer["number"]
                .as_u64()
                .and_then(|number| sibling_change_request_url(hosts, url, number));
            let Some(url) = url else {
                continue;
            };
            let uuid = (services.random_uuid)();
            let command = json!({
                "type": "thread.pull-request.link",
                "commandId": format!("server:pr-stack-link:{thread_id}:{uuid}"),
                "threadId": thread_id,
                "host": host,
                "repository": link["repository"],
                "number": layer["number"],
                "url": url,
                "source": "stack",
            });
            services.orchestrator.dispatch(command).await?;
            linked_this_sweep.insert(dedupe_key);
        }
        if is_changed {
            let uuid = (services.random_uuid)();
            let synced_at = json!({ "syncedAt": format_iso_millis(self.now_ms) });
            let command = json!({
                "type": "thread.pull-request-link.sync",
                "commandId": format!("server:pr-sync:{thread_id}:{uuid}"),
                "threadId": thread_id,
                "host": host,
                "repository": link["repository"],
                "number": link["number"],
                "snapshot": spread(&fields, synced_at),
                "stack": next_stack,
            });
            services.orchestrator.dispatch(command).await?;
        }
        Ok(())
    }
}
