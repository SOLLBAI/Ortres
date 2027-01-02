#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Weak};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc, watch};

use ortres_shared::date_time::date_time_make;
use ortres_store::active_shell_index::ShellIndexEntry;
use ortres_store::projection_apply::ProjectionWriter;
use ortres_store::shell_snapshot::get_agent_awareness_snapshot;

use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::config::{
    PUBLISH_AGENT_ACTIVITY_SECRET, RELAY_ENVIRONMENT_CREDENTIAL_SECRET, RELAY_ISSUER_SECRET,
    RELAY_URL_SECRET,
};
use crate::cloud::environment_keys;
use crate::forge::source_control_github::server_git_hub_rest::reqwest_http;
use crate::project::project_service::test_fixture::{NoHosts, database};

use super::*;

const THREAD_ID: &str = "relay-thread";
const SECOND_THREAD_ID: &str = "relay-thread-2";
const CHILD_THREAD_ID: &str = "relay-child-thread";
const PROJECT_ID: &str = "relay-project";
const NOW: &str = "2026-09-04T12:00:00.000Z";
const SECOND: u64 = 1_000;

fn now_ms(iso: &str) -> i64 {
    date_time_make(iso).unwrap()
}

fn with(mut base: Value, overrides: Value) -> Value {
    for (key, value) in overrides.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn shell(overrides: Value) -> Value {
    with(
        json!({
            "id": THREAD_ID,
            "projectId": PROJECT_ID,
            "title": "Thread",
            "modelSelection": { "instanceId": "codex", "model": "test-model" },
            "lineage": {
                "rootThreadId": THREAD_ID,
                "parentThreadId": null,
                "relationshipToParent": null
            },
            "creationSource": "web",
            "status": "running",
            "activityRunStatus": null,
            "pendingRuntimeRequest": null,
            "pendingBackgroundTasks": [],
            "latestRunCompletedAt": null,
            "updatedAt": NOW,
            "archivedAt": null,
            "settledOverride": null,
            "snoozedUntil": null,
            "snoozedAt": null,
        }),
        overrides,
    )
}

fn waiting_child(overrides: Value) -> Value {
    with(
        shell(json!({
            "id": CHILD_THREAD_ID,
            "title": "Child",
            "lineage": {
                "rootThreadId": THREAD_ID,
                "parentThreadId": THREAD_ID,
                "relationshipToParent": "subagent"
            },
            "creationSource": "mcp",
            "activityRunStatus": "running",
            "pendingRuntimeRequest": {
                "id": "child-request",
                "kind": "command",
                "createdAt": NOW
            },
        })),
        overrides,
    )
}

type Callback = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct ClockState {
    now: i64,
    next: u64,
    timers: Vec<(i64, u64, Callback)>,
    delays: Vec<u64>,
}

#[derive(Default)]
struct TestClock {
    state: Arc<Mutex<ClockState>>,
    set: watch::Sender<usize>,
}

struct Timer(Weak<Mutex<ClockState>>, u64);

impl Drop for Timer {
    fn drop(&mut self) {
        let Some(state) = self.0.upgrade() else {
            return;
        };
        let cancelled = {
            let mut state = state.lock().unwrap();
            let at = state.timers.iter().position(|timer| timer.1 == self.1);
            at.map(|at| state.timers.remove(at))
        };
        drop(cancelled);
    }
}

impl RelayClock for TestClock {
    fn now_ms(&self) -> i64 {
        self.state.lock().unwrap().now
    }

    fn set_timeout(&self, delay_ms: u64, callback: Box<dyn FnOnce() + Send>) -> Box<dyn Send> {
        let id = {
            let mut state = self.state.lock().unwrap();
            state.next += 1;
            let (at, id) = (state.now + delay_ms as i64, state.next);
            state.timers.push((at, id, callback));
            state.delays.push(delay_ms);
            id
        };
        self.set.send_modify(|set| *set += 1);
        Box::new(Timer(Arc::downgrade(&self.state), id))
    }
}

impl TestClock {
    fn set_time(&self, now: i64) {
        self.state.lock().unwrap().now = now;
    }

    /// Fires every timer due within `millis` in order, letting the worker finish after each one.
    async fn adjust(&self, millis: u64, relay: &AgentAwarenessRelay) {
        let end = self.now_ms() + millis as i64;
        loop {
            let due = {
                let mut state = self.state.lock().unwrap();
                let next = (state.timers.iter().enumerate())
                    .filter(|(_, timer)| timer.0 <= end)
                    .min_by_key(|(_, timer)| (timer.0, timer.1))
                    .map(|(at, _)| at);
                next.map(|at| {
                    let (at, _, callback) = state.timers.remove(at);
                    state.now = at;
                    callback
                })
            };
            let Some(callback) = due else {
                break;
            };
            callback();
            relay.drain().await;
        }
        self.set_time(end);
    }

    /// Resolves once `count` timers have ever been set, besides the heartbeat's.
    async fn set_timers(&self, count: usize) {
        let mut set = self.set.subscribe();
        let is_heartbeat = |delay: &&u64| **delay == RELAY_AGENT_ACTIVITY_HEARTBEAT_INTERVAL_MS;
        set.wait_for(|set| *set - self.delays().iter().filter(is_heartbeat).count() >= count)
            .await
            .unwrap();
    }

    fn delays(&self) -> Vec<u64> {
        self.state.lock().unwrap().delays.clone()
    }

    fn pending(&self) -> usize {
        self.state.lock().unwrap().timers.len()
    }
}

struct TestSecrets {
    store: ServerSecretStore,
    reads: AtomicUsize,
}

impl TestSecrets {
    fn set(&self, name: &str, value: &str) {
        self.store.set(name, value.as_bytes()).unwrap();
    }
}

impl AgentAwarenessRelaySecrets for TestSecrets {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        AgentAwarenessRelaySecrets::get(&self.store, name)
    }
}

type ReadShell = Box<dyn Fn(&str) -> Option<Value> + Send + Sync>;

struct TestThreads {
    read_shell: ReadShell,
    shell_reads: Mutex<Vec<String>>,
    catch_up_threads: Vec<Value>,
    activity_snapshot_reads: AtomicUsize,
    events: Mutex<Option<mpsc::UnboundedReceiver<Value>>>,
    pulls: mpsc::UnboundedSender<()>,
}

impl AgentAwarenessRelayThreads for TestThreads {
    fn get_agent_awareness_snapshot<'a>(
        &'a self,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, String>> {
        let threads = match thread_id {
            None => {
                self.activity_snapshot_reads.fetch_add(1, Ordering::SeqCst);
                self.catch_up_threads.clone()
            }
            Some(thread_id) => {
                self.shell_reads.lock().unwrap().push(thread_id.to_owned());
                (self.read_shell)(thread_id).into_iter().collect()
            }
        };
        std::future::ready(Ok(json!({ "snapshotSequence": 1, "threads": threads }))).boxed()
    }

    fn list_active_shell_index(&self) -> BoxFuture<'_, Result<Vec<ShellIndexEntry>, String>> {
        std::future::ready(Ok(Vec::new())).boxed()
    }

    /// Each pull is announced, so a case knows the event before it has been handled.
    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, String>> {
        let Some(events) = self.events.lock().unwrap().take() else {
            return futures::stream::empty().boxed();
        };
        let pulls = self.pulls.clone();
        futures::stream::unfold((events, pulls), |(mut events, pulls)| async move {
            let _ = pulls.send(());
            let event = events.recv().await?;
            Some((Ok(event), (events, pulls)))
        })
        .boxed()
    }
}

struct TestProjects;

impl TestProjects {
    fn project() -> RelayProject {
        RelayProject {
            id: PROJECT_ID.to_owned(),
            title: "Project".to_owned(),
        }
    }
}

impl AgentAwarenessRelayProjects for TestProjects {
    fn get_by_id<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelayProject>, String>> {
        std::future::ready(Ok(Some(Self::project()))).boxed()
    }

    fn snapshot(&self) -> BoxFuture<'_, Result<Vec<RelayProject>, String>> {
        std::future::ready(Ok(vec![Self::project()])).boxed()
    }
}

#[derive(Clone)]
struct Publication {
    url: String,
    authorization: String,
    body: String,
    state: Value,
}

impl Publication {
    fn phase(&self) -> Option<String> {
        self.state["phase"].as_str().map(str::to_owned)
    }
}

type Respond = Box<dyn Fn(usize) -> Result<RelayResponse, String> + Send + Sync>;

struct TestFetch {
    publications: Mutex<Vec<Publication>>,
    respond: Respond,
    /// When set, each request waits for a permit before it is answered.
    gate: Option<Arc<Semaphore>>,
    sent: watch::Sender<usize>,
    dropped: Arc<AtomicUsize>,
}

struct CountDrop(Arc<AtomicUsize>);

impl Drop for CountDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl RelayFetch for TestFetch {
    fn post(&self, request: RelayRequest) -> BoxFuture<'static, Result<RelayResponse, String>> {
        let attempt = {
            let mut publications = self.publications.lock().unwrap();
            let body: Value = serde_json::from_str(&request.body).unwrap();
            publications.push(Publication {
                url: request.url,
                authorization: request.authorization,
                state: body["state"].clone(),
                body: request.body,
            });
            publications.len()
        };
        self.sent.send_modify(|sent| *sent = attempt);
        let response = (self.respond)(attempt);
        let gate = self.gate.clone();
        let guard = CountDrop(Arc::clone(&self.dropped));
        async move {
            let _guard = guard;
            if let Some(gate) = gate {
                gate.acquire().await.unwrap().forget();
            }
            response
        }
        .boxed()
    }
}

fn answer(status: u16, body: &str) -> Result<RelayResponse, String> {
    Ok(RelayResponse {
        status,
        body: body.as_bytes().to_vec(),
    })
}

fn accepted() -> Result<RelayResponse, String> {
    answer(200, r#"{"ok":true,"deliveries":[]}"#)
}

struct Options {
    respond: Respond,
    linked: bool,
    read_shell: Option<ReadShell>,
    catch_up_threads: Vec<Value>,
    gate: Option<Arc<Semaphore>>,
    jtis: Vec<String>,
    /// The time the relay is made at, and its start.
    now: i64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            respond: Box::new(|_| accepted()),
            linked: true,
            read_shell: None,
            catch_up_threads: Vec::new(),
            gate: None,
            jtis: Vec::new(),
            now: 0,
        }
    }
}

struct World {
    relay: AgentAwarenessRelay,
    clock: Arc<TestClock>,
    secrets: Arc<TestSecrets>,
    current_shell: Arc<Mutex<Option<Value>>>,
    threads: Arc<TestThreads>,
    fetch: Arc<TestFetch>,
    events: mpsc::UnboundedSender<Value>,
    pulls: mpsc::UnboundedReceiver<()>,
}

fn world(options: Options) -> World {
    let store = ServerSecretStore::in_memory();
    let signing_key = Arc::new(environment_keys::layer(&store).unwrap());
    let secrets = Arc::new(TestSecrets {
        store,
        reads: AtomicUsize::new(0),
    });
    if options.linked {
        secrets.set(PUBLISH_AGENT_ACTIVITY_SECRET, "true");
        secrets.set(RELAY_URL_SECRET, "https://relay.example.test");
        secrets.set(RELAY_ISSUER_SECRET, "https://relay.example.test");
        secrets.set(RELAY_ENVIRONMENT_CREDENTIAL_SECRET, "credential-1");
    }
    let current_shell = Arc::new(Mutex::new(Some(shell(json!({})))));
    let (events, events_receiver) = mpsc::unbounded_channel();
    let (pulls_sender, pulls) = mpsc::unbounded_channel();
    let current = Arc::clone(&current_shell);
    let threads = Arc::new(TestThreads {
        read_shell: options
            .read_shell
            .unwrap_or_else(|| Box::new(move |_| current.lock().unwrap().clone())),
        shell_reads: Mutex::default(),
        catch_up_threads: options.catch_up_threads,
        activity_snapshot_reads: AtomicUsize::new(0),
        events: Mutex::new(Some(events_receiver)),
        pulls: pulls_sender,
    });
    let fetch = Arc::new(TestFetch {
        publications: Mutex::default(),
        respond: options.respond,
        gate: options.gate,
        sent: watch::Sender::new(0),
        dropped: Arc::default(),
    });
    let clock = Arc::new(TestClock::default());
    clock.set_time(options.now);
    let jtis = Mutex::new(options.jtis.into_iter());
    let relay = AgentAwarenessRelay::new(AgentAwarenessRelayOptions {
        secrets: secrets.clone(),
        environment_id: "relay-environment".to_owned(),
        threads: threads.clone(),
        projects: Arc::new(TestProjects),
        random_uuid_v4: Box::new(move || {
            (jtis.lock().unwrap().next()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
        }),
        signing_key,
        fetch: fetch.clone(),
        clock: clock.clone(),
        started_at: options.now,
    });
    World {
        relay,
        clock,
        secrets,
        current_shell,
        threads,
        fetch,
        events,
        pulls,
    }
}

impl World {
    fn set_shell(&self, shell: Value) {
        *self.current_shell.lock().unwrap() = Some(shell);
    }

    async fn publish(&self) {
        self.relay.publish_thread(THREAD_ID).await;
    }

    async fn adjust(&self, millis: u64) {
        self.clock.adjust(millis, &self.relay).await;
        self.relay.drain().await;
    }

    fn publications(&self) -> Vec<Publication> {
        self.fetch.publications.lock().unwrap().clone()
    }

    fn phases(&self) -> Vec<Option<String>> {
        self.publications().iter().map(Publication::phase).collect()
    }

    /// Resolves once the catch-up loop has begun to wait `count` times.
    async fn waits(&self, count: usize) {
        let mut waits = self.relay.catch_up_waits.subscribe();
        waits.wait_for(|waits| *waits >= count).await.unwrap();
    }

    /// `relay.start()` and `TestClock.adjust("1 second")`, up to the end of the first catch-up.
    async fn start_and_catch_up(&self) {
        self.relay.start(None).await;
        self.clock.set_timers(1).await;
        self.adjust(SECOND).await;
        self.waits(1).await;
    }

    /// Starts the relay and waits until it pulls its first event.
    async fn start_events(&mut self) {
        self.relay.start(None).await;
        self.pulls.recv().await.unwrap();
    }

    async fn deliver(&mut self, event: Value) {
        self.events.send(event).unwrap();
        self.pulls.recv().await.unwrap();
        self.relay.drain().await;
    }
}

fn phases(expected: &[Option<&str>]) -> Vec<Option<String>> {
    expected
        .iter()
        .map(|phase| phase.map(str::to_owned))
        .collect()
}

#[test]
fn publishes_active_work_and_only_terminal_runs_completed_after_startup() {
    let terminal = |id: &str, status: &str, completed_at: &str| {
        shell(json!({ "id": id, "status": status, "latestRunCompletedAt": completed_at }))
    };
    let ids = resolve_agent_awareness_relay_active_thread_ids(
        "relay-env",
        now_ms(NOW),
        &[TestProjects::project()],
        &[
            shell(json!({})),
            terminal("old-completed", "completed", "2026-09-04T11:59:00.000Z"),
            terminal("new-completed", "completed", "2026-09-04T12:00:01.000Z"),
            terminal("old-failed", "failed", "2026-09-04T11:59:00.000Z"),
            terminal("new-failed", "failed", "2026-09-04T12:00:01.000Z"),
            shell(json!({ "id": "idle", "status": "idle" })),
            shell(json!({ "id": "missing-project", "projectId": "missing" })),
        ],
    );
    assert_eq!(ids, [THREAD_ID, "new-completed", "new-failed"]);
}

type Shells = Arc<Mutex<std::collections::HashMap<String, Value>>>;

fn shells(initial: [Value; 2]) -> Shells {
    Arc::new(Mutex::new(
        initial
            .into_iter()
            .map(|shell| (shell["id"].as_str().unwrap().to_owned(), shell))
            .collect(),
    ))
}

fn set(shells: &Shells, shell: Value) {
    let id = shell["id"].as_str().unwrap().to_owned();
    shells.lock().unwrap().insert(id, shell);
}

fn reading(shells: &Shells) -> Options {
    let shells = Arc::clone(shells);
    Options {
        read_shell: Some(Box::new(move |id| shells.lock().unwrap().get(id).cloned())),
        ..Options::default()
    }
}

#[tokio::test]
async fn publishes_the_parent_as_needing_approval_while_its_subagent_waits() {
    let shells = shells([
        shell(json!({})),
        waiting_child(json!({ "pendingRuntimeRequest": null })),
    ]);
    let world = world(reading(&shells));
    world.publish().await;
    set(&shells, shell(json!({ "status": "completed" })));
    set(&shells, waiting_child(json!({})));
    world.relay.publish_thread(CHILD_THREAD_ID).await;
    let publications = world.publications();
    assert_eq!(publications.len(), 2);
    assert!(
        publications[1]
            .url
            .contains(&format!("/threads/{THREAD_ID}/"))
    );
    assert_eq!(
        publications[1].phase().as_deref(),
        Some("waiting_for_approval")
    );

    // A rename keeps the same request's alert time, so the phone doesn't re-alert.
    set(
        &shells,
        shell(json!({
            "status": "completed",
            "title": "Renamed thread",
            "updatedAt": "2026-09-04T12:01:00.000Z"
        })),
    );
    world.publish().await;
    let publications = world.publications();
    assert_eq!(publications.len(), 3);
    assert_eq!(publications[2].state["threadTitle"], "Renamed thread");
    assert_eq!(
        publications[2].state["updatedAt"],
        publications[1].state["updatedAt"]
    );

    set(
        &shells,
        waiting_child(json!({ "pendingRuntimeRequest": null })),
    );
    world.relay.publish_thread(CHILD_THREAD_ID).await;
    world.adjust(5 * SECOND).await;
    let publications = world.publications();
    assert_eq!(publications.len(), 4);
    assert_eq!(publications[3].phase().as_deref(), Some("completed"));
}

fn turn_item_event(item: Value) -> Value {
    json!({
        "id": format!("event:{}", item["id"].as_str().unwrap()),
        "type": "turn-item.updated",
        "threadId": item["threadId"],
        "runId": item["runId"],
        "occurredAt": NOW,
        "payload": item,
    })
}

fn child_card(kind: &str) -> Value {
    waiting_child(json!({
        "pendingRuntimeRequest": {
            "id": kind,
            "kind": "user_input",
            "createdAt": NOW,
            "blocking": true,
            "userOnly": true
        }
    }))
}

#[tokio::test]
async fn publishes_the_parent_as_needing_input_when_its_subagent_raises_a_secret_card() {
    let shells = shells([
        shell(json!({ "status": "completed" })),
        child_card("child-secret-card"),
    ]);
    let mut world = world(reading(&shells));
    world.start_events().await;
    // Recording a secret card emits only this event for the child.
    world
        .deliver(turn_item_event(json!({
            "id": "child-secret-card",
            "threadId": CHILD_THREAD_ID,
            "runId": "run:child-secret-card",
            "status": "waiting",
            "type": "secret_request",
        })))
        .await;
    let publications = world.publications();
    assert_eq!(publications.len(), 1);
    assert!(
        publications[0]
            .url
            .contains(&format!("/threads/{THREAD_ID}/"))
    );
    assert_eq!(
        publications[0].phase().as_deref(),
        Some("waiting_for_input")
    );
}

#[tokio::test]
async fn clears_the_parents_input_wait_when_the_user_steers_its_subagent_past_a_link_card() {
    let shells = shells([
        shell(json!({ "status": "completed" })),
        child_card("child-link-card"),
    ]);
    let mut world = world(reading(&shells));
    world.start_events().await;
    let item = |id: &str, status: &str, kind: &str| {
        turn_item_event(json!({
            "id": id,
            "threadId": CHILD_THREAD_ID,
            "runId": "run:child-link-card",
            "status": status,
            "type": kind,
        }))
    };
    world
        .deliver(item("child-link-card", "waiting", "link_request"))
        .await;
    assert_eq!(
        world.publications()[0].phase().as_deref(),
        Some("waiting_for_input")
    );

    // Steering a running child records only these events for it; the projection then stops
    // counting the link card as pending.
    set(
        &shells,
        waiting_child(json!({ "pendingRuntimeRequest": null })),
    );
    world
        .deliver(item("child-steer", "completed", "user_message"))
        .await;
    // The relay confirms a move into completed before publishing it.
    world.adjust(5 * SECOND).await;
    assert_eq!(world.publications().len(), 2);
    assert_eq!(
        world.publications()[1].phase().as_deref(),
        Some("completed")
    );
}

#[tokio::test]
async fn republishes_a_completed_parent_for_its_waiting_child_after_a_relink() {
    let parent = shell(json!({ "status": "completed" }));
    let child = waiting_child(json!({}));
    let shells = shells([parent.clone(), child.clone()]);
    let world = world(Options {
        catch_up_threads: vec![parent, child],
        ..reading(&shells)
    });
    world.start_and_catch_up().await;
    assert_eq!(world.phases(), phases(&[Some("waiting_for_approval")]));

    world
        .secrets
        .set(RELAY_ENVIRONMENT_CREDENTIAL_SECRET, "credential-2");
    world.relay.request_catch_up();
    world.waits(2).await;
    world.relay.drain().await;
    assert_eq!(
        world.phases(),
        phases(&[Some("waiting_for_approval"), Some("waiting_for_approval")])
    );
}

#[tokio::test]
async fn keeps_a_childs_alert_time_when_the_parents_own_request_comes_and_goes() {
    let shells = shells([shell(json!({})), waiting_child(json!({}))]);
    let world = world(reading(&shells));
    world.relay.publish_thread(CHILD_THREAD_ID).await;
    set(
        &shells,
        shell(json!({
            "updatedAt": "2026-09-04T12:01:00.000Z",
            "pendingRuntimeRequest": {
                "id": "parent-request",
                "kind": "command",
                "createdAt": "2026-09-04T12:01:00.000Z"
            }
        })),
    );
    world.publish().await;
    set(
        &shells,
        shell(json!({ "updatedAt": "2026-09-04T12:02:00.000Z" })),
    );
    world.publish().await;
    assert_eq!(world.phases(), phases(&[Some("waiting_for_approval"); 3]));
    let publications = world.publications();
    assert_eq!(
        publications[2].state["updatedAt"],
        publications[0].state["updatedAt"]
    );
}

#[tokio::test]
async fn coalesces_queued_updates_and_reruns_a_thread_dirtied_during_publishing() {
    let revision = Arc::new(AtomicUsize::new(1));
    let processed: Arc<Mutex<Vec<(String, usize)>>> = Arc::default();
    let (started, mut starts) = mpsc::unbounded_channel();
    let releases = Arc::new(Semaphore::new(0));
    let worker = {
        let (revision, processed, releases) =
            (revision.clone(), processed.clone(), releases.clone());
        make_agent_awareness_publish_worker(move |thread_id| {
            let index = {
                let mut processed = processed.lock().unwrap();
                processed.push((thread_id.clone(), revision.load(Ordering::SeqCst)));
                processed.len() - 1
            };
            let (started, releases) = (started.clone(), releases.clone());
            async move {
                if index == 0 || thread_id == THREAD_ID {
                    started.send(()).unwrap();
                    releases.acquire().await.unwrap().forget();
                }
            }
        })
    };
    worker.enqueue(THREAD_ID);
    starts.recv().await.unwrap();
    revision.store(2, Ordering::SeqCst);
    for _ in 0..100 {
        worker.enqueue(SECOND_THREAD_ID);
        worker.enqueue(THREAD_ID);
    }
    let mut drained = Box::pin(worker.drain());
    assert!(drained.as_mut().now_or_never().is_none());
    releases.add_permits(1);
    starts.recv().await.unwrap();
    assert!(drained.as_mut().now_or_never().is_none());
    releases.add_permits(1);
    drained.await;
    let processed = processed.lock().unwrap().clone();
    assert_eq!(
        processed,
        [
            (THREAD_ID.to_owned(), 1),
            (SECOND_THREAD_ID.to_owned(), 2),
            (THREAD_ID.to_owned(), 2),
        ]
    );
}

#[tokio::test]
async fn deduplicates_state_and_republishes_title_changes() {
    let world = world(Options::default());
    world.publish().await;
    world.set_shell(shell(json!({ "updatedAt": "2026-09-04T13:00:00.000Z" })));
    world.publish().await;
    assert_eq!(world.publications().len(), 1);
    world.set_shell(shell(json!({ "title": "Renamed thread" })));
    world.publish().await;
    assert_eq!(world.publications().len(), 2);
    assert_eq!(
        world.publications()[1].state["threadTitle"],
        "Renamed thread"
    );
}

#[tokio::test]
async fn republishes_a_long_running_thread_before_its_card_goes_stale() {
    let world = world(Options {
        respond: Box::new(|attempt| {
            if attempt == 3 {
                answer(503, "unavailable")
            } else {
                accepted()
            }
        }),
        ..Options::default()
    });
    world.relay.start(None).await;
    world.publish().await;
    assert_eq!(world.publications().len(), 1);

    world.adjust(3 * 60 * SECOND).await;
    assert_eq!(world.publications().len(), 1);

    world.adjust(60 * SECOND).await;
    assert_eq!(world.publications().len(), 2);
    assert_eq!(world.publications()[1].phase().as_deref(), Some("running"));
    assert_ne!(
        world.publications()[1].state["updatedAt"],
        world.publications()[0].state["updatedAt"]
    );

    // A heartbeat the relay rejects is retried, not left for the next sweep.
    world.adjust(4 * 60 * SECOND).await;
    assert_eq!(world.publications().len(), 3);
    world.adjust(SECOND).await;
    assert_eq!(world.publications().len(), 4);
    assert_eq!(world.publications()[3].phase().as_deref(), Some("running"));
}

#[tokio::test]
async fn does_not_refresh_finished_or_cleared_threads() {
    let world = world(Options::default());
    world.relay.start(None).await;
    world.publish().await;
    let completed = shell(json!({ "status": "completed" }));
    world.set_shell(completed.clone());
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(
        world.phases(),
        phases(&[Some("running"), Some("completed")])
    );

    world.adjust(10 * 60 * SECOND).await;
    assert_eq!(
        world.phases(),
        phases(&[Some("running"), Some("completed")])
    );

    world.set_shell(settled(completed));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    let cleared = world.publications().len();
    assert_eq!(world.publications().last().unwrap().state, Value::Null);
    world.adjust(10 * 60 * SECOND).await;
    assert_eq!(world.publications().len(), cleared);
}

#[tokio::test]
async fn does_not_refresh_a_waiting_thread_so_alerts_do_not_repeat() {
    let world = world(Options::default());
    world.relay.start(None).await;
    world.set_shell(shell(json!({
        "pendingRuntimeRequest": {
            "id": "parent-request",
            "kind": "command",
            "createdAt": NOW
        }
    })));
    world.publish().await;
    assert_eq!(
        world.publications()[0].phase().as_deref(),
        Some("waiting_for_approval")
    );
    let before = world.publications().len();
    world.adjust(12 * 60 * SECOND).await;
    assert_eq!(world.publications().len(), before);
}

#[tokio::test]
async fn republishes_unchanged_state_with_fresh_credentials_after_relinking() {
    let world = world(Options::default());
    world.publish().await;
    world
        .secrets
        .set(RELAY_ENVIRONMENT_CREDENTIAL_SECRET, "credential-2");
    world.publish().await;
    let publications = world.publications();
    assert_eq!(publications.len(), 2);
    assert_eq!(publications[0].authorization, "Bearer credential-1");
    assert_eq!(publications[1].authorization, "Bearer credential-2");
    world
        .secrets
        .set(RELAY_URL_SECRET, "https://new-relay.example.test");
    world.publish().await;
    let publications = world.publications();
    assert_eq!(publications.len(), 3);
    assert!(
        publications[2]
            .url
            .starts_with("https://new-relay.example.test/")
    );
}

async fn publishes_a_tombstone_when_a_thread_is_settled_through_a_domain_event(status: &str) {
    let mut world = world(Options::default());
    world.start_events().await;
    world.publish().await;
    let terminal = shell(json!({ "status": status }));
    world.set_shell(terminal.clone());
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(world.publications()[1].phase().as_deref(), Some(status));

    let settled = with(
        terminal,
        json!({ "settledOverride": "settled", "settledAt": NOW }),
    );
    world.set_shell(settled.clone());
    world
        .deliver(json!({
            "id": "event:settled",
            "type": "thread.settled",
            "threadId": THREAD_ID,
            "occurredAt": NOW,
            "payload": settled,
        }))
        .await;
    assert_eq!(world.publications().len(), 2);
    world.adjust(5 * SECOND).await;
    assert_eq!(world.publications().len(), 3);
    assert_eq!(world.publications()[2].state, Value::Null);
}

#[tokio::test]
async fn publishes_a_tombstone_when_a_completed_thread_is_settled_through_a_domain_event() {
    publishes_a_tombstone_when_a_thread_is_settled_through_a_domain_event("completed").await;
}

#[tokio::test]
async fn publishes_a_tombstone_when_a_failed_thread_is_settled_through_a_domain_event() {
    publishes_a_tombstone_when_a_thread_is_settled_through_a_domain_event("failed").await;
}

#[tokio::test]
async fn holds_a_completion_through_a_continuation_gap_then_publishes_it_once() {
    let world = world(Options::default());
    world.publish().await;
    world.set_shell(shell(json!({ "status": "completed" })));
    world.publish().await;
    world.set_shell(shell(json!({})));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(world.phases(), phases(&[Some("running")]));

    world.set_shell(shell(json!({ "status": "completed" })));
    world.publish().await;
    assert_eq!(world.publications().len(), 1);
    world.adjust(5 * SECOND).await;
    assert_eq!(
        world.phases(),
        phases(&[Some("running"), Some("completed")])
    );
}

#[tokio::test]
async fn clears_a_completion_that_landed_while_snoozed_even_when_processed_after_the_wake() {
    let world = world(Options {
        now: now_ms(NOW),
        ..Options::default()
    });
    let snooze = json!({ "snoozedAt": NOW, "snoozedUntil": "2026-09-04T13:00:00.000Z" });
    world.set_shell(shell(snooze.clone()));
    world.publish().await;
    world.adjust(2 * 60 * 60 * SECOND).await;
    world.set_shell(with(
        shell(snooze),
        json!({ "status": "completed", "latestRunCompletedAt": "2026-09-04T12:30:00.000Z" }),
    ));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(world.phases(), phases(&[Some("running"), None]));
}

fn settled(thread: Value) -> Value {
    with(
        thread,
        json!({ "settledOverride": "settled", "settledAt": NOW }),
    )
}

#[tokio::test]
async fn still_publishes_a_completion_when_the_thread_settles_during_the_hold() {
    let world = world(Options::default());
    world.publish().await;
    let completed = shell(json!({ "status": "completed" }));
    world.set_shell(completed.clone());
    world.publish().await;
    world.set_shell(settled(completed));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(
        world.phases(),
        phases(&[Some("running"), Some("completed")])
    );

    world.adjust(5 * SECOND).await;
    assert_eq!(
        world.phases(),
        phases(&[Some("running"), Some("completed"), None])
    );
}

#[tokio::test]
async fn publishes_a_cleared_threads_tombstone_once_while_it_stays_cleared() {
    let world = world(Options::default());
    world.publish().await;
    let completed = shell(json!({ "status": "completed" }));
    world.set_shell(completed.clone());
    world.publish().await;
    world.adjust(5 * SECOND).await;
    world.set_shell(settled(completed));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    let cleared = phases(&[Some("running"), Some("completed"), None]);
    assert_eq!(world.phases(), cleared);

    for _ in 0..3 {
        world.publish().await;
        world.adjust(5 * SECOND).await;
    }
    assert_eq!(world.phases(), cleared);
}

#[tokio::test]
async fn does_not_alert_an_old_completion_after_publishing_its_threads_tombstone() {
    let old_completed = shell(json!({
        "status": "completed",
        "latestRunCompletedAt": "2026-09-04T11:59:00.000Z"
    }));
    let world = world(Options {
        now: now_ms(NOW),
        ..Options::default()
    });
    world.set_shell(settled(old_completed.clone()));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(world.phases(), phases(&[None]));

    world.set_shell(old_completed);
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(world.phases(), phases(&[None]));
}

#[tokio::test]
async fn alerts_a_completion_settled_during_its_hold_after_an_earlier_tombstone() {
    let world = world(Options {
        now: now_ms(NOW),
        ..Options::default()
    });
    world.set_shell(settled(shell(json!({ "status": "completed" }))));
    world.publish().await;
    world.adjust(5 * SECOND).await;

    let completed = shell(json!({
        "status": "completed",
        "latestRunCompletedAt": "2026-09-04T12:00:06.000Z"
    }));
    world.set_shell(completed.clone());
    world.publish().await;
    world.set_shell(settled(completed));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    world.adjust(5 * SECOND).await;
    assert_eq!(world.phases(), phases(&[None, Some("completed"), None]));
}

#[tokio::test]
async fn drops_a_held_completion_when_a_queued_continuation_hides_the_thread() {
    let world = world(Options::default());
    world.publish().await;
    world.set_shell(shell(json!({ "status": "completed" })));
    world.publish().await;
    world.set_shell(shell(json!({ "status": "queued" })));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert!(!world.phases().contains(&Some("completed".to_owned())));
}

#[tokio::test]
async fn retries_a_failed_completion_even_after_the_thread_settles() {
    let world = world(Options {
        respond: Box::new(|attempt| {
            if attempt == 2 {
                answer(503, "unavailable")
            } else {
                accepted()
            }
        }),
        ..Options::default()
    });
    world.publish().await;
    let completed = shell(json!({ "status": "completed" }));
    world.set_shell(completed.clone());
    world.publish().await;
    world.adjust(5 * SECOND).await;
    world.set_shell(settled(completed));
    world.adjust(SECOND).await;
    assert_eq!(
        world.phases(),
        phases(&[Some("running"), Some("completed"), Some("completed")])
    );

    world.adjust(5 * SECOND).await;
    assert_eq!(world.publications().last().unwrap().state, Value::Null);
}

#[tokio::test]
async fn delivers_a_completion_once_the_network_returns_after_the_retry_budget_runs_out() {
    let network_up = Arc::new(AtomicBool::new(true));
    let delivered: Arc<Mutex<Vec<usize>>> = Arc::default();
    let world = world(Options {
        respond: {
            let (network_up, delivered) = (network_up.clone(), delivered.clone());
            Box::new(move |attempt| {
                if !network_up.load(Ordering::SeqCst) {
                    return Err("fetch failed: getaddrinfo EAI_AGAIN".to_owned());
                }
                delivered.lock().unwrap().push(attempt);
                accepted()
            })
        },
        ..Options::default()
    });
    let delivered_phases = || -> Vec<Option<String>> {
        let phases = world.phases();
        let delivered = delivered.lock().unwrap();
        delivered.iter().map(|at| phases[at - 1].clone()).collect()
    };
    world.publish().await;
    network_up.store(false, Ordering::SeqCst);
    world.set_shell(shell(json!({ "status": "completed" })));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    for delay in [1, 2, 4, 8, 16] {
        world.adjust(delay * SECOND).await;
    }
    assert_eq!(world.publications().len(), 7);
    assert_eq!(delivered_phases(), phases(&[Some("running")]));

    network_up.store(true, Ordering::SeqCst);
    world.adjust(10 * 60 * SECOND).await;
    assert_eq!(
        delivered_phases(),
        phases(&[Some("running"), Some("completed")])
    );
}

#[tokio::test]
async fn keeps_settled_live_work_until_its_awaited_monitor_finishes() {
    let world = world(Options::default());
    world.publish().await;
    let held = shell(json!({
        "status": "completed",
        "settledOverride": "settled",
        "pendingBackgroundTasks": [{ "taskId": "watch", "kind": "monitor", "awaited": true }]
    }));
    world.set_shell(held.clone());
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(world.phases(), phases(&[Some("running")]));

    world.set_shell(with(held, json!({ "pendingBackgroundTasks": [] })));
    world.publish().await;
    world.adjust(5 * SECOND).await;
    assert_eq!(world.phases(), phases(&[Some("running"), None]));
}

fn apply(connection: &Mutex<Connection>, event: &Value) {
    let connection = connection.lock().unwrap();
    ProjectionWriter {
        connection: &connection,
        hosts: &NoHosts,
    }
    .apply(event, None)
    .unwrap();
}

#[tokio::test]
async fn publishes_a_held_completion_when_its_background_item_ends_not_on_tool_output() {
    let connection: Arc<Mutex<Connection>> = Arc::new(Mutex::new(database()));
    let reader = Arc::clone(&connection);
    let mut world = world(Options {
        read_shell: Some(Box::new(move |id| {
            let connection = reader.lock().unwrap();
            let snapshot = get_agent_awareness_snapshot(&connection, Some(id)).unwrap();
            snapshot["threads"].get(0).cloned()
        })),
        ..Options::default()
    });
    world.start_events().await;

    let run = json!({
        "id": "run:held-item",
        "threadId": THREAD_ID,
        "ordinal": 1,
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "test-model" },
        "providerThreadId": null,
        "userMessageId": "message:held-item",
        "rootNodeId": null,
        "activeAttemptId": null,
        "status": "running",
        "requestedAt": NOW,
        "startedAt": NOW,
        "completedAt": null,
        "checkpointId": null,
        "contextHandoffId": null,
    });
    let item = |id: &str, fields: Value| {
        with(
            json!({
                "id": id,
                "threadId": THREAD_ID,
                "runId": "run:held-item",
                "nodeId": "node:held-item",
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": 1,
                "title": null,
                "startedAt": NOW,
                "completedAt": null,
                "updatedAt": NOW,
            }),
            fields,
        )
    };
    let background = |status: &str| {
        item(
            "item:tool",
            json!({ "type": "dynamic_tool", "toolName": "watch", "input": {}, "status": status }),
        )
    };
    let event = |id: &str, kind: &str, payload: Value| {
        json!({
            "id": id,
            "type": kind,
            "threadId": THREAD_ID,
            "runId": "run:held-item",
            "occurredAt": NOW,
            "payload": payload,
        })
    };
    let item_event = |id: &str, payload: Value| event(id, "turn-item.updated", payload);
    macro_rules! deliver {
        ($event:expr) => {{
            let event: Value = $event;
            apply(&connection, &event);
            world.deliver(event).await;
        }};
    }

    deliver!(event(
        "event:held-item:thread",
        "thread.created",
        json!({
            "createdBy": "user",
            "creationSource": "web",
            "id": THREAD_ID,
            "projectId": PROJECT_ID,
            "title": "Thread",
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "test-model" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": null,
            "lineage": {
                "rootThreadId": THREAD_ID,
                "parentThreadId": null,
                "relationshipToParent": null
            },
            "forkedFrom": null,
            "createdAt": NOW,
            "updatedAt": NOW,
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "deletedAt": null,
        })
    ));
    deliver!(event("event:held-item:run", "run.created", run.clone()));
    deliver!(item_event("event:held-item:tool", background("running")));
    deliver!(event(
        "event:held-item:run-completed",
        "run.updated",
        with(run, json!({ "status": "completed", "completedAt": NOW }))
    ));
    assert_eq!(world.phases(), phases(&[Some("running")]));

    let reads_before_output = world.threads.shell_reads.lock().unwrap().len();
    deliver!(item_event(
        "event:held-item:reply",
        item(
            "item:reply",
            json!({
                "type": "assistant_message",
                "messageId": "message:held-item:reply",
                "text": "Still watching",
                "streaming": true,
                "status": "running"
            })
        )
    ));
    deliver!(item_event("event:held-item:tick", background("running")));
    assert_eq!(
        world.threads.shell_reads.lock().unwrap().len(),
        reads_before_output
    );

    deliver!(item_event("event:held-item:end", background("completed")));
    world.adjust(5 * SECOND).await;
    assert_eq!(
        world.phases(),
        phases(&[Some("running"), Some("completed")])
    );
}

#[tokio::test]
async fn catches_up_after_startup_without_polling_after_success() {
    let world = world(Options {
        catch_up_threads: vec![shell(json!({}))],
        ..Options::default()
    });
    let snapshot_reads = || world.threads.activity_snapshot_reads.load(Ordering::SeqCst);
    world.start_and_catch_up().await;
    assert_eq!(snapshot_reads(), 1);
    assert_eq!(world.publications().len(), 1);
    let state = &world.publications()[0].state;
    assert_eq!(state["threadId"], THREAD_ID);
    assert_eq!(state["projectTitle"], "Project");
    assert_eq!(state["threadTitle"], "Thread");
    assert_eq!(state["phase"], "running");

    world.secrets.set(PUBLISH_AGENT_ACTIVITY_SECRET, "false");
    world.relay.request_catch_up();
    world.waits(2).await;
    assert_eq!(snapshot_reads(), 1);

    world.secrets.set(PUBLISH_AGENT_ACTIVITY_SECRET, "true");
    world.relay.request_catch_up();
    world.waits(3).await;
    assert_eq!(snapshot_reads(), 2);

    let reads_before_idle = world.secrets.reads.load(Ordering::SeqCst);
    // Stay under the heartbeat interval: a running thread is re-published every few minutes.
    world.adjust(3 * 60 * SECOND).await;
    assert_eq!(snapshot_reads(), 2);
    assert_eq!(
        world.secrets.reads.load(Ordering::SeqCst),
        reads_before_idle
    );
    assert_eq!(world.clock.pending(), 1);

    world
        .secrets
        .set(RELAY_ENVIRONMENT_CREDENTIAL_SECRET, "credential-2");
    world.relay.request_catch_up();
    world.waits(4).await;
    world.relay.drain().await;
    assert_eq!(snapshot_reads(), 3);
    assert_eq!(world.publications().len(), 2);
    assert_eq!(world.publications()[1].state["threadId"], THREAD_ID);
}

/// `node_recording.json` is what `AgentAwarenessRelay.ts` sent for these four states, with each
/// proof split into its decoded header and claims.
#[tokio::test]
async fn sends_what_node_sends() {
    let recorded: Vec<Value> = serde_json::from_str(include_str!("node_recording.json")).unwrap();
    let jtis = recorded
        .iter()
        .map(|sent| {
            let claims: Value = serde_json::from_str(sent["claims"].as_str().unwrap()).unwrap();
            claims["jti"].as_str().unwrap().to_owned()
        })
        .collect();
    let world = world(Options {
        jtis,
        ..Options::default()
    });
    world.clock.set_time(now_ms("2026-09-04T12:00:00.750Z"));
    world
        .secrets
        .set(RELAY_URL_SECRET, "https://relay.example.test/base/");
    world
        .secrets
        .set(RELAY_ISSUER_SECRET, " https://issuer.example.test// ");
    let id = "thread:relay é/1";
    let thread = |overrides: Value| {
        with(
            shell(json!({ "id": id, "projectId": PROJECT_ID })),
            overrides,
        )
    };
    let publish = async |shell: Option<Value>| {
        *world.current_shell.lock().unwrap() = shell;
        world.relay.publish_thread(id).await;
    };
    publish(Some(thread(json!({ "title": "  Thread 😀 \"q\" " })))).await;
    publish(Some(thread(json!({
        "status": "failed",
        "title": "F",
        "latestRunCompletedAt": "2026-09-04T12:00:01.000Z"
    }))))
    .await;
    publish(Some(thread(json!({ "status": "completed", "title": "C" })))).await;
    world.adjust(5 * SECOND).await;
    publish(None).await;
    world.adjust(5 * SECOND).await;

    let publications = world.publications();
    assert_eq!(publications.len(), recorded.len());
    for (sent, node) in publications.iter().zip(&recorded) {
        assert_eq!(sent.url, node["url"]);
        assert_eq!(sent.authorization, node["authorization"]);
        let body: Value = serde_json::from_str(&sent.body).unwrap();
        let proof = body["proof"].as_str().unwrap();
        let state = node["state"].as_str().unwrap();
        assert_eq!(
            sent.body,
            format!(r#"{{"state":{state},"proof":"{proof}"}}"#)
        );
        let mut segments = proof.split('.');
        let mut decoded = || {
            let segment = segments.next().unwrap();
            crate::auth_utils::base64_url_decode_utf8(segment).unwrap()
        };
        assert_eq!(decoded(), node["header"]);
        assert_eq!(decoded(), node["claims"]);
    }
}

#[tokio::test]
async fn sends_nothing_while_disabled_or_unlinked() {
    for (name, value) in [
        (PUBLISH_AGENT_ACTIVITY_SECRET, "false"),
        (RELAY_URL_SECRET, ""),
        (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, ""),
    ] {
        let world = world(Options {
            catch_up_threads: vec![shell(json!({}))],
            ..Options::default()
        });
        world.secrets.set(name, value);
        world.publish().await;
        world.relay.start(None).await;
        world.clock.set_timers(1).await;
        world.adjust(SECOND).await;
        world.waits(1).await;
        world.publish().await;
        assert_eq!(world.publications().len(), 0, "{name}");
    }
}

#[tokio::test]
async fn an_unlinked_environment_looks_again_after_5_10_20_40_and_then_60_seconds() {
    let world = world(Options {
        linked: false,
        ..Options::default()
    });
    world.relay.start(None).await;
    world.clock.set_timers(1).await;
    for (waits, seconds) in [1, 5, 10, 20, 40, 60].into_iter().enumerate() {
        world.adjust(seconds * SECOND).await;
        world.waits(waits + 1).await;
    }
    let delays: Vec<u64> = world
        .clock
        .delays()
        .into_iter()
        .filter(|delay| *delay != RELAY_AGENT_ACTIVITY_HEARTBEAT_INTERVAL_MS)
        .collect();
    assert_eq!(
        delays,
        [1_000, 5_000, 10_000, 20_000, 40_000, 60_000, 60_000]
    );
    assert_eq!(world.publications().len(), 0);
}

#[tokio::test]
async fn retries_after_1_2_4_8_and_16_seconds_and_then_every_minute() {
    let world = world(Options {
        respond: Box::new(|_| answer(500, "")),
        ..Options::default()
    });
    world.publish().await;
    for seconds in [1, 2, 4, 8, 16, 60, 60] {
        let sent = world.publications().len();
        world.adjust(seconds * SECOND - 1).await;
        assert_eq!(world.publications().len(), sent);
        world.adjust(1).await;
        assert_eq!(world.publications().len(), sent + 1);
    }
}

#[tokio::test]
async fn gives_up_an_unanswered_publish_after_10_seconds_and_retries_it() {
    let world = world(Options {
        gate: Some(Arc::new(Semaphore::new(0))),
        ..Options::default()
    });
    world.relay.relay_enqueue(THREAD_ID);
    // The limit of the request, then the first retry.
    world.clock.set_timers(1).await;
    world.clock.adjust(10 * SECOND, &world.relay).await;
    assert_eq!(world.fetch.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(world.clock.delays(), [10_000, 1_000]);
}

#[tokio::test]
async fn a_newer_state_waits_for_the_publish_in_flight_and_is_sent_after_it() {
    let gate = Arc::new(Semaphore::new(0));
    let world = world(Options {
        gate: Some(gate.clone()),
        ..Options::default()
    });
    let mut sent = world.fetch.sent.subscribe();
    world.relay.relay_enqueue(THREAD_ID);
    sent.wait_for(|sent| *sent == 1).await.unwrap();
    world.set_shell(shell(json!({ "title": "Second" })));
    world.relay.relay_enqueue(THREAD_ID);
    world.set_shell(shell(json!({ "title": "Third" })));
    world.relay.relay_enqueue(THREAD_ID);
    gate.add_permits(2);
    world.relay.drain().await;
    let titles: Vec<Value> = (world.publications().iter())
        .map(|publication| publication.state["threadTitle"].clone())
        .collect();
    assert_eq!(titles, ["Thread", "Third"]);
}

#[tokio::test]
async fn dropping_the_relay_stops_the_publish_in_flight_and_every_timer() {
    let world = world(Options {
        gate: Some(Arc::new(Semaphore::new(0))),
        ..Options::default()
    });
    let mut sent = world.fetch.sent.subscribe();
    world.relay.start(None).await;
    world.relay.relay_enqueue(THREAD_ID);
    sent.wait_for(|sent| *sent == 1).await.unwrap();
    let (clock, fetch) = (world.clock.clone(), world.fetch.clone());
    drop(world);
    // The dropped tasks are unwound by the runtime.
    while Arc::strong_count(&fetch) > 1 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fetch.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(clock.pending(), 0);
    assert_eq!(fetch.publications.lock().unwrap().len(), 1);
}

#[test]
fn publishes_only_the_events_that_can_change_what_a_phone_shows() {
    let publishes = |kind: &str, payload: Value| {
        should_publish_agent_awareness_event(&json!({ "type": kind, "payload": payload }))
    };
    assert!(publishes("thread.created", json!({})));
    assert!(!publishes(
        "thread.created",
        json!({ "historyOrigin": "v1_import" })
    ));
    assert!(publishes("run.updated", json!({})));
    assert!(!publishes("thread.unsettled", json!({})));
    assert!(!publishes("thread.visited", json!({})));
    assert!(!publishes("message.updated", json!({})));
    let item = |kind: &str, status: &str| json!({ "type": kind, "status": status });
    assert!(publishes(
        "turn-item.updated",
        item("command_execution", "completed")
    ));
    assert!(!publishes(
        "turn-item.updated",
        item("command_execution", "running")
    ));
    assert!(publishes(
        "turn-item.updated",
        item("link_request", "waiting")
    ));
}

#[tokio::test]
async fn posts_the_request_over_http() {
    let (received, mut requests) = mpsc::unbounded_channel();
    let relay =
        axum::Router::new().fallback(move |request: axum::http::Request<axum::body::Body>| {
            let received = received.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = axum::body::to_bytes(body, 1024).await.unwrap();
                received.send((parts, body)).unwrap();
                r#"{"ok":true,"deliveries":[]}"#
            }
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, relay).await });
    let client = reqwest_http(reqwest::Client::builder().no_proxy().build().unwrap());
    let response = RelayFetch::post(
        &client,
        RelayRequest {
            url: format!("http://{address}/v1/threads/a%3Ab"),
            authorization: "Bearer credential-1".to_owned(),
            body: "{}".to_owned(),
        },
    )
    .await
    .unwrap();
    server.abort();
    let (parts, body) = requests.recv().await.unwrap();
    assert_eq!(parts.method, "POST");
    assert_eq!(parts.uri.path(), "/v1/threads/a%3Ab");
    assert_eq!(parts.headers["authorization"], "Bearer credential-1");
    assert_eq!(parts.headers["content-type"], "application/json");
    assert_eq!(body.as_ref(), b"{}");
    assert_eq!(response.status, 200);
}
