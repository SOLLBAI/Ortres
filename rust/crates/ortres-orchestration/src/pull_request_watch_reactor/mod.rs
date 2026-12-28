//! Ports `orchestration-v2/PullRequestWatchReactor.ts`: reads the pull requests that threads watch,
//! and wakes a thread when one of its own has news.
//!
//! This file has the inputs, what a watch is to the reactor, and when it reads. `read_group` asks
//! the host, `remarks` pages through review threads, and `wakes` records what a pass found.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::future::{BoxFuture, join, join_all};
use futures::stream::BoxStream;
use ortres_provider::tool_output::command_indicates_failure;
use ortres_shared::date_parse::date_parse;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::thread_pull_requests::{
    normalize_thread_pull_request_key, visible_thread_pull_requests,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use crate::orchestrator::helpers::{list, text};
use crate::orchestrator::scope::{self, Scope, ScopeRef};
use crate::provider_session_manager::ProviderSessionClock;
use crate::provider_session_manager::fibers::{Fiber, FiberScope};
use crate::pull_request_sync_reactor::support::{
    Failure, caught, fork_parked, link_key_of, link_key_source, log_skipped,
};
use crate::pull_request_sync_reactor::{
    BackgroundOrchestrator, PullRequestProjections, RandomUuid, ServerActivation,
    SourceControlDefinitions,
};
use crate::thread_management_service::is_terminal_run_status;

mod read_group;
mod remarks;
mod wakes;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use read_group::LastRead;
use remarks::ThreadTails;
use wakes::HeldWake;

/// Checks take minutes; faster sweeps waste the account's shared host quota.
const SWEEP_INTERVAL: Duration = Duration::from_secs(2 * 60);
/// Group reads in flight at once, inside the host's own request limit.
const GROUP_READS: usize = 4;

/// `ProviderChangeRequestWatchFingerprint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchFingerprint {
    pub status: String,
    pub remarks: String,
    pub covers_detail: bool,
}

/// `PullRequestService`, as far as the reactor uses it. A `reference` has a `projectId`, `host`,
/// `repository` and `number`. An error is its encoded form with its `message`, and `cause` is the
/// encoded error below it.
pub trait WatchPullRequests: Send + Sync {
    fn watch_fingerprint(
        &self,
        reference: Value,
    ) -> BoxFuture<'_, Result<Option<WatchFingerprint>, Value>>;
    /// `invalidate({ reference }, { notifyReaders })`.
    fn invalidate(&self, reference: Value, notify_readers: bool) -> BoxFuture<'_, ()>;
    /// `detail({ ...reference, allowStale: false })`: a `PullRequestDetail`.
    fn fresh_detail(&self, reference: Value) -> BoxFuture<'_, Result<Value, Value>>;
    /// A `PullRequestActivity`.
    fn activity(&self, reference: Value) -> BoxFuture<'_, Result<Value, Value>>;
    /// `input` is a reference with a `threadId` and a `cursor`.
    fn thread_comments(&self, input: Value) -> BoxFuture<'_, Result<Value, Value>>;
    /// An item for each change that the host reports.
    fn changes(&self, reference: Value) -> BoxStream<'static, ()>;
}

/// What `changeRequestsClosedBy` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClosedChangeRequests {
    Any,
    Named(HashSet<u64>),
}

/// `sourceControlDefinitions`, with what a merge or close command names.
pub trait WatchSourceControl: SourceControlDefinitions {
    fn change_requests_closed_by(&self, command: &str) -> ClosedChangeRequests;
}

/// What `PullRequestWatchReactor.make` takes from its context.
#[derive(Clone)]
pub struct PullRequestWatchServices {
    pub orchestrator: Arc<dyn BackgroundOrchestrator>,
    pub projections: Arc<dyn PullRequestProjections>,
    pub pull_requests: Arc<dyn WatchPullRequests>,
    pub source_control: Arc<dyn WatchSourceControl>,
    pub random_uuid: RandomUuid,
    pub clock: Arc<dyn ProviderSessionClock>,
    pub activation: ServerActivation,
}

/// `WatchTarget`: a watched link of a thread.
struct Target {
    thread_id: String,
    project_id: String,
    /// The host of its normalized key.
    host: String,
    /// `threadPullRequestKeyOf`.
    pull_request: String,
    link: Value,
    /// A `ThreadPullRequestWatch`.
    watch: Value,
    ends_without_read: Option<WatchEndReason>,
}

impl Target {
    fn new(source_control: &dyn WatchSourceControl, thread: &Value, link: Value) -> Self {
        let owned = |key: &str| text(thread, key).unwrap_or_default().to_owned();
        // A merged snapshot still gets one read, so the wake can name the merge commit.
        let is_settled = thread["settledOverride"] == "settled" || !thread["settledAt"].is_null();
        let ends_without_read = if is_settled {
            Some(WatchEndReason::Settled)
        } else if thread["lineage"]["relationshipToParent"] == "subagent" {
            Some(WatchEndReason::Subagent)
        } else {
            None
        };
        Self {
            thread_id: owned("id"),
            project_id: owned("projectId"),
            host: normalize_thread_pull_request_key(source_control, &link_key_source(&link)).host,
            pull_request: link_key_of(source_control, &link),
            watch: link["watch"].clone(),
            link,
            ends_without_read,
        }
    }

    fn number(&self) -> u64 {
        self.link["number"].as_u64().unwrap_or_default()
    }

    fn url(&self) -> &str {
        text(&self.link, "url").unwrap_or_default()
    }

    fn watch_key(&self) -> String {
        format!("{} {}", self.thread_id, self.watch["startedAt"])
    }

    fn life_key(&self) -> String {
        life_key_of(&self.thread_id, &self.pull_request, &self.watch)
    }

    /// `identityOf`.
    fn identity(&self) -> Value {
        json!({
            "host": self.host,
            "repository": self.link["repository"],
            "number": self.link["number"],
        })
    }
}

fn life_key_of(thread_id: &str, pull_request: &str, watch: &Value) -> String {
    format!("{thread_id} {pull_request} {}", watch["startedAt"])
}

/// `WatchGroup`: the watches of one pull request in one project.
struct Group {
    key: String,
    targets: Vec<Arc<Target>>,
    reference: Value,
    /// What its links' snapshots say.
    fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchEndReason {
    Merged,
    Closed,
    Unreadable,
    CommentLimit,
    Settled,
    Subagent,
    Stopped,
}

impl WatchEndReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::Closed => "closed",
            Self::Unreadable => "unreadable",
            Self::CommentLimit => "comment-limit",
            Self::Settled => "settled",
            Self::Subagent => "subagent",
            Self::Stopped => "stopped",
        }
    }
}

/// `WatchLife`: what the log says about a watch once it ends.
#[derive(Debug, Clone)]
struct WatchLife {
    thread_id: String,
    pull_request: String,
    started_at: i64,
    head_sha: Option<String>,
    pushed_at: i64,
    longest_quiet_ms: i64,
    wakes: u32,
    reads: u32,
}

#[derive(Default)]
struct ReactorState {
    lives: HashMap<String, WatchLife>,
    read_failures: HashMap<String, u32>,
    last_reads: HashMap<String, LastRead>,
    thread_tails: HashMap<String, ThreadTails>,
    /// The pull requests of the last sweep, which get host change feeds, with a reference to each.
    current: HashMap<String, Value>,
    /// Each thread's merge and close commands, by item, with the pull requests each names. One
    /// counts while it runs and, if it succeeded, until the read at its end is done.
    agent_ends: HashMap<String, HashMap<String, ClosedChangeRequests>>,
    /// Wakes the current pass found, sent by `send_held` once every read of the pass is done.
    held: Vec<HeldWake>,
}

impl ReactorState {
    fn life_of(&mut self, target: &Target) -> &mut WatchLife {
        self.lives.entry(target.life_key()).or_insert_with(|| {
            let started_at = text(&target.watch, "startedAt").and_then(date_parse);
            let started_at = started_at.unwrap_or_default();
            WatchLife {
                thread_id: target.thread_id.clone(),
                pull_request: target.pull_request.clone(),
                started_at,
                head_sha: text(&target.watch, "headSha").map(str::to_owned),
                pushed_at: started_at,
                longest_quiet_ms: 0,
                wakes: 0,
                reads: 0,
            }
        })
    }

    /// The agent needs no wake for a merge or close it made itself. Anything ending later, as a
    /// `--auto` merge does, is news.
    fn ended_by_agent(&self, target: &Target) -> bool {
        let Some(commands) = self.agent_ends.get(&target.thread_id) else {
            return false;
        };
        commands.values().any(|closed| match closed {
            ClosedChangeRequests::Any => true,
            ClosedChangeRequests::Named(numbers) => numbers.contains(&target.number()),
        })
    }

    fn forget_command(&mut self, thread_id: &str, item_id: &str) {
        if let Some(commands) = self.agent_ends.get_mut(thread_id) {
            commands.remove(item_id);
            if commands.is_empty() {
                self.agent_ends.remove(thread_id);
            }
        }
    }
}

struct Reactor {
    services: PullRequestWatchServices,
    booted_at: i64,
    /// A pass reads watches and records new ones, so passes must not overlap.
    passes: tokio::sync::Mutex<()>,
    /// Never held across an `await`.
    state: Mutex<ReactorState>,
}

/// `PullRequestWatchReactor`. Dropping it ends its sweeps, its feeds and its reads.
pub struct PullRequestWatchReactor {
    reactor: Arc<Reactor>,
    fibers: ScopeRef,
    _scope: Scope,
}

impl PullRequestWatchReactor {
    /// `make`.
    pub fn new(services: PullRequestWatchServices) -> Self {
        let (scope, fibers) = scope::make();
        Self {
            reactor: Arc::new(Reactor {
                booted_at: services.clock.now(),
                services,
                passes: tokio::sync::Mutex::default(),
                state: Mutex::default(),
            }),
            fibers,
            _scope: scope,
        }
    }

    /// `sweep`: reads every watch.
    pub async fn sweep(&self) {
        self.reactor.sweep().await;
    }

    /// `start`. Call it on a Tokio runtime.
    pub fn start(&self) {
        let activation = &self.reactor.services.activation;
        let (reactor, fibers) = (Arc::clone(&self.reactor), self.fibers.clone());
        fork_parked(&self.fibers, activation, async move {
            let mut events = reactor.services.orchestrator.stream_domain_events();
            let mut finished = HashSet::new();
            let handled = async {
                while let Some(event) = events.next().await {
                    reactor.note_agent_command(&event?, &mut finished, &fibers);
                }
                Ok(())
            };
            log_skipped("pull request watch command stream failed", None, handled).await;
        });
        // A watch's first read is its baseline, so it reads now: CI that finishes before the next
        // sweep would otherwise be taken as old news and never wake the thread.
        let reactor = Arc::clone(&self.reactor);
        fork_parked(&self.fibers, activation, async move {
            let mut events = reactor.services.orchestrator.stream_domain_events();
            let handled = async {
                while let Some(event) = events.next().await {
                    for pull_request in reactor.unread_watches(&event?) {
                        reactor.read_on_change(&pull_request).await;
                    }
                }
                Ok(())
            };
            log_skipped("pull request watch event stream failed", None, handled).await;
        });
        let reactor = Arc::clone(&self.reactor);
        fork_parked(&self.fibers, activation, async move {
            let mut feeds = Feeds {
                scope: FiberScope::new(),
                running: HashMap::new(),
            };
            loop {
                reactor.sweep().await;
                feeds.follow(&reactor).await;
                reactor.services.clock.sleep(SWEEP_INTERVAL).await;
            }
        });
    }
}

/// One feed per pull request: the host keeps one subscription per pull request and account.
struct Feeds {
    scope: FiberScope,
    running: HashMap<String, Fiber>,
}

impl Feeds {
    async fn follow(&mut self, reactor: &Arc<Reactor>) {
        let wanted = reactor.state().current.clone();
        let running = self.running.keys();
        let stale: Vec<String> = running
            .filter(|pull_request| !wanted.contains_key(*pull_request))
            .cloned()
            .collect();
        for pull_request in stale {
            if let Some(feed) = self.running.remove(&pull_request) {
                feed.interrupt().await;
            }
        }
        for (pull_request, reference) in wanted {
            // An ended feed restarts here, so a host that refused it is asked again each sweep.
            let feed = self.running.get(&pull_request);
            if feed.is_some_and(|feed| !feed.has_ended()) {
                continue;
            }
            let (reactor, key) = (Arc::clone(reactor), pull_request.clone());
            let feed = self.scope.fork(async move {
                reactor.follow_changes(&key, reference).await;
            });
            self.running.insert(pull_request, feed);
        }
    }
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, Failure> {
    T::deserialize(value).map_err(|error| Failure::Defect(error.to_string()))
}

/// `snapshotFingerprint`.
fn snapshot_fingerprint(target: &Target) -> String {
    let snapshot = &target.link["snapshot"];
    if snapshot.is_null() {
        return String::new();
    }
    let fields = [
        "state",
        "updatedAt",
        "checksState",
        "mergeability",
        "rebaseRequired",
        "reviewDecision",
        "isDraft",
    ];
    fields.map(|key| snapshot[key].to_string()).join(" ")
}

/// Groups by project because checkout access differs; one failure must not end another project's
/// watches.
fn groups_of(targets: Vec<Arc<Target>>) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for target in targets {
        let key = format!("{} {}", target.project_id, target.pull_request);
        if let Some(group) = groups.iter_mut().find(|group| group.key == key) {
            group.targets.push(target);
            continue;
        }
        let mut reference = target.identity();
        reference["projectId"] = json!(target.project_id);
        groups.push(Group {
            key,
            targets: vec![target],
            reference,
            fingerprint: String::new(),
        });
    }
    for group in &mut groups {
        let snapshots = group.targets.iter();
        let mut snapshots: Vec<String> = snapshots
            .map(|target| snapshot_fingerprint(target))
            .collect();
        snapshots.sort_unstable();
        snapshots.dedup();
        group.fingerprint = snapshots.join("\n");
    }
    groups
}

impl Reactor {
    fn state(&self) -> MutexGuard<'_, ReactorState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn sweep(&self) {
        let message = "pull request watch sweep failed";
        log_skipped(message, None, self.pass(None)).await;
    }

    async fn read_on_change(&self, pull_request: &str) {
        if let Err(cause) = caught(self.pass(Some(pull_request))).await {
            tracing::warn!(pull_request, %cause, "pull request watch change read failed");
        }
    }

    async fn follow_changes(&self, pull_request: &str, reference: Value) {
        let mut changes = self.services.pull_requests.changes(reference);
        // A review sends an event per comment; those landing during a read make one more.
        let (offer, mut offered) = watch::channel(());
        let offers = async move {
            while changes.next().await.is_some() {
                offer.send_replace(());
            }
        };
        let reads = async {
            while offered.changed().await.is_ok() {
                self.read_on_change(pull_request).await;
            }
        };
        join(offers, reads).await;
    }

    /// Every watch, or with `changed`, only that pull request's after its host reported a change.
    async fn pass(&self, changed: Option<&str>) -> Result<(), Failure> {
        let _pass = self.passes.lock().await;
        self.state().held.clear();
        let projections = &self.services.projections;
        let threads = projections
            .get_threads_with_pull_requests(None, false)
            .await?;
        let mut targets = Vec::new();
        for thread in &threads {
            for link in visible_thread_pull_requests(list(thread, "pullRequests")) {
                if !link["watch"].is_object() {
                    continue;
                }
                let target = Target::new(&*self.services.source_control, thread, link);
                if changed.is_none_or(|changed| target.pull_request == changed) {
                    targets.push(Arc::new(target));
                }
            }
        }
        if changed.is_none() {
            self.report_stopped(&targets);
        }
        {
            let mut state = self.state();
            for target in &targets {
                state.life_of(target);
            }
        }
        let (read, ending): (Vec<_>, Vec<_>) = targets
            .into_iter()
            .partition(|target| target.ends_without_read.is_none());
        let groups = groups_of(read);
        if changed.is_none() {
            let present: HashSet<&str> = groups.iter().map(|group| group.key.as_str()).collect();
            let mut state = self.state();
            state.current = groups
                .iter()
                .filter_map(|group| {
                    let pull_request = group.targets.first()?.pull_request.clone();
                    Some((pull_request, group.reference.clone()))
                })
                .collect();
            let is_present = |key: &String| present.contains(key.as_str());
            state.read_failures.retain(|key, _| is_present(key));
            state.last_reads.retain(|key, _| is_present(key));
            state.thread_tails.retain(|key, _| is_present(key));
        }
        for target in &ending {
            let Some(reason) = target.ends_without_read else {
                continue;
            };
            match caught(self.record(target, None, None, None)).await {
                Ok(()) => self.ended(target, reason),
                Err(cause) => tracing::warn!(
                    thread_id = target.thread_id,
                    pull_request = target.pull_request,
                    %cause,
                    "pull request watch stop failed"
                ),
            }
        }
        // Every fingerprint is asked for at once so the host can batch them, and each group reads
        // as soon as its own answer lands rather than waiting on the slowest host.
        let reads = Semaphore::new(GROUP_READS);
        let mut checks: Vec<BoxFuture<'_, ()>> = Vec::new();
        for group in &groups {
            checks.push(Box::pin(self.check_group(group, changed.is_some(), &reads)));
        }
        join_all(checks).await;
        self.send_held().await;
        Ok(())
    }

    /// The pull requests of a `thread.pull-request-synced` event whose watch was never read.
    fn unread_watches(&self, event: &Value) -> Vec<String> {
        let mut unread = Vec::new();
        if event["type"] != "thread.pull-request-synced" {
            return unread;
        }
        let thread_id = text(event, "threadId").unwrap_or_default();
        let state = self.state();
        for link in visible_thread_pull_requests(list(&event["payload"], "pullRequests")) {
            let watch = &link["watch"];
            let pull_request = link_key_of(&*self.services.source_control, &link);
            if watch.is_object()
                && !unread.contains(&pull_request)
                && !state
                    .lives
                    .contains_key(&life_key_of(thread_id, &pull_request, watch))
            {
                unread.push(pull_request);
            }
        }
        unread
    }

    /// Reading a thread's watches as its agent's merge or close ends lets them end at once.
    fn note_agent_command(
        self: &Arc<Self>,
        event: &Value,
        finished: &mut HashSet<String>,
        fibers: &ScopeRef,
    ) {
        let thread_id = text(event, "threadId").unwrap_or_default();
        let payload = &event["payload"];
        let status = text(payload, "status").unwrap_or_default();
        if event["type"] == "run.updated" {
            // A run can stop before its command reports that it ended.
            if is_terminal_run_status(status) {
                let mut state = self.state();
                if let Some(commands) = state.agent_ends.get_mut(thread_id) {
                    commands.retain(|id, _| finished.contains(id));
                    if commands.is_empty() {
                        state.agent_ends.remove(thread_id);
                    }
                }
            }
            return;
        }
        let item_id = text(payload, "id").unwrap_or_default();
        let input = text(payload, "input").unwrap_or_default();
        let source_control = &self.services.source_control;
        if event["type"] != "turn-item.updated"
            || payload["type"] != "command_execution"
            || finished.contains(item_id)
            || !source_control.is_change_request_close_command(input)
        {
            return;
        }
        let closed = source_control.change_requests_closed_by(input);
        self.state()
            .agent_ends
            .entry(thread_id.to_owned())
            .or_default()
            .insert(item_id.to_owned(), closed);
        if is_orchestration_v2_work_active(status) {
            return;
        }
        finished.insert(item_id.to_owned());
        // Some providers report a command that failed as completed.
        let has_failed = status != "completed"
            || command_indicates_failure(
                payload["exitCode"].as_i64(),
                payload["outputIndicatesFailure"].as_bool(),
                text(payload, "output"),
            );
        if has_failed {
            self.state().forget_command(thread_id, item_id);
        }
        let reactor = Arc::clone(self);
        let (thread_id, item_id) = (thread_id.to_owned(), item_id.to_owned());
        fibers.fork(async move {
            let read = reactor.read_thread_watches(&thread_id);
            let message = "pull request watch read after a merge failed";
            log_skipped(message, Some(&thread_id), read).await;
            reactor.state().forget_command(&thread_id, &item_id);
        });
    }

    /// A full read, since an unchanged fingerprint or snapshot would otherwise skip the detail.
    async fn read_thread_watches(&self, thread_id: &str) -> Result<(), Failure> {
        let projections = &self.services.projections;
        let threads = projections
            .get_threads_with_pull_requests(Some(thread_id), false)
            .await?;
        for thread in &threads {
            let project_id = text(thread, "projectId").unwrap_or_default();
            for link in visible_thread_pull_requests(list(thread, "pullRequests")) {
                if !link["watch"].is_object() {
                    continue;
                }
                let pull_request = link_key_of(&*self.services.source_control, &link);
                {
                    // After any pass in flight, which could record a read from before the merge.
                    let _pass = self.passes.lock().await;
                    let key = format!("{project_id} {pull_request}");
                    self.state().last_reads.remove(&key);
                }
                self.read_on_change(&pull_request).await;
            }
        }
        Ok(())
    }
}
