//! The runtime's cases of `WorkflowRuntime.test.ts`, over a loader made up here. Those that need
//! an engine run on the real one; the case with a stand-in engine there, and the cases of the
//! runtime's own, keep the runs made up here. Four cases are left out, since they test the Node module loader, which stays in Node:
//! "a file that never finishes loading...", "a file loads whatever kinds its asks name...",
//! "a file given up on registers nothing..." and "a file without imports or exports loads again...".

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream};
use jiff::tz::TimeZone;
use ortres_orchestration::sql_client::Clock;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use super::super::workflow::ask_kinds::{
    AskKinds, DefinitionServices, RunEnd, RunHandler, WorkflowDefinition, WorkflowOptions, workflow,
};
use super::super::workflow::sleep::{WaitOptions, wait_as};
use super::super::workflow::{ANY_JSON, Cause, RunContext};
use super::super::workflow_agents::{AgentResult, WorkflowAgents};
use super::super::workflow_engine::tests::{Agents, Schemas};
use super::super::workflow_engine::{self, EngineDefinition, EngineOptions, EngineTrigger};
use super::super::workflow_store::tests::Fixture;
use super::super::workflows::{
    Delivery, ListFilter, OFF, Reply, RunPredicate, SignalAddress, SignalOptions, SignalOutcome,
    StartOptions, StartResult, StoredValue, UnfinishedRun, WorkflowError,
    WorkflowNotRegisteredError, WorkflowRunNotFoundError, Workflows, WorkflowsService, disabled,
};
use super::{
    Definition, DiskFiles, Engine, Kept, LabsSettings, LayerOptions, RunningEngine, Runtime,
    RuntimeOptions, WorkflowDefinitionChangeResult, WorkflowDefinitionFiles, WorkflowDefinitions,
    WorkflowDefinitionsLoadError, WorkflowDefinitionsLoader, WorkflowFiles, layer, make,
};
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;
use crate::workflows::step_services::InStep;
use crate::workflows::workflow_agent_threads::tests::idle_services;

const HOLD: &str = "workflow hold 1\n";
static DISK: DiskFiles = DiskFiles;

fn greet(says: &str) -> String {
    format!("workflow greet 1 says {says}\n")
}

/// Stops the one who passes until it is released.
struct Hold {
    entered: Semaphore,
    released: Semaphore,
}

impl Hold {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: Semaphore::new(0),
            released: Semaphore::new(0),
        })
    }

    async fn pass(&self) {
        self.entered.add_permits(1);
        self.released.acquire().await.unwrap().forget();
    }

    async fn entered(&self) {
        within(self.entered.acquire()).await.unwrap().forget();
    }

    fn release(&self) {
        self.released.add_permits(1);
    }
}

async fn within<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .expect("it did not happen in time")
}

/// A workflow that `says` ends at once; one that does not waits for the signal `go`.
#[derive(Clone)]
struct Def {
    name: String,
    version: i64,
    says: Option<String>,
    flow: Flow,
}

type Flow = Arc<WorkflowDefinition<Value, Value>>;

/// `helper` waits on an agent's turn, the way an agent step does: `agent()` is not ported.
fn flow(name: &str, version: i64, says: Option<String>) -> Option<Flow> {
    let options = WorkflowOptions {
        version,
        payload: ANY_JSON.clone(),
        returns: ANY_JSON.clone(),
        resume_after: Some(Vec::new()),
        pools: None,
        triggers: Vec::new(),
        asks: None,
        on_end: None,
    };
    let agent = name == "helper";
    let body = Arc::new(move |_: Value, run: RunContext| {
        let says = says.clone();
        async move {
            if let Some(says) = says {
                return Ok::<Value, Cause>(json!(says));
            }
            let watched = agent.then(|| {
                json!({ "agent": {
                    "step": "go",
                    "turn": { "threadId": "thread-1", "turnId": "turn-1" },
                    "owesOutput": false,
                    "onFailure": "pause",
                } })
            });
            let options = WaitOptions {
                returns: ANY_JSON.clone(),
                schema: json!({}),
                timeout: None,
                channel: None,
                request: Some(json!({})),
                watch: watched,
            };
            let kind = if agent { "agent" } else { "wait" };
            let value = wait_as(&run, kind, "go", &options).await?;
            let value = value.unwrap_or(Value::Null);
            Ok(match value.pointer("/result/reply") {
                Some(reply) if agent => reply.clone(),
                _ => value,
            })
        }
        .boxed()
    });
    workflow(name, options, body).ok().map(Arc::new)
}

impl EngineDefinition for Def {
    fn resume_after(&self) -> &[Duration] {
        self.flow.resume_after()
    }

    fn triggers(&self) -> Vec<EngineTrigger> {
        self.flow.triggers()
    }

    fn asks(&self) -> &AskKinds {
        self.flow.asks()
    }

    fn has_on_end(&self) -> bool {
        self.flow.has_on_end()
    }

    fn encode_payload(&self, input: Value) -> BoxFuture<'static, Result<Value, String>> {
        self.flow.encode_payload(input)
    }

    fn hook_key(
        &self,
        hook: &str,
        request: &Value,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        self.flow.hook_key(hook, request)
    }

    fn layer(&self, services: DefinitionServices) -> RunHandler {
        EngineDefinition::layer(&self.flow, services)
    }

    fn on_end(
        &self,
        input: Value,
        end: RunEnd,
        services: InStep,
    ) -> BoxFuture<'static, Result<(), Cause>> {
        self.flow.on_end(input, end, services)
    }
}

impl Definition for Def {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> f64 {
        self.version as f64
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// One `workflow NAME VERSION [says TEXT]` or `syntax-error LINE` per line.
fn parse(module: &Path, load: u64) -> Result<Vec<Def>, WorkflowDefinitionsLoadError> {
    let failed = |cause: String, stack: String| WorkflowDefinitionsLoadError {
        module: module.display().to_string(),
        cause,
        stack,
    };
    let source = std::fs::read_to_string(module)
        .map_err(|error| failed(error.to_string(), String::new()))?;
    let mut definitions = Vec::new();
    for line in source.lines() {
        let shape = || failed(format!("`{line}` is not a workflow"), String::new());
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            [] => {}
            [first, ..] if first.starts_with('#') => {}
            ["syntax-error", at] => {
                return Err(failed(
                    "Unexpected token".to_owned(),
                    format!(
                        "SyntaxError: Unexpected token\n    at file://{}?{load}:{at}:3",
                        module.display()
                    ),
                ));
            }
            ["workflow", name, version, rest @ ..] => {
                let version = version.parse().map_err(|_| shape())?;
                let says = match rest {
                    [] => None,
                    ["says", text @ ..] if !text.is_empty() => Some(text.join(" ")),
                    _ => return Err(shape()),
                };
                definitions.push(Def {
                    name: (*name).to_owned(),
                    version,
                    says: says.clone(),
                    flow: flow(name, version, says).ok_or_else(shape)?,
                });
            }
            _ => return Err(shape()),
        }
    }
    Ok(definitions)
}

#[derive(Default)]
struct Loader {
    /// The name of every file asked for, in order.
    loaded: Mutex<Vec<String>>,
    /// Stops the next load of a file whose name starts so.
    hold: Mutex<Option<(String, Arc<Hold>)>>,
}

impl WorkflowDefinitionsLoader<Def> for Loader {
    fn load_definitions(
        &self,
        module: PathBuf,
        load: u64,
    ) -> BoxFuture<'static, Result<Vec<Def>, WorkflowDefinitionsLoadError>> {
        let name = file_name(&module);
        self.loaded.lock().unwrap().push(name.clone());
        let held = (self.hold.lock().unwrap())
            .take_if(|(prefix, _)| name.starts_with(prefix.as_str()))
            .map(|(_, hold)| hold);
        async move {
            if let Some(hold) = held {
                hold.pass().await;
            }
            parse(&module, load)
        }
        .boxed()
    }
}

#[derive(Clone)]
struct Run {
    id: String,
    workflow: String,
    version: i64,
    key: String,
    result: Option<String>,
}

fn row(run: &Run) -> Value {
    let status = if run.result.is_some() {
        "completed"
    } else {
        "waiting"
    };
    json!({ "runId": run.id, "status": status, "result": run.result })
}

/// The database and every engine built over it.
struct Engines {
    runs: watch::Sender<Vec<Run>>,
    /// What each engine that came up was built to run.
    builds: Mutex<Vec<Vec<String>>>,
    /// The `before` definitions each engine was built with, by name.
    before_builds: Mutex<Vec<Option<Vec<String>>>>,
    /// One flag for each of those, set when it is closed.
    closed: Mutex<Vec<Arc<watch::Sender<bool>>>>,
    /// How many waits found their run not there yet.
    waiting: watch::Sender<usize>,
    /// Stops the next build.
    hold: Mutex<Option<Arc<Hold>>>,
}

impl Engines {
    fn finish(&self, run_id: &str, result: &str) {
        self.runs.send_modify(|runs| {
            let run = runs.iter_mut().find(|run| run.id == run_id).unwrap();
            run.result = Some(result.to_owned());
        });
    }

    fn builds(&self) -> Vec<Vec<String>> {
        self.builds.lock().unwrap().clone()
    }

    fn before_builds(&self) -> Vec<Option<Vec<String>>> {
        self.before_builds.lock().unwrap().clone()
    }

    fn closed(&self) -> Vec<bool> {
        (self.closed.lock().unwrap().iter())
            .map(|closed| *closed.borrow())
            .collect()
    }
}

struct FakeEngine(Arc<Engines>);

impl Engine<Def> for FakeEngine {
    fn build(
        &self,
        definitions: Vec<Def>,
        before: Option<Vec<Def>>,
    ) -> BoxFuture<'static, Result<Arc<dyn RunningEngine>, String>> {
        let engines = Arc::clone(&self.0);
        async move {
            engines
                .before_builds
                .lock()
                .unwrap()
                .push(before.map(|definitions| {
                    definitions
                        .into_iter()
                        .map(|definition| definition.name)
                        .collect()
                }));
            let held = engines.hold.lock().unwrap().take();
            if let Some(hold) = held {
                hold.pass().await;
            }
            if definitions.iter().any(|d| d.name == "broken") {
                return Err("broken took it down".to_owned());
            }
            let tags = (definitions.iter())
                .map(|d| format!("{}@{}", d.name, d.version))
                .collect();
            engines.builds.lock().unwrap().push(tags);
            let closed = Arc::new(watch::Sender::new(false));
            engines.closed.lock().unwrap().push(Arc::clone(&closed));
            let service = Arc::new(Service {
                definitions,
                engines: Arc::clone(&engines),
                closed,
                none: disabled(),
            });
            Ok(Arc::new(Running(service)) as Arc<dyn RunningEngine>)
        }
        .boxed()
    }
}

struct Running(Arc<Service>);

impl RunningEngine for Running {
    fn service(&self) -> Arc<dyn WorkflowsService> {
        self.0.clone()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        self.0.closed.send_replace(true);
        std::future::ready(()).boxed()
    }
}

struct Service {
    definitions: Vec<Def>,
    engines: Arc<Engines>,
    closed: Arc<watch::Sender<bool>>,
    /// Answers what these cases never ask.
    none: Workflows,
}

fn snapshot(value: Value) -> BoxStream<'static, Value> {
    stream::iter([value]).chain(stream::pending()).boxed()
}

impl WorkflowsService for Service {
    fn start<'a>(
        &'a self,
        workflow: &'a str,
        _input: Value,
        options: StartOptions,
    ) -> Reply<'a, StartResult> {
        let started = match self.definitions.iter().find(|d| d.name == workflow) {
            None => Err(WorkflowNotRegisteredError {
                workflow: workflow.to_owned(),
                version: None,
            }
            .into()),
            Some(definition) => {
                let key = options.idempotency_key;
                let run_id = format!("{workflow}-{key}");
                self.engines.runs.send_modify(|runs| {
                    if !(runs.iter()).any(|run| run.workflow == workflow && run.key == key) {
                        runs.push(Run {
                            id: run_id.clone(),
                            workflow: workflow.to_owned(),
                            version: definition.version,
                            key,
                            result: definition.says.clone(),
                        });
                    }
                });
                Ok(StartResult { run_id })
            }
        };
        std::future::ready(started).boxed()
    }

    fn signal<'a>(
        &'a self,
        address: SignalAddress,
        value: Value,
        _options: SignalOptions,
    ) -> Reply<'a, SignalOutcome> {
        let SignalAddress::Run { run_id, wait } = address else {
            panic!("only a run is signalled here");
        };
        assert_eq!(wait, "go");
        self.engines.finish(&run_id, value.as_str().unwrap());
        std::future::ready(Ok(SignalOutcome::Delivered)).boxed()
    }

    fn answer<'a>(&'a self, run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()> {
        WorkflowsService::answer(&self.none, run_id, name, value)
    }

    fn resume<'a>(&'a self, run_id: &'a str) -> Reply<'a, ()> {
        WorkflowsService::resume(&self.none, run_id)
    }

    fn cancel<'a>(&'a self, run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()> {
        WorkflowsService::cancel(&self.none, run_id, reason)
    }

    fn get<'a>(&'a self, run_id: &'a str) -> Reply<'a, Value> {
        let found = (self.engines.runs.borrow().iter())
            .find(|run| run.id == run_id)
            .map(row)
            .ok_or_else(|| {
                WorkflowError::from(WorkflowRunNotFoundError {
                    run_id: run_id.to_owned(),
                })
            });
        std::future::ready(found).boxed()
    }

    fn list<'a>(&'a self, _filter: Option<ListFilter>) -> Reply<'a, Vec<Value>> {
        let rows = self.engines.runs.borrow().iter().map(row).collect();
        std::future::ready(Ok(rows)).boxed()
    }

    /// A closed engine hears of nothing again, so only a wait handed to the next one ends.
    fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value> {
        async move {
            let mut runs = self.engines.runs.subscribe();
            let mut closed = self.closed.subscribe();
            let mut told = false;
            loop {
                if *closed.borrow_and_update() {
                    std::future::pending::<()>().await;
                }
                let found = (runs.borrow_and_update().iter())
                    .find(|run| run.id == run_id)
                    .map(row);
                let Some(found) = found else {
                    return Err(WorkflowRunNotFoundError {
                        run_id: run_id.to_owned(),
                    }
                    .into());
                };
                if done(&found) {
                    return Ok(found);
                }
                if !told {
                    told = true;
                    self.engines.waiting.send_modify(|waiting| *waiting += 1);
                }
                tokio::select! {
                    changed = runs.changed() => changed.unwrap(),
                    changed = closed.changed() => changed.unwrap(),
                }
            }
        }
        .boxed()
    }

    fn questions<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        WorkflowsService::questions(&self.none)
    }

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Vec<UnfinishedRun>> {
        let unfinished = (self.engines.runs.borrow().iter())
            .filter(|run| run.result.is_none())
            .map(|run| UnfinishedRun {
                workflow: run.workflow.clone(),
                version: run.version as f64,
            })
            .collect();
        std::future::ready(unfinished).boxed()
    }

    fn hooks<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        WorkflowsService::hooks(&self.none)
    }

    fn deliver<'a>(&'a self, delivery: Delivery) -> Reply<'a, Option<StartResult>> {
        WorkflowsService::deliver(&self.none, delivery)
    }

    fn stored<'a>(&'a self, prefix: &'a str) -> Reply<'a, Vec<StoredValue>> {
        WorkflowsService::stored(&self.none, prefix)
    }

    fn store_set<'a>(&'a self, key: &'a str, value: Value) -> Reply<'a, ()> {
        WorkflowsService::store_set(&self.none, key, value)
    }

    fn store_delete<'a>(&'a self, key: &'a str) -> Reply<'a, ()> {
        WorkflowsService::store_delete(&self.none, key)
    }

    fn watch(&self) -> BoxStream<'static, Value> {
        snapshot(json!({ "workflows": [], "runs": [], "questions": [] }))
    }

    fn counts(&self) -> BoxStream<'static, Value> {
        snapshot(json!({ "needsYou": 0, "active": 0, "total": 0 }))
    }

    fn sweep<'a>(&'a self) -> Reply<'a, ()> {
        WorkflowsService::sweep(&self.none)
    }
}

/// The disk, with the folder's changes told by hand and `exists` able to fail.
struct Files {
    refuse: AtomicBool,
    changes: watch::Sender<()>,
}

impl WorkflowFiles for Files {
    fn exists<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<bool>> {
        if self.refuse.load(Ordering::SeqCst) {
            let denied = io::Error::from(io::ErrorKind::PermissionDenied);
            return std::future::ready(Err(denied)).boxed();
        }
        DISK.exists(path)
    }

    fn read_directory<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<Vec<String>>> {
        DISK.read_directory(path)
    }

    fn read_file_string<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<String>> {
        DISK.read_file_string(path)
    }

    fn write_file_string<'a>(
        &'a self,
        path: &'a Path,
        content: &'a str,
    ) -> BoxFuture<'a, io::Result<()>> {
        DISK.write_file_string(path, content)
    }

    fn remove<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        DISK.remove(path)
    }

    fn make_directory<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        DISK.make_directory(path)
    }

    fn watch(&self, _path: &Path) -> Result<BoxStream<'static, ()>, String> {
        Ok(
            stream::unfold(self.changes.subscribe(), |mut changes| async move {
                changes.changed().await.ok().map(|()| ((), changes))
            })
            .boxed(),
        )
    }
}

#[derive(Clone)]
struct Parts {
    directory: PathBuf,
    files: Arc<Files>,
    loader: Arc<Loader>,
    engines: Arc<Engines>,
    /// One permit lets one 15 second wait end.
    held_retry: Arc<Semaphore>,
    /// One permit lets one 30 second wait end.
    list_retry: Arc<Semaphore>,
}

impl Parts {
    fn options(&self) -> RuntimeOptions<Def> {
        let held_retry = Arc::clone(&self.held_retry);
        let list_retry = Arc::clone(&self.list_retry);
        // The 300 ms an editor is given to finish is over at once: the changes are told by hand.
        let sleep: Sleep = Arc::new(move |duration: Duration| {
            let timer = match duration.as_millis() {
                300 => return std::future::ready(()).boxed(),
                15_000 => Arc::clone(&held_retry),
                30_000 => Arc::clone(&list_retry),
                _ => return std::future::pending().boxed(),
            };
            async move { timer.acquire().await.unwrap().forget() }.boxed()
        });
        let kept: Kept = Arc::new(|| std::future::ready(true).boxed());
        RuntimeOptions {
            target: self.directory.clone(),
            files: Arc::clone(&self.files) as Arc<dyn WorkflowFiles>,
            loader: Arc::clone(&self.loader) as Arc<dyn WorkflowDefinitionsLoader<Def>>,
            engine: Arc::new(FakeEngine(Arc::clone(&self.engines))),
            kept,
            sleep,
        }
    }

    async fn runtime(&self) -> Runtime<Def> {
        within(make(self.options())).await
    }

    fn at(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    fn write(&self, name: &str, source: &str) {
        std::fs::write(self.at(name), source).unwrap();
    }

    fn tell_of_a_change(&self) {
        self.files.changes.send_replace(());
    }
}

/// What the real engine runs over: a database, and a clock that stands still.
struct Real {
    database: Fixture,
    agents: Arc<Agents>,
}

impl Real {
    fn new() -> Self {
        Self {
            database: Fixture::new(),
            agents: Arc::new(Agents {
                answer: watch::Sender::new(None),
                interrupted: Mutex::default(),
                interrupt_failures: AtomicUsize::new(0),
            }),
        }
    }

    fn clock(&self) -> Clock {
        let now = Arc::clone(&self.database.now);
        Arc::new(move || now.load(Ordering::SeqCst))
    }

    /// The engine's short looks and settles only give others their turn; its sweep never comes.
    fn sleep() -> Sleep {
        Arc::new(|duration: Duration| {
            if duration < Duration::from_secs(1) {
                tokio::task::yield_now().boxed()
            } else {
                std::future::pending().boxed()
            }
        })
    }

    /// `parts.options()`, with the real engine over this database.
    fn options(&self, parts: &Parts) -> RuntimeOptions<Def> {
        let engine = workflow_engine::layer(EngineOptions {
            sql: self.database.sql.clone(),
            clock: self.clock(),
            sleep: Self::sleep(),
            zone: TimeZone::UTC,
            hub: None,
            forge: None,
            agents: Arc::clone(&self.agents) as Arc<dyn WorkflowAgents>,
            schemas: Arc::new(Schemas),
            skipped_runs_kept: None,
        });
        RuntimeOptions {
            engine: Arc::new(engine),
            ..parts.options()
        }
    }

    async fn runtime(&self, parts: &Parts) -> Runtime<Def> {
        within(make(self.options(parts))).await
    }
}

struct Settings {
    enabled: watch::Sender<bool>,
}

impl LabsSettings for Settings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, String>> {
        let settings = json!({ "workflowsEnabled": *self.enabled.borrow() });
        std::future::ready(Ok(settings)).boxed()
    }

    fn subscribe_changes(&self) -> BoxFuture<'_, BoxStream<'static, ()>> {
        let changes = stream::unfold(self.enabled.subscribe(), |mut changes| async move {
            changes.changed().await.ok().map(|()| ((), changes))
        });
        std::future::ready(changes.boxed()).boxed()
    }
}

/// A folder holding `hold.ts`.
fn setup() -> (tempfile::TempDir, Parts) {
    let home = tempfile::Builder::new()
        .prefix("t3-workflow-defs-")
        .tempdir()
        .unwrap();
    let parts = Parts {
        directory: home.path().join("workflows"),
        files: Arc::new(Files {
            refuse: AtomicBool::new(false),
            changes: watch::Sender::new(()),
        }),
        loader: Arc::default(),
        engines: Arc::new(Engines {
            runs: watch::Sender::new(Vec::new()),
            builds: Mutex::default(),
            before_builds: Mutex::default(),
            closed: Mutex::default(),
            waiting: watch::Sender::new(0),
            hold: Mutex::default(),
        }),
        held_retry: Arc::new(Semaphore::new(0)),
        list_retry: Arc::new(Semaphore::new(0)),
    };
    std::fs::create_dir(&parts.directory).unwrap();
    parts.write("hold.ts", HOLD);
    (home, parts)
}

async fn start(
    workflows: &dyn WorkflowsService,
    workflow: &str,
    key: &str,
) -> Result<String, WorkflowError> {
    let options = StartOptions {
        idempotency_key: key.to_owned(),
        parent: None,
        version: None,
    };
    within(workflows.start(workflow, json!({}), options))
        .await
        .map(|started| started.run_id)
}

async fn until(workflows: &dyn WorkflowsService, run_id: &str, status: &'static str) -> Value {
    let done: RunPredicate = Arc::new(move |run: &Value| run["status"] == status);
    within(workflows.wait_for(run_id, done)).await.unwrap()
}

async fn go(
    workflows: &dyn WorkflowsService,
    run_id: &str,
) -> Result<SignalOutcome, WorkflowError> {
    let address = SignalAddress::Run {
        run_id: run_id.to_owned(),
        wait: "go".to_owned(),
    };
    let options = SignalOptions {
        id: "s1".to_owned(),
        ttl: None,
    };
    within(workflows.signal(address, json!("go on"), options)).await
}

/// Waits for a snapshot that has a problem, or one that has none.
async fn told(workflows: &dyn WorkflowsService, wanted: bool) {
    let mut snapshots = workflows.watch();
    within(async {
        while let Some(snapshot) = snapshots.next().await {
            if snapshot["definition"]["problem"].is_null() != wanted {
                return;
            }
        }
        panic!("the watch ended");
    })
    .await;
}

fn summary(read: &WorkflowDefinitionFiles) -> Vec<(&str, usize)> {
    (read.files.iter())
        .map(|file| (file.name.as_str(), file.problems.len()))
        .collect()
}

fn workflows_of(read: &WorkflowDefinitionFiles) -> Vec<Vec<String>> {
    (read.files.iter())
        .map(|file| file.workflows.clone())
        .collect()
}

fn first_message(change: &WorkflowDefinitionChangeResult) -> &str {
    (change.problems.first()).map_or("", |problem| problem.message.as_str())
}

fn taken() -> WorkflowDefinitionChangeResult {
    WorkflowDefinitionChangeResult {
        changed: true,
        problems: Vec::new(),
    }
}

#[tokio::test]
async fn a_file_with_a_load_error_at_startup_keeps_triggers_until_it_is_deleted() {
    let (_home, parts) = setup();
    parts.write("broken.ts", "syntax-error 1\n");
    let runtime = parts.runtime().await;
    // The file did not load at startup, so the engine keeps every saved trigger.
    assert_eq!(parts.engines.before_builds(), [Some(vec![])]);
    std::fs::remove_file(parts.at("broken.ts")).unwrap();
    parts.tell_of_a_change();
    within(async {
        while parts.engines.before_builds().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    // Once every file loads, triggers of removed workflows are deleted again.
    assert_eq!(parts.engines.before_builds()[1], None);
    runtime.close().await;
}

#[tokio::test]
async fn every_file_in_the_folder_defines_workflows_and_a_saved_file_is_verified_before_it_runs() {
    let (_home, parts) = setup();
    let real = Real::new();
    let runtime = real.runtime(&parts).await;
    let held = start(&runtime, "hold", "h").await.unwrap();
    until(&runtime, &held, "waiting").await;

    // A file that does not parse is not written, and says where it breaks.
    let broken = within(runtime.save("greet.ts", "workflow x 1\n\nsyntax-error 3\n")).await;
    assert!(!broken.changed);
    let places: Vec<(Option<&str>, Option<u64>)> = (broken.problems.iter())
        .map(|problem| (problem.file.as_deref(), problem.line))
        .collect();
    assert_eq!(places, [(Some("greet.ts"), Some(3))]);
    // Nor is one that defines what another file already does, or drops what a run needs.
    let twice = within(runtime.save("again.ts", HOLD)).await;
    assert!(first_message(&twice).contains("hold@1 is defined twice, in again.ts and hold.ts"));
    let dropped = within(runtime.save("hold.ts", &greet("hello"))).await;
    assert!(first_message(&dropped).contains("hold@1 is no longer defined, and 1 of its runs"));
    // Nor one the loader refuses.
    let shaped = within(runtime.save("shaped.ts", "export default [{}];\n")).await;
    assert!(!shaped.changed);
    assert_eq!(
        first_message(&shaped),
        "`export default [{}];` is not a workflow"
    );
    assert!(!parts.at("shaped.ts").exists());
    assert!(first_message(&within(runtime.remove("hold.ts")).await).contains("hold@1"));
    let names: Vec<String> = (within(runtime.read()).await.files.into_iter())
        .map(|file| file.name)
        .collect();
    assert_eq!(names, ["hold.ts"]);
    assert_eq!(std::fs::read_to_string(parts.at("hold.ts")).unwrap(), HOLD);

    // The same change made outside the app is refused as a whole: the file still reads as the
    // version that runs, until it is put back.
    parts.write("hold.ts", &greet("hello"));
    parts.tell_of_a_change();
    told(&runtime, true).await;
    assert_eq!(workflows_of(&within(runtime.read()).await), [["hold@1"]]);
    // Only that file is held back: another file's change still runs, and the held one says why.
    let other = "workflow other 1 says done\n";
    // A file the folder's naming leaves out says so, instead of never running without a word.
    parts.write("my flow.ts", other);
    assert_eq!(within(runtime.save("other.ts", other)).await, taken());
    start(&runtime, "other", "o").await.unwrap();
    assert_eq!(
        summary(&within(runtime.read()).await),
        [("hold.ts", 1), ("other.ts", 0)]
    );
    let misnamed: Vec<Option<String>> = (within(runtime.read()).await.problems.into_iter())
        .map(|problem| problem.file)
        .collect();
    assert_eq!(misnamed, [Some("my flow.ts".to_owned())]);
    std::fs::remove_file(parts.at("my flow.ts")).unwrap();
    assert_eq!(within(runtime.remove("other.ts")).await, taken());
    parts.write("hold.ts", HOLD);
    parts.tell_of_a_change();
    told(&runtime, false).await;

    // A new file that passes is there from now on, and what it defines can be started.
    assert_eq!(
        within(runtime.save("greet.ts", &greet("hello"))).await,
        taken()
    );
    assert_eq!(
        std::fs::read_to_string(parts.at("greet.ts")).unwrap(),
        greet("hello")
    );
    let greeted = start(&runtime, "greet", "g").await.unwrap();
    let done = until(&runtime, &greeted, "completed").await;
    assert_eq!(done["result"], "hello");
    // The run that was waiting came through the reload and can still be let go.
    go(&runtime, &held).await.unwrap();
    let freed = until(&runtime, &held, "completed").await;
    assert_eq!(freed["result"], "go on");

    // Someone breaks a file outside the app: its last good version keeps running, and the other
    // files go on changing.
    parts.write("greet.ts", "T3.workflow(");
    parts.tell_of_a_change();
    told(&runtime, true).await;
    assert_eq!(
        summary(&within(runtime.read()).await),
        [("greet.ts", 1), ("hold.ts", 0)]
    );
    let still = start(&runtime, "greet", "g2").await.unwrap();
    assert_eq!(
        until(&runtime, &still, "completed").await["result"],
        "hello"
    );
    // And fixes it, saying something else.
    parts.write("greet.ts", &greet("hi"));
    parts.tell_of_a_change();
    told(&runtime, false).await;
    let fixed = start(&runtime, "greet", "g3").await.unwrap();
    assert_eq!(until(&runtime, &fixed, "completed").await["result"], "hi");
    // A file taken away takes its workflows with it.
    assert_eq!(within(runtime.remove("greet.ts")).await, taken());
    let gone = start(&runtime, "greet", "g4").await.unwrap_err();
    assert_eq!(gone.tag(), "WorkflowNotRegisteredError");
    // With no file left, nothing runs, and the runs that ended can still be read.
    assert_eq!(within(runtime.remove("hold.ts")).await, taken());
    assert_eq!(
        within(runtime.get(&held)).await.unwrap()["run"]["status"],
        "completed"
    );
    let listed: Vec<Value> = (within(runtime.list(None)).await.unwrap().into_iter())
        .map(|run| run["runId"].clone())
        .collect();
    assert!(listed.contains(&json!(held)));
    assert!(listed.contains(&json!(greeted)));
    within(runtime.close()).await;
}

#[tokio::test]
async fn a_folder_that_cannot_be_listed_keeps_its_workflows_and_is_looked_at_again_and_an_engine_that_cannot_start_leaves_the_last_one_running()
 {
    let (_home, parts) = setup();
    // No file events: only the runtime's own retry can pick up what changed.
    let runtime = parts.runtime().await;
    let revision = async || {
        let snapshot = within(runtime.watch().next()).await.unwrap();
        snapshot["definition"]["revision"].as_u64().unwrap_or(0)
    };
    parts.files.refuse.store(true, Ordering::SeqCst);
    // Written, but the folder could not be listed, so it is not said to run.
    let unlisted = within(runtime.save("greet.ts", &greet("hi"))).await;
    assert!(unlisted.changed);
    assert!(first_message(&unlisted).contains("could not be read"));
    // What was loaded stays, and greet is not taken in yet.
    assert_eq!(parts.engines.builds(), [["hold@1"]]);
    let before = revision().await;
    parts.files.refuse.store(false, Ordering::SeqCst);
    let mut snapshots = runtime.watch();
    parts.list_retry.add_permits(1);
    within(async {
        while let Some(snapshot) = snapshots.next().await {
            if snapshot["definition"]["revision"].as_u64() > Some(before) {
                return;
            }
        }
        panic!("the watch ended");
    })
    .await;
    assert_eq!(
        parts.engines.builds().last().unwrap(),
        &["greet@1", "hold@1"]
    );

    // A definition that passes the checks but takes the engine down at start changes nothing.
    parts.write("broken.ts", "workflow broken 1\n");
    let fell_back = within(runtime.save("greet.ts", &greet("hello"))).await;
    assert!(fell_back.changed);
    assert!(first_message(&fell_back).contains("did not start"));
    assert_eq!(
        parts.engines.builds()[1..],
        [["greet@1", "hold@1"], ["greet@1", "hold@1"]]
    );
    let snapshot = within(runtime.watch().next()).await.unwrap();
    assert!(
        snapshot["definition"]["problem"]
            .as_str()
            .unwrap_or("")
            .contains("did not start")
    );
    within(runtime.close()).await;
}

#[tokio::test]
async fn a_change_held_back_by_a_run_goes_in_once_that_run_ends_with_no_further_edit() {
    let (_home, parts) = setup();
    let real = Real::new();
    let runtime = real.runtime(&parts).await;
    let held = start(&runtime, "hold", "h").await.unwrap();
    until(&runtime, &held, "waiting").await;
    parts.write("hold.ts", &greet("hello"));
    parts.tell_of_a_change();
    told(&runtime, true).await;
    go(&runtime, &held).await.unwrap();
    until(&runtime, &held, "completed").await;
    // Nothing is told of the folder now: the held change goes in on its own.
    parts.held_retry.add_permits(1);
    told(&runtime, false).await;
    assert_eq!(workflows_of(&within(runtime.read()).await), [["greet@1"]]);
    within(runtime.close()).await;
}

#[tokio::test]
async fn a_reload_does_not_wait_for_an_agent_that_is_still_at_work_and_its_step_ends_with_the_turn()
{
    let (_home, parts) = setup();
    parts.write("helper.ts", "workflow helper 1\n");
    let real = Real::new();
    let runtime = real.runtime(&parts).await;
    let helped = start(&runtime, "helper", "a").await.unwrap();
    until(&runtime, &helped, "waiting").await;
    let waiter = tokio::spawn({
        let runtime = runtime.clone();
        let helped = helped.clone();
        async move { until(&runtime, &helped, "completed").await }
    });

    let saved = within(runtime.save("greet.ts", &greet("hello"))).await;
    assert!(saved.changed);
    assert_eq!(
        within(runtime.get(&helped)).await.unwrap()["run"]["status"],
        "waiting"
    );
    assert!(!waiter.is_finished());

    // The turn ends after the reload, and the new engine carries its result into the run.
    real.agents.answer.send_replace(Some(Ok(AgentResult {
        ending: "completed".to_owned(),
        detail: String::new(),
        reply: "all done".to_owned(),
        output: None,
        usage_limited: None,
        reset_at: None,
    })));
    within(runtime.sweep()).await.unwrap();
    let done = within(waiter).await.unwrap();
    assert_eq!(done["result"], "all done");
    within(runtime.close()).await;
}

#[tokio::test]
async fn workflows_are_off_until_turned_on_and_a_run_left_waiting_when_they_are_turned_off_goes_on_once_they_are_on_again()
 {
    let (_home, parts) = setup();
    parts.write("counted.ts", "# counted\n");
    let loads = || {
        (parts.loader.loaded.lock().unwrap().iter())
            .filter(|name| *name == "counted.ts")
            .count()
    };
    let real = Real::new();
    let settings = Arc::new(Settings {
        enabled: watch::Sender::new(false),
    });
    let layered = layer(LayerOptions {
        definitions_override: Some(parts.directory.clone()),
        workflows_dir: parts.at("unused"),
        sql: real.database.sql.clone(),
        settings: Arc::clone(&settings) as Arc<dyn LabsSettings>,
        services: idle_services(),
        loader: Arc::clone(&parts.loader) as Arc<dyn WorkflowDefinitionsLoader<Def>>,
        schemas: Arc::new(Schemas),
        hub: None,
        clock: real.clock(),
        sleep: Real::sleep(),
        zone: TimeZone::UTC,
    });
    let layered = within(layered).await;
    let gated = layered.gate.clone();
    // The setting is changed, and what the layer then does is waited for.
    let turn = async |on: bool| {
        settings.enabled.send_replace(on);
        within(async {
            while gated.list(None).await.is_ok() != on {
                tokio::task::yield_now().await;
            }
        })
        .await;
    };

    let off = start(&gated, "hold", "h").await.unwrap_err();
    assert_eq!(off.message(), OFF);
    assert_eq!(within(gated.list(None)).await.unwrap_err().message(), OFF);
    assert!(within(gated.read()).await.files.is_empty());
    assert_eq!(loads(), 0);

    turn(true).await;
    assert_eq!(loads(), 1);
    let held = start(&gated, "hold", "h").await.unwrap();
    until(&gated, &held, "waiting").await;

    turn(false).await;
    assert_eq!(go(&gated, &held).await.unwrap_err().message(), OFF);

    turn(true).await;
    go(&gated, &held).await.unwrap();
    let freed = until(&gated, &held, "completed").await;
    assert_eq!(freed["result"], "go on");
    within(layered.close()).await;
}

#[tokio::test]
async fn close_during_a_held_retry_leaves_the_engine_closed() {
    let (_home, parts) = setup();
    let runtime = parts.runtime().await;
    let held = start(&runtime, "hold", "h").await.unwrap();
    until(&runtime, &held, "waiting").await;
    parts.write("hold.ts", &greet("hello"));
    parts.tell_of_a_change();
    told(&runtime, true).await;
    go(&runtime, &held).await.unwrap();
    let building = Hold::new();
    *parts.engines.hold.lock().unwrap() = Some(Arc::clone(&building));
    parts.held_retry.add_permits(1);
    building.entered().await;

    let mut closing = Box::pin(runtime.close());
    assert!(futures::poll!(&mut closing).is_pending());
    building.release();
    within(closing).await;
    assert_eq!(parts.engines.closed(), [true, true]);
    let after = within(runtime.save("greet.ts", &greet("hi"))).await;
    assert_eq!(first_message(&after), OFF);
}

#[tokio::test]
async fn a_file_that_cannot_be_written_or_removed_says_what_node_says() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("gone").join("gone.ts");
    let at = path.display();
    let removed = DISK.remove(&path).await.unwrap_err();
    assert_eq!(
        removed.to_string(),
        format!(
            "NotFound: FileSystem.remove ({at}): ENOENT: no such file or directory, lstat '{at}'"
        )
    );
    let written = DISK.write_file_string(&path, "").await.unwrap_err();
    assert_eq!(
        written.to_string(),
        format!(
            "NotFound: FileSystem.writeFileString ({at}): ENOENT: no such file or directory, open '{at}'"
        )
    );
}

#[tokio::test]
async fn two_saves_at_once_run_one_after_the_other() {
    let (_home, parts) = setup();
    let runtime = parts.runtime().await;
    parts.loader.loaded.lock().unwrap().clear();
    let loading = Hold::new();
    *parts.loader.hold.lock().unwrap() = Some((".a.ts.check-".to_owned(), Arc::clone(&loading)));

    let mut first = runtime.save("a.ts", "workflow a 1 says a\n");
    let mut second = runtime.save("b.ts", "workflow b 1 says b\n");
    assert!(futures::poll!(&mut first).is_pending());
    assert!(futures::poll!(&mut second).is_pending());
    loading.entered().await;
    loading.release();
    let both = within(futures::future::join(first, second)).await;
    assert_eq!(both, (taken(), taken()));

    let loaded: Vec<String> = (parts.loader.loaded.lock().unwrap().iter())
        .map(|name| name.split(".check-").next().unwrap_or(name).to_owned())
        .collect();
    assert_eq!(loaded, [".a.ts", "a.ts", ".b.ts", "b.ts"]);
    within(runtime.close()).await;
}

#[tokio::test]
async fn a_dropped_save_still_completes_once_begun_and_leaves_callers_with_an_engine() {
    let (_home, parts) = setup();
    let runtime = parts.runtime().await;
    let building = Hold::new();
    *parts.engines.hold.lock().unwrap() = Some(Arc::clone(&building));
    let source = greet("hello");
    let mut save = runtime.save("greet.ts", &source);
    within(async {
        tokio::select! {
            _ = &mut save => panic!("the save ended while its engine was being built"),
            () = building.entered() => {}
        }
    })
    .await;
    drop(save);
    building.release();

    let greeted = start(&runtime, "greet", "g").await.unwrap();
    assert_eq!(
        until(&runtime, &greeted, "completed").await["result"],
        "hello"
    );
    assert_eq!(
        workflows_of(&within(runtime.read()).await),
        [["greet@1"], ["hold@1"]]
    );
    within(runtime.close()).await;
}

#[tokio::test]
async fn two_new_files_defining_the_same_workflow_keep_the_first_in_folder_order() {
    let (_home, parts) = setup();
    // The folder's order is `localeCompare`'s, in which `a` comes before `B`.
    parts.write("B.ts", "workflow twin 1 says second\n");
    parts.write("a.ts", "workflow twin 1 says first\n");
    let runtime = parts.runtime().await;

    let read = within(runtime.read()).await;
    let shown: Vec<(&str, Vec<String>)> = (read.files.iter())
        .map(|file| (file.name.as_str(), file.workflows.clone()))
        .collect();
    assert_eq!(
        shown,
        [
            ("B.ts", vec![]),
            ("a.ts", vec!["twin@1".to_owned()]),
            ("hold.ts", vec!["hold@1".to_owned()]),
        ]
    );
    assert_eq!(summary(&read), [("B.ts", 1), ("a.ts", 0), ("hold.ts", 0)]);
    assert_eq!(
        read.files[0].problems[0].message,
        "twin@1 is defined twice, in a.ts and B.ts. A workflow's name and version name one body."
    );
    let run = start(&runtime, "twin", "t").await.unwrap();
    assert_eq!(until(&runtime, &run, "completed").await["result"], "first");
    within(runtime.close()).await;
}
