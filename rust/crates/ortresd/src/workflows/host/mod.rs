//! The one `Workflows` and `WorkflowDefinitions` of a server that `ortresd` started, for its
//! clients and for Node (apps/server/src/ortresd/OrtresdWorkflows.ts) alike. Definitions are
//! TypeScript, so Node loads them and runs their code. Runs start threads, so whoever runs the
//! threads executes and writes the runs: Node, or this process with the orchestrator on.

pub mod bodies;
pub mod remote;
mod store_calls;
pub mod wire;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use futures::{FutureExt, future, stream};
use jiff::tz::TimeZone;
use ortres_forge::node_calls::NodeCalls;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{OnceCell, watch};

use self::bodies::{Bodies, NodeForge, NodeSchemas, RemoteAgents};
use self::remote::{RemoteDefinition, RemoteLoader};
use crate::milestones::milestone_hub::{self, MilestoneHub};
use crate::owned_tables::OwnedTables;
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;
use crate::workflows::workflow_engine::node_engine::{NodeEngine, RunFeed};
use crate::workflows::workflow_engine::{self, EngineOptions};
use crate::workflows::workflow_forge;
use crate::workflows::workflow_runtime::{
    Context, DiskFiles, Engine, Gate, Kept, MakeRuntime, RuntimeOptions, WorkflowDefinitions, gate,
    make,
};
use crate::workflows::workflows::WorkflowsService;

const ANSWER: Duration = Duration::from_secs(30);

pub static WORKFLOWS: Host = Host {
    hosted: OnceCell::const_new(),
};

#[derive(Clone)]
pub struct Hosted {
    pub gate: Gate,
    runtime: Handle,
    feed: RunFeed,
    bodies: Arc<Bodies>,
    ours: bool,
    /// Whether workflows were first turned as the setting says.
    ready: watch::Receiver<bool>,
}

impl Hosted {
    /// Runs `work` to its end on the service's thread, also when the caller goes away.
    pub async fn run<T, F>(&self, work: impl FnOnce(Gate) -> F) -> Result<T, Failure>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let running = self.runtime.spawn(work(self.gate.clone()));
        running.await.map_err(|error| died(&error.to_string()))
    }
}

fn died(message: &str) -> Failure {
    Failure::Die(json!(message))
}

pub struct Host {
    hosted: OnceCell<Hosted>,
}

struct Activation {
    target: PathBuf,
    enabled: bool,
    /// Whether this process runs the threads, and so the runs.
    ours: bool,
}

impl Activation {
    fn read(payload: &Value) -> Option<Self> {
        Some(Self {
            target: PathBuf::from(payload["target"].as_str()?),
            enabled: payload["enabled"].as_bool()?,
            ours: payload["threadsOwner"].as_str()? == "ortresd",
        })
    }
}

impl Host {
    /// `None` until Node asked: a client's request is Node's to answer until then.
    pub fn get(&self) -> Option<Hosted> {
        self.hosted
            .get()
            .filter(|hosted| *hosted.ready.borrow())
            .cloned()
    }

    async fn activate(
        &self,
        tables: &OwnedTables,
        node: Arc<NodeCalls>,
        activation: Activation,
    ) -> Result<(), Failure> {
        let hosted = self.hosted.get_or_try_init(|| async {
            let sql = tables.connect().await?;
            start(sql, node, activation).await
        });
        let mut ready = hosted.await?.ready.clone();
        let turned = ready.wait_for(|ready| *ready).await;
        turned
            .map(drop)
            .map_err(|_| died("Workflows did not start in ortresd"))
    }

    /// Ends this process's engine while the threads are still there; its runs go on after the next start.
    pub async fn close(&self) {
        if let Some(hosted) = self.hosted.get().filter(|hosted| hosted.ours) {
            let _ = hosted.run(async move |gate: Gate| gate.close().await).await;
        }
    }
}

async fn start(
    sql: SqlClient,
    node: Arc<NodeCalls>,
    activation: Activation,
) -> Result<Hosted, Failure> {
    let (started, starts) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new().name("workflows".to_owned());
    let spawned = thread.spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build();
        let runtime = match runtime {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::error!(%error, "Could not start the workflow thread");
                return;
            }
        };
        runtime.block_on(async move {
            let (enabled, ours) = (activation.enabled, activation.ours);
            let bodies = Bodies::new(Arc::clone(&node));
            let feed = RunFeed::default();
            let (turned, ready) = watch::channel(false);
            let gate = open(sql, node, activation, Arc::clone(&bodies), feed.clone());
            let hosted = Hosted {
                gate: gate.clone(),
                runtime: Handle::current(),
                feed,
                bodies,
                ours,
                ready,
            };
            if started.send(hosted).is_err() {
                return;
            }
            gate.turn(enabled).await;
            turned.send_replace(true);
            future::pending::<()>().await;
        });
    });
    spawned.map_err(|error| died(&error.to_string()))?;
    starts.await.map_err(|error| died(&error.to_string()))
}

fn open(
    sql: SqlClient,
    node: Arc<NodeCalls>,
    activation: Activation,
    bodies: Arc<Bodies>,
    feed: RunFeed,
) -> Gate {
    let clock: Clock = Arc::new(crate::owned_tables::now_millis);
    let sleep: Sleep = Arc::new(|length| tokio::time::sleep(length).boxed());
    let engine: Arc<dyn Engine<RemoteDefinition>> = if activation.ours {
        let hub = milestone_hub::layer();
        tokio::spawn(tell_milestones(hub.clone(), Arc::clone(&node)));
        let settings = Arc::clone(&node);
        Arc::new(workflow_engine::layer(EngineOptions {
            sql: sql.clone(),
            clock,
            sleep: Arc::clone(&sleep),
            zone: TimeZone::system(),
            hub: Some(hub),
            forge: Some(workflow_forge::remote(Arc::new(NodeForge(Arc::clone(
                &bodies,
            ))))),
            agents: Arc::new(RemoteAgents(Arc::clone(&bodies))),
            schemas: Arc::new(NodeSchemas(Arc::clone(&bodies))),
            skipped_runs_kept: Some(Arc::new(move || {
                let node = Arc::clone(&settings);
                async move {
                    let kept = node.call("workflowSkippedRunsKept", json!({}), ANSWER);
                    kept.await.ok()?.as_i64()
                }
                .boxed()
            })),
        }))
    } else {
        Arc::new(NodeEngine {
            node: Arc::clone(&node),
            sql: sql.clone(),
            clock,
            sleep: Arc::clone(&sleep),
            feed,
        })
    };
    let kept: Kept = Arc::new(move || {
        let sql = sql.clone();
        async move {
            let rows = sql.read(|connection| {
                let exists = "SELECT EXISTS(SELECT 1 FROM workflow_runs)";
                connection.query_row(exists, [], |row| row.get::<_, bool>(0))
            });
            rows.await.unwrap_or(true)
        }
        .boxed()
    });
    let loader = Arc::new(RemoteLoader { node, bodies });
    let target = activation.target.clone();
    let runtime: MakeRuntime = Arc::new(move || {
        let options = RuntimeOptions {
            target: target.clone(),
            files: Arc::new(DiskFiles),
            loader: loader.clone(),
            engine: Arc::clone(&engine),
            kept: Arc::clone(&kept),
            sleep: Arc::clone(&sleep),
        };
        async move { Ok(Context::from(make(options).await)) }.boxed()
    });
    gate(runtime, activation.target)
}

/// Clients and rules hear of milestones from Node's hub.
async fn tell_milestones(hub: MilestoneHub, node: Arc<NodeCalls>) {
    let mut events = hub.subscribe(None);
    while let Some(event) = events.next().await {
        if let Err(error) = node.call("workflowMilestone", event, ANSWER).await {
            tracing::warn!(?error, "Node did not hear of a workflow's milestone");
        }
    }
}

const PREFIX: &str = "internal.workflows.";
const METHODS: [&str; 9] = [
    "turn",
    "changed",
    "call",
    "definitions",
    "saveDefinition",
    "deleteDefinition",
    "journal",
    "store",
    "jobDone",
];

async fn answer(hosted: Hosted, method: &'static str, payload: Value) -> Result<Value, Failure> {
    let invalid = || died(&format!("Invalid payload for {PREFIX}{method}"));
    let string = |key: &str| wire::text(&payload, key).ok_or_else(invalid);
    match method {
        "turn" => {
            let enabled = payload["enabled"].as_bool().ok_or_else(invalid)?;
            let turned = hosted.run(async move |gate: Gate| gate.turn(enabled).await);
            turned.await.map(|()| Value::Null)
        }
        "changed" => {
            let run_ids: Vec<String> =
                serde_json::from_value(payload["runIds"].clone()).map_err(|_| invalid())?;
            hosted.feed.changed(&run_ids);
            Ok(Value::Null)
        }
        "call" => {
            let (called, args) = (string("method")?, payload["args"].clone());
            let served = hosted
                .run(async move |gate: Gate| wire::serve(&gate, &called, &args).await)
                .await?;
            Ok(match served.ok_or_else(invalid)? {
                Ok(value) => json!({ "value": value }),
                Err(error) => json!({ "error": wire::error_value(&error) }),
            })
        }
        "definitions" => {
            let read = hosted.run(async move |gate: Gate| gate.read().await);
            crate::workflows_rpc::encoded(read.await?)
        }
        "saveDefinition" => {
            let (name, source) = (string("name")?, string("source")?);
            let saved = hosted.run(async move |gate: Gate| gate.save(&name, &source).await);
            crate::workflows_rpc::encoded(saved.await?)
        }
        "deleteDefinition" => {
            let name = string("name")?;
            let removed = hosted.run(async move |gate: Gate| gate.remove(&name).await);
            crate::workflows_rpc::encoded(removed.await?)
        }
        // These two may wait for as long as the run does, so nothing holds them to an end.
        "journal" => {
            let (pass, called) = (string("pass")?, string("method")?);
            let (bodies, args) = (Arc::clone(&hosted.bodies), payload["args"].clone());
            let asked = hosted
                .run(async move |_| bodies.journal(&pass, &called, &args).await)
                .await?;
            asked.ok_or_else(invalid)
        }
        "store" => {
            let (called, args) = (string("method")?, payload["args"].clone());
            let Some(services) = hosted.bodies.services() else {
                return Err(died("The workflow engine is not up."));
            };
            let asked = hosted
                .run(async move |_| store_calls::serve(&services, &called, &args).await)
                .await?;
            asked.ok_or_else(invalid)
        }
        "jobDone" => {
            hosted
                .bodies
                .finish(&string("id")?, payload["answer"].clone());
            Ok(Value::Null)
        }
        _ => Err(invalid()),
    }
}

fn not_active() -> Failure {
    died("Workflows are not active in ortresd")
}

type Pick = fn(&Gate, &Value) -> BoxStream<'static, Value>;

/// A run as it is and after each change of it, for `waitFor` in Node.
fn run_changes(gate: &Gate, payload: &Value) -> BoxStream<'static, Value> {
    let run_id = payload["runId"].as_str().unwrap_or_default().to_owned();
    stream::unfold((gate.clone(), None::<Value>), move |(gate, last)| {
        let run_id = run_id.clone();
        async move {
            let seen = last.clone();
            let moved = Arc::new(move |run: &Value| seen.as_ref() != Some(run));
            loop {
                let waited = gate.wait_for(&run_id, moved.clone()).await;
                match waited {
                    Ok(run) => return Some((run.clone(), (gate, Some(run)))),
                    // Off refuses it at once, and a turn hands it to the next engine.
                    Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            }
        }
    })
    .boxed()
}

/// The `internal.workflows.*` requests of Node.
pub fn routes(router: Router, tables: &Arc<OwnedTables>, node: &Arc<NodeCalls>) -> Router {
    let (tables, node) = (Arc::clone(tables), Arc::clone(node));
    let mut router = router.unary(&format!("{PREFIX}activate"), move |payload, _| {
        let (tables, node) = (Arc::clone(&tables), Arc::clone(&node));
        let activating: BoxFuture<'static, Result<Value, Failure>> = async move {
            let activation = Activation::read(&payload)
                .ok_or_else(|| died("Invalid payload for internal.workflows.activate"))?;
            let activated = WORKFLOWS.activate(&tables, node, activation).await;
            activated.map(|()| Value::Null)
        }
        .boxed();
        activating
    });
    let streams: [(&str, Pick); 3] = [
        ("watch", |gate, _| WorkflowsService::watch(gate)),
        ("counts", |gate, _| WorkflowsService::counts(gate)),
        ("run", run_changes),
    ];
    for (method, pick) in streams {
        router = router.stream(
            &format!("{PREFIX}{method}"),
            move |payload, _| match WORKFLOWS.get() {
                Some(hosted) => pick(&hosted.gate, &payload)
                    .map(|value| Ok(vec![value]))
                    .boxed(),
                None => stream::once(future::ready(Err(not_active()))).boxed(),
            },
        );
    }
    METHODS.iter().fold(router, |router, method| {
        router.unary(&format!("{PREFIX}{method}"), move |payload, _| {
            async move {
                // The first turn already asks for code to run, before anyone else may ask.
                let hosted = if matches!(*method, "changed" | "journal" | "store" | "jobDone") {
                    WORKFLOWS.hosted.get().cloned()
                } else {
                    WORKFLOWS.get()
                };
                answer(hosted.ok_or_else(not_active)?, method, payload).await
            }
            .boxed()
        })
    })
}
