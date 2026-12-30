//! The code of the workflows, which is TypeScript. It runs in `ortres-js-helper.mjs workflows`
//! (apps/server/src/jsHelper/workflows.ts) with the user's own Node, from the first job until none
//! was left for a minute. The runs are this process's; what the code starts or reads of threads,
//! issues and pull requests is done here.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use ortres_orchestration::run_execution_service::RunExecutionServerSettings as _;
use ortres_orchestration::thread_issue_service::ThreadIssueService;
use ortres_provider::node_child_process::{ChildCommand, ChildScope, chunks, spawn_child};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use super::js_helper::{JsHelper, Sdk};
use super::provider_answers::{Registered, registered};
use super::work_answers::{Answer, died};
use crate::mcp::toolkits::issues::handlers::NoLinkedThreads;
use crate::node_calls::NodeCalls;
use crate::orchestrator_host_ports::launch::LaunchedProviders;
use crate::orchestrator_runtime::node_settings::NodeServerSettings;
use crate::orchestrator_runtime::run;
use crate::owned_tables::now_millis;
use crate::peer;
use crate::source_control::thread_pull_requests::thread_pull_requests;
use crate::workflows::host::WORKFLOWS;
use crate::workflows::run_references::{ReferenceInput, StepReferences};
use crate::workflows::workflow_agent_links;
use crate::workflows::workflow_agent_threads::{self, WorkflowAgentThreadsServices};
use crate::workflows::workflow_agents::{AgentLaunch, AgentModel, AgentTurn, WorkflowAgents};
use crate::workflows::workflow_forge::{
    self, IssueAddress, IssueCreate, IssueQuery, PullRequestAddress, PullRequestQuery,
    WorkflowForge,
};

const IDLE: Duration = Duration::from_secs(60);
const STOPPED: &str =
    "The process that runs the workflow code stopped. Resume the run to go on with it.";
/// How many versions of one file a restarted process loads again, as runs may be on an older one.
const VERSIONS_KEPT: usize = 4;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file that was loaded, for the process that comes after this one.
#[derive(Clone)]
struct Loaded {
    module: PathBuf,
    load: u64,
    source: Vec<u8>,
}

type Reply = Result<Value, String>;

/// The running process.
struct Process {
    scope: ChildScope,
    input: mpsc::UnboundedSender<Value>,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    /// Jobs that were given and not yet done.
    jobs: Mutex<HashSet<String>>,
    asked: AtomicU64,
    has_ended: AtomicBool,
}

impl Process {
    fn ask(&self, tag: &str, payload: &Value) -> oneshot::Receiver<Reply> {
        let id = self.asked.fetch_add(1, Ordering::SeqCst);
        let (answered, answer) = oneshot::channel();
        lock(&self.waiting).insert(id, answered);
        let request = json!({ "id": id, "tag": tag, "payload": payload });
        // The end of the process empties `waiting` once, which this may come after.
        if self.input.send(request).is_err() || self.has_ended.load(Ordering::SeqCst) {
            lock(&self.waiting).remove(&id);
        }
        answer
    }

    fn is_idle(&self) -> bool {
        lock(&self.waiting).is_empty() && lock(&self.jobs).is_empty()
    }
}

type FindHelper = Arc<dyn Fn() -> BoxFuture<'static, Option<Arc<JsHelper>>> + Send + Sync>;

/// The one of the server.
static CODE: OnceLock<Arc<WorkflowCode>> = OnceLock::new();

/// Ends the process of the server, after its runs.
pub async fn close() {
    if let Some(code) = CODE.get() {
        code.close().await;
    }
}

pub struct WorkflowCode {
    helper: FindHelper,
    node: Arc<NodeCalls>,
    /// The workflows ask from a thread that starts no processes.
    runtime: Handle,
    idle: Duration,
    process: tokio::sync::Mutex<Option<Arc<Process>>>,
    loaded: Mutex<Vec<Loaded>>,
    /// The jobs that this process does itself.
    own_jobs: Mutex<HashMap<String, AbortHandle>>,
}

#[derive(Deserialize)]
struct Job {
    id: String,
    kind: String,
    payload: Value,
}

fn read<T: DeserializeOwned>(value: &Value) -> Result<T, String> {
    T::deserialize(value).map_err(|error| error.to_string())
}

/// Finishes `id` with the engine, which waits for it.
async fn finish(id: &str, answer: Value) {
    let done = json!({ "id": id, "answer": answer });
    if let Err(failure) = WORKFLOWS.serve_code("jobDone", done).await {
        tracing::warn!(?failure, "A workflow job could not be finished");
    }
}

/// A file is watched by its name, and the dot keeps this one out.
fn draft_of(loaded: &Loaded) -> PathBuf {
    let name = (loaded.module.file_name())
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let extension = (loaded.module.extension()).map_or_else(String::new, |extension| {
        format!(".{}", extension.to_string_lossy())
    });
    let draft = format!(".{name}.kept-{}{extension}", loaded.load);
    loaded.module.with_file_name(draft)
}

fn is_draft(module: &Path) -> bool {
    let name = module.file_name();
    name.is_some_and(|name| name.to_string_lossy().starts_with('.'))
}

impl WorkflowCode {
    /// The server's. Within the runtime that the process is to run in.
    pub fn own(providers: Registered, node: Arc<NodeCalls>) -> Arc<Self> {
        let helper: FindHelper = Arc::new(move || {
            let providers = providers.clone();
            async move { Some(Arc::clone(&registered(providers).await?.js_helper)) }.boxed()
        });
        Arc::clone(CODE.get_or_init(|| Self::over(helper, node, IDLE)))
    }

    fn over(helper: FindHelper, node: Arc<NodeCalls>, idle: Duration) -> Arc<Self> {
        Arc::new(Self {
            helper,
            node,
            runtime: Handle::current(),
            idle,
            process: tokio::sync::Mutex::default(),
            loaded: Mutex::default(),
            own_jobs: Mutex::default(),
        })
    }

    /// `None` for what is not asked about workflows.
    pub fn answer(
        self: &Arc<Self>,
        tag: &str,
        payload: &Value,
    ) -> Option<BoxFuture<'static, Answer>> {
        let (code, payload) = (Arc::clone(self), payload.clone());
        let work: BoxFuture<'static, Value> = match tag {
            "workflowLoad" => async move { code.load(payload).await }.boxed(),
            "workflowEncode" | "workflowHookKey" | "workflowCheckOutput" => {
                let tag = tag.to_owned();
                async move {
                    let answer = code.ask(&tag, payload, None).await;
                    answer.unwrap_or_else(|error| json!({ "error": error }))
                }
                .boxed()
            }
            "workflowJob" => async move { code.start_job(payload).await }.boxed(),
            "workflowJobStop" => async move { code.stop_job(payload).await }.boxed(),
            "workflowSkippedRunsKept" => {
                let settings = NodeServerSettings(Arc::clone(&self.node));
                async move {
                    let settings = settings.get_settings().await.ok();
                    let kept = settings
                        .and_then(|settings| settings.get("workflowSkippedRunsKept").cloned());
                    kept.unwrap_or(Value::Null)
                }
                .boxed()
            }
            "workflowMilestone" => std::future::ready(Value::Null).boxed(),
            _ => return None,
        };
        let work = self.runtime.spawn(work);
        Some(async move { work.await.map_err(|error| died(error.to_string())) }.boxed())
    }

    async fn load(self: Arc<Self>, payload: Value) -> Value {
        let refused = |cause: String| json!({ "error": { "cause": cause, "stack": "" } });
        let module = PathBuf::from(payload["module"].as_str().unwrap_or_default());
        let source = tokio::fs::read(&module).await;
        let answer = match self.ask("workflowLoad", payload.clone(), None).await {
            Ok(answer) => answer,
            Err(error) => return refused(error),
        };
        if let (Ok(source), Some(load), true, false) = (
            source,
            payload["load"].as_u64(),
            answer["definitions"].is_array(),
            is_draft(&module),
        ) {
            let mut loaded = lock(&self.loaded);
            loaded.retain(|file| file.module != module || file.source != source);
            let of_module = loaded.iter().filter(|file| file.module == module);
            if of_module.count() >= VERSIONS_KEPT
                && let Some(oldest) = loaded.iter().position(|file| file.module == module)
            {
                loaded.remove(oldest);
            }
            loaded.push(Loaded {
                module,
                load,
                source,
            });
        }
        answer
    }

    async fn start_job(self: Arc<Self>, payload: Value) -> Value {
        let Ok(Job {
            id,
            kind,
            payload: work,
        }) = read(&payload)
        else {
            return Value::Null;
        };
        if ["body", "activity", "onEnd"].contains(&kind.as_str()) {
            let given = self.ask("workflowJob", payload, Some(id.clone())).await;
            if let Err(error) = given {
                finish(&id, json!({ "error": error })).await;
            }
            return Value::Null;
        }
        let mut own_jobs = lock(&self.own_jobs);
        if own_jobs.contains_key(&id) {
            return Value::Null;
        }
        let (code, own) = (Arc::clone(&self), id.clone());
        let doing = tokio::spawn(async move {
            let answer = code.do_here(&kind, &work).await;
            lock(&code.own_jobs).remove(&own);
            finish(&own, answer).await;
        });
        own_jobs.insert(id, doing.abort_handle());
        Value::Null
    }

    async fn stop_job(self: Arc<Self>, payload: Value) -> Value {
        let id = payload["id"].as_str().unwrap_or_default();
        if let Some(own) = lock(&self.own_jobs).remove(id) {
            own.abort();
            return Value::Null;
        }
        let process = self.process.lock().await.clone();
        if let Some(process) = process.filter(|process| lock(&process.jobs).contains(id)) {
            let _ = process.ask("workflowJobStop", &payload).await;
        }
        Value::Null
    }

    /// Asks the process, which starts for it. `job` keeps it until that job is done.
    async fn ask(self: &Arc<Self>, tag: &str, payload: Value, job: Option<String>) -> Reply {
        let answer = {
            let mut held = self.process.lock().await;
            let running = held
                .clone()
                .filter(|process| !process.has_ended.load(Ordering::SeqCst));
            let process = match running {
                Some(process) => process,
                None => {
                    let process = self.start().await?;
                    *held = Some(Arc::clone(&process));
                    process
                }
            };
            if let Some(job) = job {
                lock(&process.jobs).insert(job);
            }
            process.ask(tag, &payload)
        };
        let answer = answer.await.unwrap_or_else(|_| Err(STOPPED.to_owned()));
        self.end_when_idle();
        answer
    }

    /// Ends the process if nothing is asked of it for a while from now on.
    fn end_when_idle(self: &Arc<Self>) {
        let code = Arc::clone(self);
        tokio::spawn(async move {
            let process = code.process.lock().await.clone();
            let Some(process) = process.filter(|process| process.is_idle()) else {
                return;
            };
            let asked = process.asked.load(Ordering::SeqCst);
            tokio::time::sleep(code.idle).await;
            let mut held = code.process.lock().await;
            let is_same = held
                .as_ref()
                .is_some_and(|held| Arc::ptr_eq(held, &process));
            if is_same && process.is_idle() && process.asked.load(Ordering::SeqCst) == asked {
                *held = None;
                process.scope.close().await;
            }
        });
    }

    async fn close(&self) {
        let process = self.process.lock().await.take();
        if let Some(process) = process {
            process.scope.close().await;
        }
    }

    async fn start(self: &Arc<Self>) -> Result<Arc<Process>, String> {
        let helper = (self.helper)().await;
        let helper = helper.ok_or("The server is stopping.")?;
        let worker = helper.worker(Sdk::Workflows).await?;
        let mut environment = helper.environment();
        // The Node of a desktop app is Electron.
        environment.insert("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned());
        let child = spawn_child(&ChildCommand {
            command: worker.command,
            args: worker.args,
            env: Some(environment.into_iter().collect()),
            force_kill_after: Some(Duration::from_secs(2)),
            ..ChildCommand::default()
        });
        let mut child =
            child.map_err(|error| format!("The workflow code could not start: {error}"))?;
        let pipes = child.scope.take_stdin().zip(child.stdout.take());
        let (mut stdin, stdout) = pipes.ok_or("The workflow code could not start.")?;
        let mut printed = chunks(child.stderr.take());
        tokio::spawn(async move {
            while let Some(chunk) = printed.next().await {
                let text = String::from_utf8_lossy(&chunk);
                tracing::info!(target: "workflow_code", "{}", text.trim_end());
            }
        });
        let (input, mut messages) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Some(message) = messages.recv().await {
                if (stdin.write_all(format!("{message}\n").as_bytes()).await).is_err() {
                    return;
                }
            }
        });
        let process = Arc::new(Process {
            scope: child.scope,
            input,
            waiting: Mutex::default(),
            jobs: Mutex::default(),
            asked: AtomicU64::new(1),
            has_ended: AtomicBool::new(false),
        });
        let (code, reading) = (Arc::clone(self), Arc::clone(&process));
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                match serde_json::from_str::<Value>(&line) {
                    Ok(message) => code.hear(&reading, message),
                    Err(error) => tracing::warn!(%error, "The workflow code sent no JSON"),
                }
            }
            code.ended(&reading).await;
        });
        self.load_again(&process).await;
        Ok(process)
    }

    /// Runs know a definition by the id it got when it was loaded, which its file and load give.
    async fn load_again(&self, process: &Process) {
        let files = lock(&self.loaded).clone();
        for file in files {
            let is_current =
                (tokio::fs::read(&file.module).await).is_ok_and(|source| source == file.source);
            let draft = (!is_current).then(|| draft_of(&file));
            if let Some(draft) = &draft
                && let Err(error) = tokio::fs::write(draft, &file.source).await
            {
                tracing::warn!(%error, "An older workflow file could not be loaded again");
                continue;
            }
            let module = draft.as_ref().unwrap_or(&file.module).to_string_lossy();
            let load = json!({ "module": module, "load": file.load });
            let answer = process.ask("workflowLoad", &load).await;
            if !matches!(&answer, Ok(Ok(answer)) if answer["definitions"].is_array()) {
                tracing::warn!(?answer, "A workflow file could not be loaded again");
            }
            if let Some(draft) = draft {
                let _ = tokio::fs::remove_file(draft).await;
            }
        }
    }

    fn hear(self: &Arc<Self>, process: &Arc<Process>, mut message: Value) {
        if let Some(id) = message["answer"].as_u64() {
            let answer = match message["error"].as_str() {
                Some(error) => Err(error.to_owned()),
                None => Ok(message["value"].take()),
            };
            if let Some(waiting) = lock(&process.waiting).remove(&id) {
                let _ = waiting.send(answer);
            }
            return;
        }
        let (code, process) = (Arc::clone(self), Arc::clone(process));
        tokio::spawn(async move {
            let id = message["id"].take();
            let payload = message["payload"].take();
            let tag = message["tag"].as_str().unwrap_or_default();
            let answer = code.serve(&process, tag, payload).await;
            let _ = process.input.send(match answer {
                Ok(value) => json!({ "answer": id, "value": value }),
                Err(error) => json!({ "answer": id, "error": error }),
            });
        });
    }

    async fn ended(&self, process: &Process) {
        process.has_ended.store(true, Ordering::SeqCst);
        lock(&process.waiting).clear();
        let jobs = std::mem::take(&mut *lock(&process.jobs));
        for job in jobs {
            finish(&job, json!({ "error": STOPPED })).await;
        }
    }

    /// What the code asks.
    async fn serve(self: &Arc<Self>, process: &Process, tag: &str, payload: Value) -> Reply {
        let method = match tag {
            "store" => "store",
            "journal" => "journal",
            "jobDone" => {
                let id = payload["id"].as_str().unwrap_or_default();
                lock(&process.jobs).remove(id);
                self.end_when_idle();
                "jobDone"
            }
            "agentStart" => return self.start_agent(&payload).await,
            "forge" => {
                let method = payload["method"].as_str().unwrap_or_default();
                return Ok(ask_forge(method, &payload["input"]).await);
            }
            _ => return Err(format!("Unknown request of the workflow code: {tag}")),
        };
        let answer = WORKFLOWS.serve_code(method, payload).await;
        answer.map_err(|failure| format!("{failure:?}"))
    }

    /// The jobs that need no code of a workflow.
    async fn do_here(&self, kind: &str, payload: &Value) -> Value {
        match kind {
            "agentResult" => {
                let (references, touched) = references();
                told_with(self.agent_result(payload, &references).await, &touched)
            }
            "agentInterrupt" => told(self.stop_agent(payload).await),
            "forge" => {
                let method = payload["method"].as_str().unwrap_or_default();
                ask_forge(method, &payload["input"]).await
            }
            _ => json!({ "error": format!("Unknown workflow job: {kind}") }),
        }
    }

    async fn agents(&self) -> Result<Box<dyn WorkflowAgents>, String> {
        let threads = run::running()?;
        let (links, peers) = peer::rpc::peers().ok_or("The linked environments are not there.")?;
        let environment = async {
            let parts = crate::server_get_config::parts().await?;
            let own = parts.environment().await?;
            own["environmentId"].as_str().map(str::to_owned)
        };
        let here = environment
            .await
            .ok_or("The server does not know itself.")?;
        let uuid = || uuid::Uuid::new_v4().to_string();
        let orchestrator = threads.runtime.orchestrator.clone();
        Ok(Box::new(workflow_agent_threads::make(
            WorkflowAgentThreadsServices {
                threads: Arc::clone(&threads.runtime.threads) as _,
                launches: Arc::clone(&threads.launches.launches) as _,
                projects: Arc::clone(&threads.projects) as _,
                providers: Arc::new(LaunchedProviders(threads.tools.providers.clone())),
                settings: Arc::new(NodeServerSettings(Arc::clone(&self.node))),
                links: workflow_agent_links::make(
                    Arc::new(peers),
                    links,
                    peer::peer_mcp_client::tokio_sleep(),
                ),
                forge: forge()?,
                hosts: thread_pull_requests()?,
                thread_issues: Arc::new(ThreadIssueService::new(
                    orchestrator,
                    NoLinkedThreads,
                    uuid,
                )),
                here,
                clock: Arc::new(now_millis),
            },
        )))
    }

    async fn agent_result(&self, payload: &Value, references: &StepReferences) -> Reply {
        let turn: AgentTurn = read(&payload["turn"])?;
        let agents = self.agents().await?;
        let result = agents.result(&turn, payload["quietMs"].as_f64(), Some(references));
        Ok(json!(result.await.map_err(|error| error.reason)?))
    }

    async fn stop_agent(&self, payload: &Value) -> Reply {
        let text = |key: &str| payload[key].as_str();
        let thread_id = text("threadId").unwrap_or_default();
        let agents = self.agents().await?;
        let stopped = agents.interrupt(thread_id, text("environment"), text("turnId"));
        Ok(json!(stopped.await.map_err(|error| error.reason)?))
    }

    async fn start_agent(&self, input: &Value) -> Reply {
        let text = |key: &str| input[key].as_str();
        let required = |key: &str| text(key).ok_or_else(|| format!("An agent step has no {key}"));
        let given = |key: &str| input.get(key).filter(|value| !value.is_null());
        let origin = &input["origin"];
        let of_origin = |key: &str| origin[key].as_str().unwrap_or_default();
        let model: Option<AgentModel> = given("model").map(read).transpose()?;
        let launch: Option<AgentLaunch> = given("launch").map(read).transpose()?;
        let agents = self.agents().await?;
        let started = agents.start(
            required("key")?,
            of_origin("runId"),
            of_origin("workflow"),
            of_origin("step"),
            required("title")?,
            required("prompt")?,
            given("outputSchema"),
            model.as_ref(),
            text("project"),
            text("environment"),
            text("thread"),
            given("issue"),
            launch.as_ref(),
        );
        Ok(json!(started.await.map_err(|error| error.reason)?))
    }
}

type Touched = Arc<Mutex<Vec<ReferenceInput>>>;

fn references() -> (StepReferences, Touched) {
    let touched = Touched::default();
    let noted = Arc::clone(&touched);
    let references = StepReferences::new(move |reference| {
        lock(&noted).push(reference);
        std::future::ready(()).boxed()
    });
    (references, touched)
}

fn told(reply: Reply) -> Value {
    match reply {
        Ok(value) => json!({ "value": value }),
        Err(error) => json!({ "error": error }),
    }
}

fn told_with(reply: Reply, touched: &Touched) -> Value {
    let touched = lock(touched);
    let touched = touched.iter().map(|reference| {
        json!({
            "kind": reference.kind,
            "key": reference.key,
            "address": reference.address,
            "title": reference.title,
            "url": reference.url,
            "state": reference.state,
        })
    });
    let mut answer = told(reply);
    answer["references"] = touched.collect();
    answer
}

fn forge() -> Result<WorkflowForge, String> {
    let threads = run::running()?;
    workflow_forge::layer(
        Arc::clone(&threads.source_control().issues) as _,
        Arc::new(threads.pull_requests().service()),
        Arc::clone(&threads.projects) as _,
    )
}

async fn ask_forge(method: &str, input: &Value) -> Value {
    let (references, touched) = references();
    let reply = match forge() {
        Ok(forge) => call_forge(&forge.with_step_references(references), method, input).await,
        Err(error) => Err(error),
    };
    told_with(reply, &touched)
}

async fn call_forge(forge: &WorkflowForge, method: &str, input: &Value) -> Reply {
    let text = |key: &str| input[key].as_str().unwrap_or_default();
    let issue = || read::<IssueAddress>(&input["issue"]);
    let pull_request = || read::<PullRequestAddress>(&input["pullRequest"]);
    let answer = match method {
        "issuesList" => {
            let listed = forge.issues_list(&read::<IssueQuery>(input)?).await;
            listed.map(|listed| json!(listed))
        }
        "issuesRead" => {
            let issue = forge.issues_read(&read::<IssueAddress>(input)?).await;
            issue.map(|issue| json!(issue))
        }
        "issuesComment" => {
            let commented = forge.issues_comment(&issue()?, text("body")).await;
            commented.map(|()| Value::Null)
        }
        "issuesSetState" => {
            let changed = forge.issues_set_state(&issue()?, text("state")).await;
            changed.map(|()| Value::Null)
        }
        "issuesCreate" => {
            let created = forge.issues_create(&read::<IssueCreate>(input)?).await;
            created.map(|created| json!(created))
        }
        "pullRequestsList" => {
            let query = read::<PullRequestQuery>(input)?;
            let listed = forge.pull_requests_list(&query).await;
            listed.map(|listed| json!(listed))
        }
        "pullRequestsRead" => {
            let pull_request = read::<PullRequestAddress>(input)?;
            forge.pull_requests_read(&pull_request).await
        }
        "pullRequestsComment" => {
            let pull_request = pull_request()?;
            let commented = forge.pull_requests_comment(&pull_request, text("body"));
            commented.await.map(|()| Value::Null)
        }
        "pullRequestsAct" => {
            let method = input["mergeMethod"].as_str();
            let pull_request = pull_request()?;
            let acted = forge.pull_requests_act(&pull_request, text("action"), method);
            acted.await.map(|()| Value::Null)
        }
        _ => return Err(format!("Unknown forge call of a workflow: {method}")),
    };
    answer.map_err(|error| error.reason)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_workflows_tests.rs"]
mod tests;
