#![allow(dead_code)]

//! Port of `apps/server/src/workflows/WorkflowEngine.ts`: the workflow service for one set of
//! definitions, with the run engine of `effect/workflow` under it. Only one may run against a
//! database.
//!
//! A definition's body, its steps and the rest of its code come in as [`EngineDefinition`].

mod calls;
pub(crate) mod cluster_rows;
#[cfg(test)]
mod cluster_rows_tests;
mod definition;
mod journal;
pub mod node_engine;
mod reader;
mod runs;
mod scope;
mod service;
mod sweep;
#[cfg(test)]
pub(crate) mod tests;
pub mod turns;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures::FutureExt;
use futures::future::BoxFuture;
use jiff::tz::TimeZone;
use ortres_orchestration::orchestrator::OutputSchemas;
use ortres_orchestration::run_output::rejection_text;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, TryAcquireError, watch};

use crate::milestones::milestone_hub::MilestoneHub;
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;
use crate::source_control::thread_pull_requests::{ThreadPullRequests, thread_pull_requests};
use crate::workflows::step_services::{
    EngineLink, EngineLinkCurrent, KeyValues, PoolTicket, layer_engine_link, layer_key_values,
};
use crate::workflows::workflow::ask_kinds::{DefinitionServices, RunHandler, engine_tag};
use crate::workflows::workflow::{Cause, text};
use crate::workflows::workflow_agents::WorkflowAgents;
use crate::workflows::workflow_forge::{WorkflowForge, unavailable};
use crate::workflows::workflow_runtime::{Definition, Engine, RunningEngine};
use crate::workflows::workflow_store::{self, RunRow};
use crate::workflows::workflows::{
    RunParent, StartOptions, StartResult, WorkflowError, WorkflowHookBusyError, WorkflowInputError,
    WorkflowNotRegisteredError, WorkflowRunNotFoundError, WorkflowsService,
};

pub use definition::{EngineDefinition, EngineTrigger};

use journal::Journal;
use reader::Reader;
use scope::Scope;

/// What a run made by the Node server is paused with: its journal cannot be read here.
const NOT_OUR_RUN: &str = "This run was started by the Node engine, whose journal this server cannot read. Cancel it and start it again.";

const DOWN: &str = "The workflow engine is not up.";

/// `ServerSettingsService.getSettings`'s `workflowSkippedRunsKept`; nothing when it cannot be read.
pub type SkippedRunsKept = Arc<dyn Fn() -> BoxFuture<'static, Option<i64>> + Send + Sync>;

/// `checkOutput` for the values that wake a wait. The error is what a person is told.
pub trait WaitSchemas: Send + Sync {
    fn check(&self, schema: Value, json: String) -> BoxFuture<'static, Result<(), String>>;
}

impl<T: OutputSchemas> WaitSchemas for T {
    fn check(&self, schema: Value, json: String) -> BoxFuture<'static, Result<(), String>> {
        let checked = self.check_output(&schema, &json).map(drop);
        std::future::ready(checked.map_err(|rejection| rejection_text(&rejection))).boxed()
    }
}

/// What the layer is provided with.
#[derive(Clone)]
pub struct EngineOptions {
    pub sql: SqlClient,
    pub clock: Clock,
    pub sleep: Sleep,
    /// The server's own, which times of day are read in.
    pub zone: TimeZone,
    pub hub: Option<MilestoneHub>,
    /// Without one, every call of it says it is not available.
    pub forge: Option<WorkflowForge>,
    pub agents: Arc<dyn WorkflowAgents>,
    /// `checkOutput`.
    pub schemas: Arc<dyn WaitSchemas>,
    pub skipped_runs_kept: Option<SkippedRunsKept>,
}

/// Why a call of the engine did not go through. TypeScript dies where the store breaks.
#[derive(Debug)]
enum Fault {
    Refused(WorkflowError),
    Broke(String),
}

impl Fault {
    fn message(&self) -> String {
        match self {
            Self::Refused(error) => error.message(),
            Self::Broke(message) => message.clone(),
        }
    }

    fn input(problem: impl Into<String>) -> Self {
        WorkflowInputError {
            problem: problem.into(),
        }
        .into()
    }
}

impl From<rusqlite::Error> for Fault {
    fn from(error: rusqlite::Error) -> Self {
        Self::Broke(error.to_string())
    }
}

macro_rules! refused_from {
    ($($error:ty),*) => {$(
        impl From<$error> for Fault {
            fn from(error: $error) -> Self {
                Self::Refused(error.into())
            }
        }
    )*};
}

refused_from!(
    WorkflowNotRegisteredError,
    WorkflowRunNotFoundError,
    WorkflowInputError,
    WorkflowHookBusyError
);

impl From<Fault> for WorkflowError {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Refused(error) => error,
            Fault::Broke(message) => WorkflowError::Broke(message),
        }
    }
}

impl From<Fault> for Cause {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Refused(error) => error.into(),
            Fault::Broke(message) => Cause::die(message),
        }
    }
}

type Done<T> = Result<T, Fault>;

/// What `start` is given: a value still to be read by the workflow's schema, or what a step
/// already wrote with it.
enum Payload {
    Raw(Value),
    Written(Result<Value, WorkflowInputError>),
}

/// A name held in a set for as long as this lives.
struct Held<'a> {
    set: &'a Mutex<HashSet<String>>,
    name: String,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        lock(self.set).remove(&self.name);
    }
}

fn hold<'a>(set: &'a Mutex<HashSet<String>>, name: &str) -> Option<Held<'a>> {
    lock(set).insert(name.to_owned()).then(|| Held {
        set,
        name: name.to_owned(),
    })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One definition as the engine keeps it.
struct Registered {
    name: String,
    version: f64,
    definition: Arc<dyn EngineDefinition>,
}

#[derive(Clone)]
struct Hook {
    hook_id: String,
    token: String,
    /// The definition that takes its requests.
    at: usize,
    name: String,
}

struct Core {
    reader: Arc<Reader>,
    handlers: HashMap<String, RunHandler>,
    key_values: KeyValues,
    link: EngineLink,
    journal: Journal,
    runs: runs::Runs,
    /// Activities apart: closing lets them end and keep their results.
    activities: Scope,
    forge: WorkflowForge,
    hosts: ThreadPullRequests,
    agents: Arc<dyn WorkflowAgents>,
    schemas: Arc<dyn WaitSchemas>,
    skipped_runs_kept: Option<SkippedRunsKept>,
    clock: Clock,
    zone: TimeZone,
    hooks: Vec<Hook>,
    hook_starts: Mutex<HashMap<String, Vec<i64>>>,
    /// Runs being resumed now: the sweep must not take them for paused.
    resuming: Mutex<HashSet<String>>,
    /// Agent turns being watched now, by run and wait.
    watching_turns: Mutex<HashSet<String>>,
    /// Cancelled runs being cleaned up.
    ending: Mutex<HashSet<String>>,
    /// Cancels under way, whose slow part the sweep must not take for one cut short.
    cancelling: Mutex<HashSet<String>>,
    looked_at: Mutex<HashMap<String, i64>>,
    /// Said once per engine.
    turned_down: Mutex<HashSet<String>>,
    no_checks_since: Mutex<HashMap<String, i64>>,
    /// Scheduled triggers whose next time cannot be written, warned about once.
    unrepresentable_schedules: Mutex<HashSet<String>>,
    /// Semaphores of each definition's named pools, by `engineTag:pool`.
    pools: HashMap<String, Arc<Semaphore>>,
    /// Runs whose body was cancelled, watched by steps waiting for a pool slot.
    cancelled_runs: Mutex<HashMap<String, watch::Sender<bool>>>,
}

impl std::ops::Deref for Core {
    type Target = Reader;

    fn deref(&self) -> &Reader {
        &self.reader
    }
}

/// `Workflows.executionId`: the first 16 bytes of a SHA-256, in hex.
fn execution_id(tag: &str, key: &str) -> String {
    let original = format!("{}:{tag}:{key}", tag.encode_utf16().count());
    let digest = Sha256::digest(original.as_bytes());
    let mut id = hex::encode(digest);
    id.truncate(32);
    id
}

impl Core {
    fn cancellation_watch(&self, run_id: &str) -> watch::Receiver<bool> {
        lock(&self.cancelled_runs)
            .entry(run_id.to_owned())
            .or_insert_with(|| watch::channel(false).0)
            .subscribe()
    }

    pub(super) fn mark_cancelled(&self, run_id: &str) {
        lock(&self.cancelled_runs)
            .entry(run_id.to_owned())
            .or_insert_with(|| watch::channel(false).0)
            .send_replace(true);
    }

    /// Takes a slot in one of the run's workflow pools, marking the run as waiting for a slot
    /// while none is free. A cancelled wait leaves nothing taken.
    pub(super) async fn acquire_pool(
        self: &Arc<Self>,
        tag: &str,
        run_id: &str,
        pool: &str,
    ) -> Result<PoolTicket, Cause> {
        let Some(semaphore) = self.pools.get(&format!("{tag}:{pool}")).cloned() else {
            return Err(Cause::die(format!(
                "A step names pool \"{pool}\", but workflow {tag} does not declare it."
            )));
        };
        let cancelled = self.cancellation_watch(run_id);
        if *cancelled.borrow() {
            return Err(Cause::die(DOWN));
        }
        let permit = match semaphore.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(TryAcquireError::NoPermits) => {
                let detail = format!("Waiting for a slot in pool \"{pool}\"");
                let _ = self
                    .store
                    .run_status(run_id, "waiting", Some(&detail))
                    .await;
                let mut cancelled = cancelled;
                let permit = tokio::select! {
                    biased;
                    acquired = semaphore.acquire_owned() => acquired.map_err(|_| Cause::die(DOWN))?,
                    _ = cancelled.wait_for(|cancelled| *cancelled) => return Err(Cause::die(DOWN)),
                };
                let _ = self.store.run_resumed(run_id).await;
                permit
            }
            Err(TryAcquireError::Closed) => return Err(Cause::die(DOWN)),
        };
        Ok(Box::new(permit) as PoolTicket)
    }

    fn latest(&self, name: &str) -> Option<usize> {
        (self.latest.iter().copied()).find(|&at| self.registered[at].name == name)
    }

    async fn start(
        self: &Arc<Self>,
        name: &str,
        input: Payload,
        options: &StartOptions,
    ) -> Done<StartResult> {
        // A parent written against one version of a child must not get another one's payload.
        let found = match options.version {
            None => self.latest(name),
            Some(version) => (self.registered.iter())
                .position(|one| one.name == name && one.version == version as f64),
        };
        let Some(found) = found.map(|at| &self.registered[at]) else {
            return Err(WorkflowNotRegisteredError {
                workflow: name.to_owned(),
                version: options.version,
            }
            .into());
        };
        let tag = engine_tag(&found.name, found.version);
        let key = &options.idempotency_key;
        let parent = options.parent.as_ref();
        let earlier = self.store.run_by_key(name, key).await?;
        // An ended run's journal may be pruned, so executing it again would start the work over.
        if let Some(earlier) = &earlier
            && (earlier.engine_tag != tag || earlier.ended_at.is_some())
        {
            return self.other(name, earlier, parent).await;
        }
        let input = match input {
            Payload::Written(written) => written?,
            Payload::Raw(value) => {
                let encoded = found.definition.encode_payload(value).await;
                encoded.map_err(|problem| {
                    Fault::input(format!(
                        "The payload does not fit workflow {name}: {problem}"
                    ))
                })?
            }
        };
        // The row is written first, with who waits for it: the run's own first step writes the
        // same row without that, and whichever write lands first is the one that stays.
        let run_id = execution_id(&tag, key);
        self.store
            .run_started(&workflow_store::RunStarted {
                run_id: run_id.clone(),
                workflow: found.name.clone(),
                version: found.version,
                engine_tag: tag,
                idempotency_key: key.clone(),
                input: input.clone(),
                parent: parent.cloned(),
            })
            .await?;
        // The key is unique, so the row holding it is the run, even one another version started.
        if let Some(holder) = self.store.run_by_key(name, key).await?
            && holder.run_id != run_id
        {
            return self.other(name, &holder, parent).await;
        }
        runs::execute(self, &found.name, found.version, &run_id, key, &input).await?;
        if let Some(parent) = parent {
            // The key named a run that someone else started: it would never tell this parent.
            let row = self.store.run(&run_id).await?;
            if !row.is_some_and(|row| invoked_by(&row, parent)) {
                return Err(started_otherwise(&run_id, name));
            }
        }
        Ok(StartResult { run_id })
    }

    /// The run already started under this key.
    async fn other(
        self: &Arc<Self>,
        name: &str,
        earlier: &RunRow,
        parent: Option<&RunParent>,
    ) -> Done<StartResult> {
        if parent.is_some_and(|parent| !invoked_by(earlier, parent)) {
            return Err(started_otherwise(&earlier.run_id, name));
        }
        // A start cut off between its row and the engine left a run nothing executes. Executing
        // one the engine has is a no-op.
        if earlier.ended_at.is_none()
            && let Some(its) = self.definition_of(&earlier.engine_tag)
            && let Some(input) = &earlier.input_json
        {
            let input = workflow_store::json_value(input)?;
            runs::execute(
                self,
                &its.name,
                its.version,
                &earlier.run_id,
                &earlier.idempotency_key,
                &input,
            )
            .await?;
        }
        Ok(StartResult {
            run_id: earlier.run_id.clone(),
        })
    }
}

fn invoked_by(row: &RunRow, parent: &RunParent) -> bool {
    row.parent_run_id.as_deref() == Some(&parent.run_id)
        && row.parent_wait.as_deref() == Some(&parent.wait)
}

fn started_otherwise(run_id: &str, name: &str) -> Fault {
    Fault::input(format!(
        "Run {run_id} of {name} was started by something else under this key, so it cannot be invoked. Give the invoke a key of its own."
    ))
}

/// What steps and bodies call the engine through, for as long as it is there.
fn link_of(core: &Weak<Core>) -> EngineLinkCurrent {
    macro_rules! linked {
        (|$core:ident, $($arg:ident),*| $body:expr) => {{
            let weak = Weak::clone(core);
            Arc::new(move |$($arg),*| {
                let weak = Weak::clone(&weak);
                async move {
                    let Some($core) = weak.upgrade().filter(|core| !core.scope.is_closed()) else {
                        return Err(Cause::die(DOWN));
                    };
                    $body
                }
                .boxed()
            })
        }};
    }
    EngineLinkCurrent {
        signal: linked!(|core, address, value, options| Ok(core
            .signal(address, value, options)
            .await?)),
        signal_all: linked!(|core, address, value| Ok(core.signal_all(address, value).await?)),
        start: linked!(|core, name, input, options| {
            let name: String = name;
            Ok(core.start(&name, Payload::Written(input), &options).await?)
        }),
        cancel: linked!(|core, run_id, reason| {
            let (run_id, reason): (String, String) = (run_id, reason);
            Ok(core.cancel(&run_id, Some(&reason)).await?)
        }),
        list: linked!(|core, filter| Ok(core.summaries_of(&filter).await?)),
        ended: linked!(|core, run_id| {
            let run_id: String = run_id;
            Ok(core.ended(&run_id).await?)
        }),
        watch_turn: linked!(|core, run_id, wait| {
            let (run_id, wait): (String, String) = (run_id, wait);
            Ok(core.watch_turn(&run_id, &wait).await?)
        }),
        pool: {
            let weak = Weak::clone(core);
            Arc::new(move |tag: String, run_id: String, pool: String| {
                let weak = Weak::clone(&weak);
                async move {
                    let Some(core) = weak.upgrade().filter(|core| !core.scope.is_closed()) else {
                        return Err(Cause::die(DOWN));
                    };
                    core.acquire_pool(&tag, &run_id, &pool).await
                }
                .boxed()
            })
        },
    }
}

/// `make`. Everything that can fail comes before anything is left running.
async fn make(
    options: EngineOptions,
    registered: Vec<Registered>,
    before_ids: Option<Vec<String>>,
) -> Done<Arc<Core>> {
    let EngineOptions {
        sql,
        clock,
        sleep,
        zone,
        hub,
        forge,
        agents,
        schemas,
        skipped_runs_kept,
    } = options;
    let journal = Journal::open(sql.clone()).await?;
    let store = workflow_store::make(sql.clone(), Arc::clone(&clock), hub);
    let key_values = layer_key_values(sql, Arc::clone(&clock));
    let link = layer_engine_link();
    let reader = Arc::new(Reader::new(registered, store.clone(), Arc::clone(&sleep)));
    let (registered, latest) = (&reader.registered, &reader.latest);
    let services = DefinitionServices {
        store: store.clone(),
        key_values: key_values.clone(),
        link: link.clone(),
        forge: forge.clone(),
        clock: Arc::clone(&clock),
        sleep: Arc::clone(&sleep),
    };
    let mut handlers = HashMap::new();
    for one in registered {
        let tag = engine_tag(&one.name, one.version);
        handlers.insert(tag, one.definition.layer(services.clone()));
    }
    let mut pools = HashMap::new();
    for one in registered {
        let tag = engine_tag(&one.name, one.version);
        for (pool, slots) in one.definition.pools() {
            pools.insert(format!("{tag}:{pool}"), Arc::new(Semaphore::new(slots)));
        }
    }
    let kept: Vec<String> = latest
        .iter()
        .flat_map(|&at| {
            let one = &registered[at];
            one.definition
                .triggers()
                .into_iter()
                .filter_map(|trigger| Some(format!("{}/{}", one.name, trigger.id()?)))
        })
        .collect();
    // A schedule taken out and put back is new again: its first run is one interval away. While a
    // file is missing, a saved trigger may be its own, so only what ran before is known to be out.
    match before_ids {
        None => store.triggers_keep(&kept).await?,
        Some(before) if !before.is_empty() => {
            let current: HashSet<&String> = kept.iter().collect();
            let out: HashSet<String> = before
                .into_iter()
                .filter(|id| !current.contains(id))
                .collect();
            if !out.is_empty() {
                let saved = store.trigger_ids().await?;
                let keep: Vec<String> = saved.into_iter().filter(|id| !out.contains(id)).collect();
                store.triggers_keep(&keep).await?;
            }
        }
        Some(_) => {}
    }
    let mut hooks = Vec::new();
    for &at in latest {
        let one = &registered[at];
        for trigger in one.definition.triggers() {
            let EngineTrigger::Webhook { name } = trigger else {
                continue;
            };
            let hook_id = crate::workflows::workflows::hook_id(&one.name, &name);
            let fresh = uuid::Uuid::new_v4().to_string();
            let token = store.hook_token(&hook_id, &fresh).await?;
            hooks.push(Hook {
                hook_id,
                token,
                at,
                name,
            });
        }
    }
    let serves = !registered.is_empty();
    let (mut to_go_on, mut strays, mut unstarted) = (Vec::new(), Vec::new(), Vec::new());
    if serves {
        strays = journal.strays().await?;
        to_go_on = journal.to_go_on().await?;
        unstarted = journal.unstarted().await?;
    }
    let core = Arc::new(Core {
        reader: Arc::clone(&reader),
        handlers,
        key_values,
        link,
        journal,
        runs: runs::Runs::default(),
        activities: Scope::default(),
        forge: forge.unwrap_or_else(unavailable),
        hosts: thread_pull_requests().map_err(|error| Fault::Broke(error.to_string()))?,
        agents,
        schemas,
        skipped_runs_kept,
        clock,
        zone,
        hooks,
        hook_starts: Mutex::default(),
        resuming: Mutex::default(),
        watching_turns: Mutex::default(),
        ending: Mutex::default(),
        cancelling: Mutex::default(),
        looked_at: Mutex::default(),
        turned_down: Mutex::default(),
        no_checks_since: Mutex::default(),
        unrepresentable_schedules: Mutex::default(),
        pools,
        cancelled_runs: Mutex::default(),
    });
    for run_id in strays {
        core.store
            .run_paused(&run_id, NOT_OUR_RUN, Some(true))
            .await?;
    }
    // Steps were registered before this engine existed; now they can reach it.
    core.link.set_current(Some(link_of(&Arc::downgrade(&core))));
    for run_id in to_go_on {
        runs::kick(&core, &run_id);
    }
    // Runs that did no step yet and are not in the journal: Node runs their body again too.
    for run_id in unstarted {
        if let Some(row) = core.store.run(&run_id).await? {
            start_over(&core, &row).await?;
        }
    }
    if serves {
        sweep::every(&core);
    }
    Ok(core)
}

/// Executes a run from the start with the input its row holds.
async fn start_over(core: &Arc<Core>, row: &RunRow) -> Done<()> {
    let Some(input) = &row.input_json else {
        return Ok(());
    };
    let input = workflow_store::json_value(input)?;
    runs::execute(
        core,
        &row.workflow,
        row.version,
        &row.run_id,
        &row.idempotency_key,
        &input,
    )
    .await?;
    Ok(())
}

/// `layer`.
pub struct WorkflowEngine {
    options: EngineOptions,
}

/// `layer`: build it with a set of definitions.
pub fn layer(options: EngineOptions) -> WorkflowEngine {
    WorkflowEngine { options }
}

impl<D: Definition + EngineDefinition> Engine<D> for WorkflowEngine {
    fn build(
        &self,
        definitions: Vec<D>,
        before: Option<Vec<D>>,
    ) -> BoxFuture<'static, Result<Arc<dyn RunningEngine>, String>> {
        let options = self.options.clone();
        let before_ids = before.map(|definitions| {
            let mut latest: HashMap<String, (f64, Vec<String>)> = HashMap::new();
            for definition in definitions {
                let name = definition.name().to_owned();
                let version = definition.version();
                if latest.get(&name).is_none_or(|(known, _)| version > *known) {
                    let ids = (definition.triggers().into_iter())
                        .filter_map(|trigger| trigger.id().map(|id| format!("{name}/{id}")))
                        .collect();
                    latest.insert(name, (version, ids));
                }
            }
            (latest.into_values())
                .flat_map(|(_, ids)| ids)
                .collect::<Vec<_>>()
        });
        let definitions = definitions
            .into_iter()
            .map(|definition| Registered {
                name: definition.name().to_owned(),
                version: definition.version(),
                definition: Arc::new(definition),
            })
            .collect();
        async move {
            let core = make(options, definitions, before_ids)
                .await
                .map_err(|fault| text(&Cause::die(fault.message())))?;
            Ok(Arc::new(Built { core }) as Arc<dyn RunningEngine>)
        }
        .boxed()
    }
}

/// The cluster's `entityTerminationTimeout`: how long `close` waits for activities under way.
const TERMINATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// A built engine and its scope. Dropping it ends everything at once; `close` waits for the
/// activities.
struct Built {
    core: Arc<Core>,
}

impl RunningEngine for Built {
    fn service(&self) -> Arc<dyn WorkflowsService> {
        Arc::new(service::Service::new(Arc::clone(&self.core)))
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        let core = Arc::clone(&self.core);
        async move {
            core.link.set_current(None);
            // Drivers, timers and the sweep first, so no activity starts from here on.
            core.scope.close().await;
            let given_up = (core.sleep)(TERMINATION_TIMEOUT);
            core.activities.drain(given_up).await;
        }
        .boxed()
    }
}

impl Drop for Built {
    fn drop(&mut self) {
        self.core.link.set_current(None);
        self.core.scope.abort();
        self.core.activities.abort();
    }
}
