//! `makeHarness` of `PullRequestSyncReactor.test.ts`: the services of the reactor as the cases need
//! them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, stream};
use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::orchestrator::helpers::{list, spread};
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::test_fixture::clock::{Latch, Queue, TestClock};
use crate::pull_request_sync_reactor::test_hosts::TestHosts;
use crate::pull_request_sync_reactor::{
    BackgroundOrchestrator, PullRequestProjections, PullRequestSummaries, PullRequestSyncReactor,
    PullRequestSyncServices, SummaryOptions, SyncGit, SyncPullRequests,
};

pub(super) const NOW: &str = "2026-08-28T12:00:00.000Z";
pub(super) const PROJECT_ID: &str = "sync-project";
pub(super) const MINUTE_MS: i64 = 60 * 1_000;

pub(super) fn now_ms() -> i64 {
    date_parse(NOW).unwrap()
}

/// `makeThread`, with what `getThreadsWithPullRequests` reads of it.
pub(super) fn make_thread(id: &str, links: Vec<Value>) -> Value {
    json!({
        "id": id,
        "projectId": PROJECT_ID,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
        "settledOverride": null,
        "settledAt": null,
        "pullRequests": links,
    })
}

pub(super) fn in_project(project_id: &str, thread: &Value) -> Value {
    spread(thread, json!({ "projectId": project_id }))
}

pub(super) fn settled(thread: &Value) -> Value {
    let settled = json!({ "settledOverride": "settled", "settledAt": "2026-08-21T00:00:00.000Z" });
    spread(thread, settled)
}

/// `makeLink(number)`.
pub(super) fn make_link(number: u64) -> Value {
    json!({
        "host": "github.com",
        "repository": "owner/repository",
        "number": number,
        "url": format!("https://github.com/owner/repository/pull/{number}"),
        "source": "manual",
        "linkedAt": "2026-08-10T00:00:00.000Z",
        "snapshot": null,
        "stack": null,
    })
}

/// `makeLink(number, snapshot)`.
pub(super) fn synced_link(number: u64, snapshot: Value) -> Value {
    let defaults = json!({
        "state": "open",
        "title": "Pull request",
        "headBranch": "feature",
        "baseBranch": "main",
        "isDraft": false,
        "updatedAt": "2026-08-27T00:00:00.000Z",
        "syncedAt": "2026-08-27T00:00:00.000Z",
    });
    let snapshot = spread(&defaults, snapshot);
    spread(&make_link(number), json!({ "snapshot": snapshot }))
}

pub(super) fn make_summary(reference: &Value, overrides: Value) -> Value {
    let (repository, number) = (
        reference["repository"].as_str().unwrap(),
        &reference["number"],
    );
    let summary = json!({
        "provider": "github",
        "projectId": reference["projectId"],
        "repository": repository,
        "number": number,
        "title": "Pull request",
        "url": format!("https://github.com/{repository}/pull/{number}"),
        "state": "open",
        "headBranch": "feature",
        "baseBranch": "main",
        "updatedAt": "2026-08-27T00:00:00.000Z",
    });
    spread(&summary, overrides)
}

/// `makeSummary` of a pull request that is `state`, merged at `NOW` if it is merged.
pub(super) fn summary_in(reference: &Value, state: &str) -> Value {
    let overrides = if state == "merged" {
        json!({ "state": state, "mergedAt": NOW })
    } else {
        json!({ "state": state })
    };
    make_summary(reference, overrides)
}

/// A `PullRequestOperationError`.
pub(super) fn operation_error(operation: &str, detail: &str) -> Value {
    json!({
        "_tag": "PullRequestOperationError",
        "operation": operation,
        "detail": detail,
        "message": detail,
    })
}

/// `missingSummary`.
pub(super) fn missing_summary() -> Value {
    let error = operation_error("summary", "Pull request not found");
    spread(&error, json!({ "reason": "not-found" }))
}

pub(super) fn stack_layer(number: u64) -> Value {
    json!({ "number": number, "headBranch": format!("layer-{number}"), "state": "open" })
}

/// A `ThreadPullRequestKey` of `owner/repository`.
pub(super) fn key(number: u64) -> Value {
    json!({ "host": "github.com", "repository": "owner/repository", "number": number })
}

pub(super) fn run_updated(thread_id: &str, status: &str) -> Value {
    json!({
        "type": "run.updated",
        "id": format!("event:{thread_id}:{status}"),
        "threadId": thread_id,
        "runId": format!("run:{thread_id}:1"),
        "occurredAt": NOW,
        "payload": { "id": format!("run:{thread_id}:1"), "threadId": thread_id, "status": status },
    })
}

/// `commandRan(threadId, input, undefined, name)`.
pub(super) fn command_ran(thread_id: &str, input: &str, name: &str) -> Value {
    json!({
        "type": "turn-item.updated",
        "id": format!("event:{thread_id}:{name}"),
        "threadId": thread_id,
        "runId": format!("run:{thread_id}:1"),
        "occurredAt": NOW,
        "payload": {
            "id": format!("item:{thread_id}:{name}"),
            "threadId": thread_id,
            "status": "completed",
            "type": "command_execution",
            "input": input,
        },
    })
}

/// `commandRan(threadId, input, output)`.
pub(super) fn command_printed(thread_id: &str, input: &str, output: &str) -> Value {
    let mut event = command_ran(thread_id, input, "command");
    event["payload"]["output"] = json!(output);
    event
}

/// The `field` of each of `values`.
pub(super) fn each(values: &[Value], field: &str) -> Vec<Value> {
    values.iter().map(|value| value[field].clone()).collect()
}

/// The `number` of each of `values`, sorted.
pub(super) fn sorted_numbers(values: &[Value]) -> Vec<u64> {
    let numbers = values.iter().map(|value| value["number"].as_u64().unwrap());
    let mut numbers: Vec<u64> = numbers.collect();
    numbers.sort_unstable();
    numbers
}

pub(super) fn without_command_id(command: &Value) -> Value {
    let mut command = command.clone();
    command.as_object_mut().unwrap().shift_remove("commandId");
    command
}

pub(super) type SummaryHook =
    Arc<dyn Fn(Value) -> BoxFuture<'static, Result<Value, Value>> + Send + Sync>;
pub(super) type StackHook = Arc<dyn Fn(&Value) -> Result<Option<Value>, Value> + Send + Sync>;
pub(super) type ValueHook = Arc<dyn Fn(&Value) + Send + Sync>;

/// A `summary` that answers at once.
pub(super) fn answers(
    answer: impl Fn(&Value) -> Result<Value, Value> + Send + Sync + 'static,
) -> Option<SummaryHook> {
    Some(Arc::new(move |reference: Value| {
        std::future::ready(answer(&reference)).boxed()
    }))
}

/// `HarnessOptions`.
#[derive(Default)]
pub(super) struct Options {
    pub(super) clock: Arc<TestClock>,
    pub(super) threads: Vec<Value>,
    pub(super) invalidate: Option<ValueHook>,
    pub(super) batches_reads: Option<fn(&Value) -> bool>,
    pub(super) summary: Option<SummaryHook>,
    pub(super) stack: Option<StackHook>,
    pub(super) on_sync: Option<ValueHook>,
}

pub(super) fn with(threads: Vec<Value>) -> Options {
    Options {
        threads,
        ..Options::default()
    }
}

/// A `Queue` whose one stream also gets what was offered before it.
struct Offered(
    UnboundedSender<Value>,
    Mutex<Option<UnboundedReceiver<Value>>>,
);

impl Offered {
    fn new() -> Self {
        let (sender, receiver) = unbounded_channel();
        Self(sender, Mutex::new(Some(receiver)))
    }

    fn stream(&self) -> BoxStream<'static, Value> {
        let receiver = self.1.lock().unwrap().take().unwrap();
        stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        })
        .boxed()
    }
}

/// Every service the reactor takes, and what it was asked.
pub(super) struct World {
    options: Options,
    pub(super) activation: Latch,
    pub(super) threads: Mutex<Vec<Value>>,
    pub(super) snapshot_reads: Queue<()>,
    pub(super) sync_commands: Mutex<Vec<Value>>,
    pub(super) link_commands: Mutex<Vec<Value>>,
    pub(super) reopen_commands: Queue<Value>,
    pub(super) summary_calls: Mutex<Vec<Value>>,
    pub(super) stack_calls: Mutex<Vec<Value>>,
    pub(super) invalidated: Mutex<Vec<Value>>,
    domain_events: Offered,
    state_changes: Offered,
}

impl World {
    pub(super) fn synced(&self) -> Vec<Value> {
        self.sync_commands.lock().unwrap().clone()
    }

    pub(super) fn linked(&self) -> Vec<Value> {
        self.link_commands.lock().unwrap().clone()
    }

    pub(super) fn summaries(&self) -> Vec<Value> {
        self.summary_calls.lock().unwrap().clone()
    }

    pub(super) fn stacks(&self) -> Vec<Value> {
        self.stack_calls.lock().unwrap().clone()
    }

    /// How often the summary of `number` was read.
    pub(super) fn reads_of(&self, number: u64) -> usize {
        let calls = self.summaries();
        calls.iter().filter(|call| call["number"] == number).count()
    }

    pub(super) fn invalidated_numbers(&self) -> Vec<Value> {
        each(&self.invalidated.lock().unwrap(), "number")
    }

    pub(super) fn set_threads(&self, threads: Vec<Value>) {
        *self.threads.lock().unwrap() = threads;
    }

    pub(super) fn publish(&self, event: Value) {
        self.domain_events.0.send(event).unwrap();
    }

    pub(super) fn change_state(&self, key: Value) {
        self.state_changes.0.send(key).unwrap();
    }

    /// `applyRecordedSyncs`.
    pub(super) fn apply_recorded_syncs(&self) {
        let commands = self.synced();
        let mut threads = self.threads.lock().unwrap();
        for thread in threads.iter_mut() {
            let thread_id = thread["id"].clone();
            for link in thread["pullRequests"].as_array_mut().unwrap() {
                let command = commands.iter().rfind(|command| {
                    command["threadId"] == thread_id && command["number"] == link["number"]
                });
                if let Some(command) = command {
                    link["snapshot"] = command["snapshot"].clone();
                    link["stack"] = command["stack"].clone();
                }
            }
        }
    }

    /// `linkPullRequest83`.
    pub(super) fn link_pull_request_83(&self) {
        for thread in self.threads.lock().unwrap().iter_mut() {
            let links = thread["pullRequests"].as_array_mut().unwrap();
            links.push(make_link(83));
        }
    }

    /// `storedStackLayers`.
    pub(super) fn stored_stack_layers(&self) -> Vec<(u64, Vec<u64>)> {
        let threads = self.threads.lock().unwrap();
        let links = list(&threads[0], "pullRequests").iter();
        links
            .map(|link| {
                let layers = list(&link["stack"], "layers").iter();
                let numbers = layers.map(|layer| layer["number"].as_u64().unwrap());
                (link["number"].as_u64().unwrap(), numbers.collect())
            })
            .collect()
    }
}

impl BackgroundOrchestrator for World {
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            match command["type"].as_str().unwrap() {
                "thread.pull-request-link.sync" => {
                    self.sync_commands.lock().unwrap().push(command.clone());
                    if let Some(on_sync) = &self.options.on_sync {
                        on_sync(&command);
                    }
                }
                "thread.pull-request.link" => self.link_commands.lock().unwrap().push(command),
                "thread.pull-request-watch.checks-reopen" => self.reopen_commands.offer(command),
                other => panic!("Unexpected command: {other}"),
            }
            Ok(())
        })
    }

    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, BoxError>> {
        self.domain_events.stream().map(Ok).boxed()
    }
}

impl PullRequestProjections for World {
    fn get_threads_with_pull_requests<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        include_archived: bool,
    ) -> BoxFuture<'a, Result<Vec<Value>, BoxError>> {
        assert!(!include_archived);
        self.snapshot_reads.offer(());
        let threads = self.threads.lock().unwrap();
        let threads = threads.iter().filter(|thread| {
            thread_id.is_none_or(|id| thread["id"] == id)
                && !list(thread, "pullRequests").is_empty()
        });
        std::future::ready(Ok(threads.cloned().collect())).boxed()
    }
}

impl PullRequestSummaries for World {
    fn summary(
        &self,
        reference: Value,
        options: SummaryOptions,
    ) -> BoxFuture<'_, Result<Value, Value>> {
        assert!(!options.recover_transient_failure);
        assert!(!options.bypass_cache);
        self.summary_calls.lock().unwrap().push(reference.clone());
        match &self.options.summary {
            Some(summary) => summary(reference),
            None => std::future::ready(Ok(make_summary(&reference, json!({})))).boxed(),
        }
    }
}

impl SyncPullRequests for World {
    fn stack(&self, reference: Value) -> BoxFuture<'_, Result<Option<Value>, Value>> {
        let stack = self.options.stack.as_ref();
        let answer = stack.map_or(Ok(None), |stack| stack(&reference));
        self.stack_calls.lock().unwrap().push(reference);
        std::future::ready(answer).boxed()
    }

    fn invalidate(&self, reference: Value) -> BoxFuture<'_, ()> {
        if let Some(invalidate) = &self.options.invalidate {
            invalidate(&reference);
        }
        self.invalidated.lock().unwrap().push(reference);
        std::future::ready(()).boxed()
    }

    fn batches_reads(&self, reference: Value) -> BoxFuture<'_, bool> {
        let batches = self.options.batches_reads;
        std::future::ready(batches.is_none_or(|batches| batches(&reference))).boxed()
    }

    fn with_shared_project_reads<'a>(&'a self, sweep: BoxFuture<'a, ()>) -> BoxFuture<'a, ()> {
        sweep
    }

    fn subscribe_state_changes(&self) -> BoxStream<'static, Value> {
        self.state_changes.stream()
    }
}

impl SyncGit for World {
    fn subscribe_pull_request_state_changes(&self) -> BoxStream<'static, Value> {
        stream::empty().boxed()
    }
}

/// The reactor and its world.
pub(super) struct Harness {
    pub(super) world: Arc<World>,
    pub(super) clock: Arc<TestClock>,
    pub(super) reactor: PullRequestSyncReactor,
}

impl Harness {
    /// `makeHarness`, at `NOW`.
    pub(super) async fn new(options: Options) -> Self {
        let clock = Arc::clone(&options.clock);
        clock.adjust(now_ms()).await;
        let world = Arc::new(World {
            activation: Latch::default(),
            threads: Mutex::new(options.threads.clone()),
            snapshot_reads: Queue::default(),
            sync_commands: Mutex::default(),
            link_commands: Mutex::default(),
            reopen_commands: Queue::default(),
            summary_calls: Mutex::default(),
            stack_calls: Mutex::default(),
            invalidated: Mutex::default(),
            domain_events: Offered::new(),
            state_changes: Offered::new(),
            options,
        });
        let activation = world.activation.clone();
        let reactor = PullRequestSyncReactor::new(PullRequestSyncServices {
            orchestrator: world.clone(),
            projections: world.clone(),
            pull_requests: world.clone(),
            git: world.clone(),
            source_control: Arc::new(TestHosts),
            random_uuid: Arc::new(|| "01010101-0101-4101-8101-010101010101".to_owned()),
            clock: clock.clone(),
            activation: Some(Arc::new(move || activation.wait().boxed())),
        });
        Self {
            world,
            clock,
            reactor: reactor.unwrap(),
        }
    }

    /// `makeHarness`, then `startAndSweep`.
    pub(super) async fn started(options: Options) -> Self {
        let harness = Self::new(options).await;
        harness.reactor.start();
        harness.world.activation.open();
        harness.next_sweep().await;
        harness
    }

    /// Takes the next read of the threads and waits for the sweeps.
    pub(super) async fn next_sweep(&self) {
        self.world.snapshot_reads.take().await;
        self.reactor.drain().await;
    }

    /// `sweepFor`.
    pub(super) async fn sweep_for(&self, minutes: usize) {
        for _ in 0..minutes {
            self.clock.adjust(MINUTE_MS).await;
            self.next_sweep().await;
        }
    }

    /// `sweepAgain`.
    pub(super) async fn sweep_again(&self) {
        self.sweep_for(1).await;
    }

    /// `reactor.requestSync(link)`, and its sweep.
    pub(super) async fn request(&self, link: &Value) {
        self.reactor.request_sync(link);
        self.next_sweep().await;
    }

    /// Waits for what an event made the reactor read, and for the sweep it then asked for.
    pub(super) async fn next_reaction(&self) {
        self.world.snapshot_reads.take().await;
        self.next_sweep().await;
    }

    /// `linksFrom`: the link commands that `events` dispatch, read once the reactor has handled them
    /// all. The world has the thread of [`merging_threads`].
    pub(super) async fn links_from(&self, events: Vec<Value>) -> Vec<Value> {
        self.world.link_commands.lock().unwrap().clear();
        for event in events {
            self.world.publish(event);
        }
        self.world
            .publish(command_ran("merging", "gh pr merge 7", "merge"));
        self.next_reaction().await;
        self.world.linked()
    }
}

/// `mergingSnapshot`: a thread with an open pull request whose merge command marks the end of earlier
/// events.
pub(super) fn merging_threads() -> Vec<Value> {
    vec![make_thread("merging", vec![synced_link(7, json!({}))])]
}

/// `makeGrowingStack`: stack 80 starts as #18 and #20, and `grow` pushes #83 on top. `cached_read`
/// behaves like `PullRequestReadCache`: a read is kept for 60 s, and invalidating the reference
/// drops it.
#[derive(Default)]
pub(super) struct GrowingStack {
    has_grown: Mutex<bool>,
    entries: Mutex<HashMap<u64, (Value, i64)>>,
}

impl GrowingStack {
    pub(super) fn grow(&self) {
        *self.has_grown.lock().unwrap() = true;
    }

    pub(super) fn read(&self) -> Value {
        let numbers: &[u64] = if *self.has_grown.lock().unwrap() {
            &[18, 20, 83]
        } else {
            &[18, 20]
        };
        stack_of("stack-80", 80, numbers)
    }

    pub(super) fn invalidate(&self, reference: &Value) {
        let number = reference["number"].as_u64().unwrap();
        self.entries.lock().unwrap().remove(&number);
    }

    pub(super) fn cached_read(&self, reference: &Value, now_ms: i64) -> Value {
        let number = reference["number"].as_u64().unwrap();
        let mut entries = self.entries.lock().unwrap();
        match entries.get(&number) {
            Some((stack, expires_at)) if *expires_at > now_ms => stack.clone(),
            _ => {
                let stack = self.read();
                entries.insert(number, (stack.clone(), now_ms + MINUTE_MS));
                stack
            }
        }
    }
}

/// A `PullRequestStack` of open layers.
pub(super) fn stack_of(id: &str, number: u64, layers: &[u64]) -> Value {
    json!({
        "id": id,
        "number": number,
        "url": format!("https://github.com/owner/repository/stack/{number}"),
        "base": "main",
        "layers": layers.iter().map(|number| stack_layer(*number)).collect::<Vec<Value>>(),
    })
}
