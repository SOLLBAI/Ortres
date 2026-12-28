//! A thread that watches pull requests, and the host that the cases answer for.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::world::{PROJECT, World, WorldOptions, create, on};
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::test_fixture::clock::{Latch, Queue};
use crate::pull_request_sync_reactor::test_hosts::{CLOSE_COMMANDS, TestHosts};
use crate::pull_request_sync_reactor::{BackgroundOrchestrator, PullRequestProjections};
use crate::pull_request_watch_reactor::{
    ClosedChangeRequests, PullRequestWatchReactor, PullRequestWatchServices, WatchFingerprint,
    WatchPullRequests, WatchSourceControl,
};

pub(super) const MINUTE_MS: i64 = 60_000;
pub(super) const THREAD: &str = "a";

/// The number after the command, which is all that the cases write. ortresd has the real rules.
impl WatchSourceControl for TestHosts {
    fn change_requests_closed_by(&self, command: &str) -> ClosedChangeRequests {
        let mut commands = CLOSE_COMMANDS
            .iter()
            .filter_map(|close| regex::Regex::new(close).unwrap().find(command));
        let arguments = commands.next().map(|found| &command[found.end()..]);
        let mut words = arguments.unwrap_or_default().split_whitespace();
        match words.find_map(|word| word.parse().ok()) {
            Some(number) => ClosedChangeRequests::Named([number].into()),
            None => ClosedChangeRequests::Any,
        }
    }
}

/// Called without the lock, so that an answer may panic as a defect of the host.
type Answer<T> = Mutex<Arc<dyn Fn(&Value) -> Result<T, Value> + Send + Sync>>;

fn answer_of<T>(answer: &Answer<T>, input: &Value) -> Result<T, Value> {
    let answer = Arc::clone(&*answer.lock().unwrap());
    answer(input)
}

fn always<T: Clone + Send + Sync + 'static>(answer: T) -> Answer<T> {
    Mutex::new(Arc::new(move |_| Ok(answer.clone())))
}

/// `Layer.mock(PullRequestService)`: a pull request that is open with a failed check, no remarks and
/// no fingerprint, until a case answers otherwise.
pub(super) struct Host {
    fingerprint: Answer<Option<WatchFingerprint>>,
    detail: Answer<Value>,
    activity: Answer<Value>,
    thread_comments: Answer<Value>,
    /// The references whose detail was asked for.
    pub(super) detail_reads: Mutex<Vec<Value>>,
    /// Holds back the details that were asked for while it is set.
    pub(super) gate: Mutex<Option<Latch>>,
    /// Something listens to the changes.
    pub(super) following: Latch,
    pub(super) changes: Queue<()>,
}

impl Host {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            fingerprint: always(None),
            detail: Mutex::new(Arc::new(|reference| Ok(detail(reference, json!({}))))),
            activity: always(activity(&[])),
            thread_comments: always(json!({ "comments": [], "nextCursor": null })),
            detail_reads: Mutex::default(),
            gate: Mutex::default(),
            following: Latch::default(),
            changes: Queue::default(),
        })
    }

    pub(super) fn answer_fingerprint(
        &self,
        answer: impl Fn(&Value) -> Result<Option<WatchFingerprint>, Value> + Send + Sync + 'static,
    ) {
        *self.fingerprint.lock().unwrap() = Arc::new(answer);
    }

    pub(super) fn answer_detail(
        &self,
        answer: impl Fn(&Value) -> Result<Value, Value> + Send + Sync + 'static,
    ) {
        *self.detail.lock().unwrap() = Arc::new(answer);
    }

    /// Every detail is the default one with these `changes`.
    pub(super) fn set_detail(&self, changes: Value) {
        self.answer_detail(move |reference| Ok(detail(reference, changes.clone())));
    }

    pub(super) fn answer_activity(
        &self,
        answer: impl Fn(&Value) -> Result<Value, Value> + Send + Sync + 'static,
    ) {
        *self.activity.lock().unwrap() = Arc::new(answer);
    }

    pub(super) fn answer_thread_comments(
        &self,
        answer: impl Fn(&Value) -> Result<Value, Value> + Send + Sync + 'static,
    ) {
        *self.thread_comments.lock().unwrap() = Arc::new(answer);
    }

    pub(super) fn reads(&self) -> usize {
        self.detail_reads.lock().unwrap().len()
    }

    pub(super) async fn has_read(&self, count: usize) {
        until(|| self.reads() >= count).await;
    }
}

impl WatchPullRequests for Host {
    fn watch_fingerprint(
        &self,
        reference: Value,
    ) -> BoxFuture<'_, Result<Option<WatchFingerprint>, Value>> {
        Box::pin(async move { answer_of(&self.fingerprint, &reference) })
    }

    fn invalidate(&self, _reference: Value, _notify_readers: bool) -> BoxFuture<'_, ()> {
        std::future::ready(()).boxed()
    }

    fn fresh_detail(&self, reference: Value) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async move {
            // The activity, which is asked for with it, answers first.
            tokio::task::yield_now().await;
            let answer = answer_of(&self.detail, &reference);
            let gate = self.gate.lock().unwrap().clone();
            self.detail_reads.lock().unwrap().push(reference);
            if let Some(gate) = gate {
                gate.wait().await;
            }
            answer
        })
    }

    fn activity(&self, reference: Value) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async move { answer_of(&self.activity, &reference) })
    }

    fn thread_comments(&self, input: Value) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async move { answer_of(&self.thread_comments, &input) })
    }

    fn changes(&self, _reference: Value) -> BoxStream<'static, ()> {
        self.following.open();
        let changes = self.changes.clone();
        stream::unfold(changes, |changes| async move {
            changes.next().await;
            Some(((), changes))
        })
        .boxed()
    }
}

/// `watchedPullRequestDetail`, as far as the reactor reads it.
pub(super) fn detail(reference: &Value, changes: Value) -> Value {
    let detail = json!({
        "capabilities": { "checksAlwaysReport": true },
        "projectId": reference["projectId"],
        "repository": reference["repository"],
        "number": reference["number"],
        "author": { "login": "agent-user", "name": null, "avatarUrl": null },
        "state": "open",
        "mergeability": "mergeable",
        "headSha": "abc1234def",
        "baseBranch": "main",
        "checks": [check("lint", "failure")],
        "viewer": "agent-user",
    });
    spread(&detail, changes)
}

pub(super) fn check(name: &str, status: &str) -> Value {
    json!({ "name": name, "status": status, "description": null, "url": null })
}

pub(super) fn required(name: &str, status: &str) -> Value {
    spread(&check(name, status), json!({ "required": true }))
}

pub(super) fn activity(comments: &[Value]) -> Value {
    json!({
        "comments": comments,
        "commentCount": comments.len(),
        "commentsTruncated": false,
        "reviewThreads": [],
        "commits": [],
    })
}

/// A `PullRequestOperationError` with the `reason` that the host gave.
pub(super) fn operation_error(reason: &str) -> Value {
    json!({
        "_tag": "PullRequestOperationError",
        "message": "host unreadable",
        "cause": { "_tag": "PullRequestProviderError", "reason": reason },
    })
}

pub(super) fn fingerprint(status: &str, remarks: &str) -> WatchFingerprint {
    WatchFingerprint {
        status: status.to_owned(),
        remarks: remarks.to_owned(),
        covers_detail: false,
    }
}

/// Lets every task run until `is_done`.
pub(super) async fn until(is_done: impl Fn() -> bool) {
    for _ in 0..100_000 {
        if is_done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("it waits for something that never comes");
}

/// A world with a [`THREAD`], whose clock starts at the epoch as Node's `TestClock` does.
pub(super) async fn world() -> World {
    let world = World::with(WorldOptions {
        change_request_hosts: Arc::new(TestHosts),
        ..WorldOptions::default()
    });
    let world = world.await;
    world.clock.set(0);
    world.dispatch(&create(THREAD, json!({}))).await.unwrap();
    world
}

/// [`world`], whose thread watches these pull requests for its agent.
pub(super) async fn watching(numbers: &[u64]) -> World {
    let world = world().await;
    for number in numbers {
        watch(&world, THREAD, *number, true).await;
    }
    world
}

fn next_id() -> u64 {
    static IDS: AtomicU64 = AtomicU64::new(0);
    IDS.fetch_add(1, Ordering::SeqCst)
}

pub(super) fn url(number: u64) -> String {
    format!("https://github.com/pingdotgg/t3code/pull/{number}")
}

/// A command about one pull request.
pub(super) fn about(thread_id: &str, number: u64, command_type: &str, fields: Value) -> Value {
    let key = json!({
        "commandId": format!("{command_type}:{}", next_id()),
        "host": "github.com",
        "repository": "pingdotgg/t3code",
        "number": number,
    });
    on(thread_id, command_type, spread(&key, fields))
}

/// `thread.pull-request.watch` of an agent.
pub(super) async fn watch(world: &World, thread_id: &str, number: u64, watching: bool) {
    let link = json!({ "url": url(number), "source": "agent" });
    let fields = json!({ "watching": watching, "link": link });
    let command = about(thread_id, number, "thread.pull-request.watch", fields);
    world.dispatch(&command).await.unwrap();
}

/// `thread.pull-request-link.sync` with a snapshot that has these `changes`.
pub(super) async fn sync_link(world: &World, thread_id: &str, number: u64, changes: Value) {
    let snapshot = json!({
        "state": "open",
        "title": "Watched pull request",
        "headBranch": "feature",
        "baseBranch": "main",
        "isDraft": false,
        "updatedAt": null,
        "syncedAt": "2026-10-02T12:30:00.000Z",
    });
    let fields = json!({ "snapshot": spread(&snapshot, changes), "stack": null });
    let command = about(thread_id, number, "thread.pull-request-link.sync", fields);
    world.dispatch(&command).await.unwrap();
}

/// The orchestrator with an event stream of the test's own.
pub(super) struct Engine {
    orchestrator: Arc<dyn BackgroundOrchestrator>,
    pub(super) events: broadcast::Sender<Value>,
}

impl Engine {
    pub(super) fn of(world: &World) -> Arc<Self> {
        Arc::new(Self {
            orchestrator: world.orchestrator.clone(),
            events: broadcast::Sender::new(16),
        })
    }
}

impl BackgroundOrchestrator for Engine {
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), BoxError>> {
        self.orchestrator.dispatch(command)
    }

    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, BoxError>> {
        stream::unfold(self.events.subscribe(), |mut events| async move {
            let event = events.recv().await.ok()?;
            Some((Ok(event), events))
        })
        .boxed()
    }
}

/// The store, counting the listings of every thread and of one.
pub(super) struct Listings {
    projections: Arc<dyn PullRequestProjections>,
    pub(super) of_all: AtomicU64,
    pub(super) of_one: AtomicU64,
}

impl Listings {
    pub(super) fn of(world: &World) -> Arc<Self> {
        Arc::new(Self {
            projections: Arc::new(world.sql.clone()),
            of_all: AtomicU64::default(),
            of_one: AtomicU64::default(),
        })
    }
}

impl PullRequestProjections for Listings {
    fn get_threads_with_pull_requests<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        include_archived: bool,
    ) -> BoxFuture<'a, Result<Vec<Value>, BoxError>> {
        Box::pin(async move {
            let projections = &self.projections;
            let threads = projections
                .get_threads_with_pull_requests(thread_id, include_archived)
                .await;
            let count = match thread_id {
                None => &self.of_all,
                Some(_) => &self.of_one,
            };
            count.fetch_add(1, Ordering::SeqCst);
            threads
        })
    }
}

pub(super) fn services(world: &World, host: &Arc<Host>) -> PullRequestWatchServices {
    PullRequestWatchServices {
        orchestrator: world.orchestrator.clone(),
        projections: Arc::new(world.sql.clone()),
        pull_requests: host.clone(),
        source_control: Arc::new(TestHosts),
        random_uuid: Arc::new(|| format!("uuid-{}", next_id())),
        clock: world.clock.clone(),
        activation: None,
    }
}

pub(super) fn reactor(world: &World, host: &Arc<Host>) -> PullRequestWatchReactor {
    PullRequestWatchReactor::new(services(world, host))
}

pub(super) async fn sweep(world: &World, reactor: &PullRequestWatchReactor) {
    reactor.sweep().await;
    world.settled().await;
}

pub(super) async fn sweep_after(world: &World, reactor: &PullRequestWatchReactor, minutes: i64) {
    world.advance(minutes * MINUTE_MS);
    sweep(world, reactor).await;
}

/// The messages with a notification, in order.
pub(super) async fn wakes_of(world: &World, thread_id: &str) -> Vec<Value> {
    let projection = world.projection(thread_id).await;
    let messages = list(&projection, "messages").iter();
    messages
        .filter(|message| message["notification"].is_object())
        .cloned()
        .collect()
}

pub(super) async fn wakes(world: &World) -> Vec<Value> {
    wakes_of(world, THREAD).await
}

pub(super) fn summary(wake: &Value) -> &str {
    text(&wake["notification"], "summary").unwrap()
}

pub(super) async fn summaries(world: &World) -> Vec<String> {
    let wakes = wakes(world).await;
    wakes.iter().map(|wake| summary(wake).to_owned()).collect()
}

/// The watch of the thread's only link, or null.
pub(super) async fn watch_of(world: &World, thread_id: &str) -> Value {
    let shell = world.shell(thread_id).await.unwrap();
    assert_eq!(shell["projectId"], PROJECT);
    shell["pullRequests"][0]["watch"].clone()
}

#[track_caller]
pub(super) fn assert_has(wake: &Value, part: &str) {
    let text = text(wake, "text").unwrap();
    assert!(text.contains(part), "{part:?} is not in {text:?}");
}
