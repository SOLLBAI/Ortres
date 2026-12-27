//! `gate` and `layer`: workflows behind the Labs switch.

use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream};
use jiff::tz::TimeZone;
use ortres_orchestration::orchestrator::OutputSchemas;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::AbortHandle;

use super::super::workflow_agent_links::PeerCalls;
use super::super::workflow_agent_threads::{self, WorkflowAgentThreadsServices};
use super::super::workflow_engine::{self, EngineDefinition, EngineOptions, SkippedRunsKept};
use super::super::workflows::{
    Delivery, ListFilter, OFF, Reply, RunPredicate, SignalAddress, SignalOptions, SignalOutcome,
    StartOptions, StartResult, StoredValue, UnfinishedRun, WorkflowsService, off,
};
use super::problems::is_definition_file;
use super::{
    DEFINITIONS_OVERRIDE, Definition, DiskFiles, Kept, Runtime, RuntimeOptions,
    WorkflowDefinitionChangeResult, WorkflowDefinitionFiles, WorkflowDefinitionProblem,
    WorkflowDefinitions, WorkflowDefinitionsLoader, make,
};
use crate::milestones::milestone_hub::MilestoneHub;
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;

/// `Context<Workflows | WorkflowDefinitions>`, with the end of the scope it was made in.
#[derive(Clone)]
pub struct Context {
    pub workflows: Arc<dyn WorkflowsService>,
    pub definitions: Arc<dyn WorkflowDefinitions>,
    pub close: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

impl<D: Definition> From<Runtime<D>> for Context {
    fn from(runtime: Runtime<D>) -> Self {
        let closing = runtime.clone();
        Self {
            workflows: Arc::new(runtime.clone()),
            definitions: Arc::new(runtime),
            close: Arc::new(move || {
                let runtime = closing.clone();
                async move { runtime.close().await }.boxed()
            }),
        }
    }
}

/// `runtime`: run it in a scope of its own. An error is why workflows did not start.
pub type MakeRuntime = Arc<dyn Fn() -> BoxFuture<'static, Result<Context, String>> + Send + Sync>;

struct OffDefinitions {
    directory: String,
    single: bool,
}

fn off_change() -> WorkflowDefinitionChangeResult {
    WorkflowDefinitionChangeResult {
        changed: false,
        problems: vec![WorkflowDefinitionProblem::new(OFF)],
    }
}

impl WorkflowDefinitions for OffDefinitions {
    fn read<'a>(&'a self) -> BoxFuture<'a, WorkflowDefinitionFiles> {
        std::future::ready(WorkflowDefinitionFiles {
            directory: self.directory.clone(),
            single: self.single,
            files: Vec::new(),
            problems: vec![WorkflowDefinitionProblem::new(OFF)],
            revision: 0,
            problem: None,
        })
        .boxed()
    }

    fn save<'a>(
        &'a self,
        _name: &'a str,
        _source: &'a str,
    ) -> BoxFuture<'a, WorkflowDefinitionChangeResult> {
        std::future::ready(off_change()).boxed()
    }

    fn remove<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, WorkflowDefinitionChangeResult> {
        std::future::ready(off_change()).boxed()
    }
}

struct Inner {
    runtime: MakeRuntime,
    off: Context,
    /// The runtime that is on. Held for a whole turn.
    scope: Arc<tokio::sync::Mutex<Option<Context>>>,
    /// `None` while turning.
    ready: watch::Sender<Option<Context>>,
    turns: watch::Sender<u64>,
}

/// Once `ready` is replaced it must be settled, or every caller waits on it for good.
struct Settle<'a>(&'a Inner);

impl Drop for Settle<'_> {
    fn drop(&mut self) {
        self.0.ready.send_if_modified(|ready| {
            let unsettled = ready.is_none();
            if unsettled {
                *ready = Some(self.0.off.clone());
            }
            unsettled
        });
    }
}

/// While off, `runtime` is not run: no definition file loads and no engine runs, and every request
/// is refused. Turning on runs it, which turning off closes; runs stay stored and go on once it is
/// on again. It is both `Workflows` and `WorkflowDefinitions`.
#[derive(Clone)]
pub struct Gate(Arc<Inner>);

/// `where` is as for `make`.
pub fn gate(runtime: MakeRuntime, target: PathBuf) -> Gate {
    let target = std::path::absolute(&target).unwrap_or(target);
    let single =
        (target.file_name()).is_some_and(|name| is_definition_file(&name.to_string_lossy()));
    let directory = match target.parent() {
        Some(parent) if single => parent.to_path_buf(),
        _ => target.clone(),
    };
    let off_context = Context {
        workflows: Arc::new(off()),
        definitions: Arc::new(OffDefinitions {
            directory: directory.to_string_lossy().into_owned(),
            single,
        }),
        close: Arc::new(|| std::future::ready(()).boxed()),
    };
    Gate(Arc::new(Inner {
        runtime,
        ready: watch::Sender::new(Some(off_context.clone())),
        off: off_context,
        scope: Arc::default(),
        turns: watch::Sender::new(0),
    }))
}

impl Inner {
    async fn live(&self) -> Context {
        let mut ready = self.ready.subscribe();
        match ready.wait_for(Option::is_some).await {
            Ok(context) => context.clone().unwrap_or_else(|| self.off.clone()),
            // The sender is part of `self`, so it outlives this wait.
            Err(_) => self.off.clone(),
        }
    }

    async fn workflows(&self) -> Arc<dyn WorkflowsService> {
        self.live().await.workflows
    }

    async fn definitions(&self) -> Arc<dyn WorkflowDefinitions> {
        self.live().await.definitions
    }
}

impl Gate {
    pub async fn turn(&self, on: bool) {
        let mut scope = Arc::clone(&self.0.scope).lock_owned().await;
        let inner = Arc::clone(&self.0);
        // Once begun a turn runs to its end, whatever becomes of its caller.
        let turned = tokio::spawn(async move {
            if on == scope.is_some() {
                return;
            }
            inner.ready.send_replace(None);
            let _settle = Settle(&inner);
            if let Some(open) = scope.take() {
                (open.close)().await;
            }
            if on {
                match (inner.runtime)().await {
                    Ok(context) => {
                        *scope = Some(context.clone());
                        inner.ready.send_replace(Some(context));
                    }
                    Err(cause) => eprintln!("Workflows did not start cause={cause}"),
                }
            }
            if scope.is_none() {
                inner.ready.send_replace(Some(inner.off.clone()));
            }
            inner.turns.send_modify(|turns| *turns += 1);
            eprintln!(
                "Workflows are {}",
                if scope.is_none() { "off" } else { "on" }
            );
        });
        if let Err(error) = turned.await {
            eprintln!("Workflows did not start cause={error}");
        }
    }

    /// The end of the scope `gate` ran in.
    pub async fn close(&self) {
        self.turn(false).await;
    }

    /// `layer`'s `gated.turn` over the setting and then over every change of it.
    pub async fn follow(&self, enabled: bool, mut changes: BoxStream<'static, bool>) {
        self.turn(enabled).await;
        while let Some(enabled) = changes.next().await {
            self.turn(enabled).await;
        }
    }

    /// A watcher outlives a turn: each one hands it the next service's stream.
    fn followed(
        &self,
        pick: fn(&dyn WorkflowsService) -> BoxStream<'static, Value>,
    ) -> BoxStream<'static, Value> {
        let turns = self.0.turns.subscribe();
        stream::unfold(
            (Arc::clone(&self.0), turns, None),
            move |(inner, mut turns, mut on)| async move {
                loop {
                    let Some(values) = on.as_mut() else {
                        turns.borrow_and_update();
                        let service = tokio::select! {
                            biased;
                            Ok(()) = turns.changed() => continue,
                            service = inner.workflows() => service,
                        };
                        on = Some(Some(pick(service.as_ref())));
                        continue;
                    };
                    let next = async {
                        match values.as_mut() {
                            Some(values) => values.next().await,
                            None => std::future::pending().await,
                        }
                    };
                    tokio::select! {
                        biased;
                        changed = turns.changed() => {
                            changed.ok()?;
                            on = None;
                        }
                        value = next => match value {
                            Some(value) => return Some((value, (inner, turns, on))),
                            None => *values = None,
                        },
                    }
                }
            },
        )
        .boxed()
    }
}

macro_rules! forward {
    ($($name:ident($($arg:ident: $type:ty),*) -> $output:ty;)*) => {
        $(
            fn $name<'a>(&'a self, $($arg: $type),*) -> $output {
                async move { self.0.workflows().await.$name($($arg),*).await }.boxed()
            }
        )*
    };
}

impl WorkflowsService for Gate {
    forward! {
        start(workflow: &'a str, input: Value, options: StartOptions) -> Reply<'a, StartResult>;
        signal(address: SignalAddress, value: Value, options: SignalOptions) -> Reply<'a, SignalOutcome>;
        answer(run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()>;
        resume(run_id: &'a str) -> Reply<'a, ()>;
        cancel(run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()>;
        get(run_id: &'a str) -> Reply<'a, Value>;
        list(filter: Option<ListFilter>) -> Reply<'a, Vec<Value>>;
        questions() -> Reply<'a, Vec<Value>>;
        unfinished() -> BoxFuture<'a, Vec<UnfinishedRun>>;
        hooks() -> Reply<'a, Vec<Value>>;
        deliver(delivery: Delivery) -> Reply<'a, Option<StartResult>>;
        stored(prefix: &'a str) -> Reply<'a, Vec<StoredValue>>;
        store_set(key: &'a str, value: Value) -> Reply<'a, ()>;
        store_delete(key: &'a str) -> Reply<'a, ()>;
        sweep() -> Reply<'a, ()>;
    }

    fn wait_for<'a>(&'a self, run_id: &'a str, done: RunPredicate) -> Reply<'a, Value> {
        async move {
            // Off, nothing changes a run; a wait goes on once workflows are on again.
            loop {
                let mut turns = self.0.turns.subscribe();
                let service = self.0.workflows().await;
                tokio::select! {
                    biased;
                    waited = service.wait_for(run_id, Arc::clone(&done)) => return waited,
                    Ok(()) = turns.changed() => {}
                }
            }
        }
        .boxed()
    }

    fn watch(&self) -> BoxStream<'static, Value> {
        self.followed(|service| service.watch())
    }

    fn counts(&self) -> BoxStream<'static, Value> {
        self.followed(|service| service.counts())
    }
}

impl WorkflowDefinitions for Gate {
    fn read<'a>(&'a self) -> BoxFuture<'a, WorkflowDefinitionFiles> {
        async move { self.0.definitions().await.read().await }.boxed()
    }

    fn save<'a>(
        &'a self,
        name: &'a str,
        source: &'a str,
    ) -> BoxFuture<'a, WorkflowDefinitionChangeResult> {
        async move { self.0.definitions().await.save(name, source).await }.boxed()
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, WorkflowDefinitionChangeResult> {
        async move { self.0.definitions().await.remove(name).await }.boxed()
    }
}

/// The members of `ServerSettingsService` that [`layer`] reads.
pub trait LabsSettings: Send + Sync {
    /// `getSettings`: the decoded `ServerSettings`.
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, String>>;
    /// `subscribeChanges`: every change after this resolves is queued.
    fn subscribe_changes(&self) -> BoxFuture<'_, BoxStream<'static, ()>>;
}

/// `definitionsOverride`.
pub fn definitions_override() -> Option<PathBuf> {
    std::env::var_os(DEFINITIONS_OVERRIDE).map(PathBuf::from)
}

/// What `layer` takes from its context.
pub struct LayerOptions<D, P> {
    /// [`definitions_override`].
    pub definitions_override: Option<PathBuf>,
    /// `ServerConfig.workflowsDir`.
    pub workflows_dir: PathBuf,
    pub sql: SqlClient,
    pub settings: Arc<dyn LabsSettings>,
    /// What `WorkflowAgentThreads.layer` takes. Its forge is the engine's too.
    pub services: WorkflowAgentThreadsServices<P>,
    pub loader: Arc<dyn WorkflowDefinitionsLoader<D>>,
    pub schemas: Arc<dyn OutputSchemas>,
    pub hub: Option<MilestoneHub>,
    pub clock: Clock,
    pub sleep: Sleep,
    pub zone: TimeZone,
}

/// The `Workflows` and `WorkflowDefinitions` of [`layer`], with the end of its scope.
pub struct WorkflowLayer {
    pub gate: Gate,
    following: AbortHandle,
}

impl WorkflowLayer {
    pub async fn close(&self) {
        self.following.abort();
        self.gate.close().await;
    }
}

impl Drop for WorkflowLayer {
    fn drop(&mut self) {
        self.following.abort();
    }
}

async fn setting(settings: &dyn LabsSettings, key: &str) -> Option<Value> {
    settings.get_settings().await.ok()?.get(key).cloned()
}

async fn workflows_enabled(settings: &dyn LabsSettings) -> Option<bool> {
    let settings = settings.get_settings().await.ok()?;
    Some(settings.get("workflowsEnabled").and_then(Value::as_bool) == Some(true))
}

/// The workflow service for this server, and its definition files: those in the `workflows`
/// folder of the T3 home, or wherever `ORTRES_WORKFLOWS` points instead. A file that does not
/// load is reported and never stops the server. Nothing runs until `workflowsEnabled` is on.
pub async fn layer<D, P>(options: LayerOptions<D, P>) -> WorkflowLayer
where
    D: Definition + EngineDefinition,
    P: PeerCalls + Send + Sync + 'static,
{
    let LayerOptions {
        definitions_override,
        workflows_dir,
        sql,
        settings,
        services,
        loader,
        schemas,
        hub,
        clock,
        sleep,
        zone,
    } = options;
    let target = definitions_override.unwrap_or(workflows_dir);
    let changes = settings.subscribe_changes().await;
    let skipped_runs_kept: SkippedRunsKept = {
        let settings = Arc::clone(&settings);
        Arc::new(move || {
            let settings = Arc::clone(&settings);
            async move {
                let kept = setting(settings.as_ref(), "workflowSkippedRunsKept").await;
                kept.and_then(|kept| kept.as_i64())
            }
            .boxed()
        })
    };
    let forge = services.forge.clone();
    let engine = Arc::new(workflow_engine::layer(EngineOptions {
        sql: sql.clone(),
        clock,
        sleep: Arc::clone(&sleep),
        zone,
        hub,
        forge: Some(forge),
        agents: Arc::new(workflow_agent_threads::make(services)),
        schemas,
        skipped_runs_kept: Some(skipped_runs_kept),
    }));
    let kept: Kept = Arc::new(move || {
        let sql = sql.clone();
        async move {
            let rows = sql.run(|connection| {
                connection.query_row("SELECT EXISTS(SELECT 1 FROM workflow_runs)", [], |row| {
                    row.get::<_, bool>(0)
                })
            });
            rows.await.unwrap_or(true)
        }
        .boxed()
    });
    let runtime: MakeRuntime = {
        let target = target.clone();
        Arc::new(move || {
            let options = RuntimeOptions {
                target: target.clone(),
                files: Arc::new(DiskFiles),
                loader: Arc::clone(&loader),
                engine: engine.clone(),
                kept: Arc::clone(&kept),
                sleep: Arc::clone(&sleep),
            };
            async move { Ok(Context::from(make(options).await)) }.boxed()
        })
    };
    let gated = gate(runtime, target);
    let enabled = workflows_enabled(settings.as_ref()).await.unwrap_or(false);
    gated.turn(enabled).await;
    let changes = changes
        .filter_map(move |()| {
            let settings = Arc::clone(&settings);
            async move { workflows_enabled(settings.as_ref()).await }
        })
        .boxed();
    let following = {
        let gated = gated.clone();
        tokio::spawn(async move { gated.follow(enabled, changes).await }).abort_handle()
    };
    WorkflowLayer {
        gate: gated,
        following,
    }
}
