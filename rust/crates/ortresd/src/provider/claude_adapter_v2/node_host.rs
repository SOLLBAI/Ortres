//! The Claude adapter while Node owns the provider instances. Node has the model catalog and what
//! its status checks learned, takes the usage limits, and runs the Agent SDK's functions, so
//! ortresd probes nothing and signs in nowhere
//! (`apps/server/src/ortresd/OrtresdClaudeInstances.ts`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as SyncMutex, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings as _;
use ortres_provider::claude_model_catalog::{
    ClaudeCatalogModel, ClaudeModelCatalog, ClaudeModelInfo, with_claude_code_model_routes,
};
use ortres_provider::claude_process::ProcessOwnership;
use ortres_provider::claude_query_runner_layer::{
    ClaudeHistory, ClaudeHistoryWorkerHost, ClaudeQueryRunnerLayerInput, ProtocolLoggerFor,
    TrackAgent, layer_query_runner, subagent_messages,
};
use ortres_provider::claude_query_runner_session::ClaudeAgentSdkQueryRunnerError;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::server_acp_session_runtime::spawn::{AcpProcessHost, AcpProcessWatch};
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_shared::shell::SpawnExecutableResolution;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex, OnceCell};

use super::create::{
    ClaudeAdapterV2DriverEnv, claude_protocol_logger, create_claude_adapter_v2,
    resolve_claude_settings,
};
use super::local_history::LocalHistory;
use super::lock;
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::node_instances::MakeAdapter;
use crate::orchestrator_runtime::node_settings::NodeServerSettings;
use crate::owned_tables::now_millis;
use crate::preview::port_scanner::discovery::PortDiscovery;
use crate::provider::built_in_drivers::decode_claude_settings;
use crate::provider::claude_code_model_routes::touches_model_settings;
use crate::provider::claude_usage_limits::{
    ClaudeScopedLimitNames, make_claude_scoped_limit_names,
};
use crate::provider::codex_adapter_v2::node_host::usage_report;
use crate::provider::drivers::claude_driver::{
    ClaudeAdapterV2Options, OnClaudeUsageLimits, ReadClaudeModelCatalog, TryRouteClaudeModelCatalog,
};
use crate::provider::drivers::claude_executable::is_existing_file;
use crate::provider::event_ndjson_logger::EventNdjsonLogger;
use crate::provider_installation_gate::NodeInstallationGate;

const ORCHESTRATION_CLAUDE: &str = "orchestrationClaude";
const ORCHESTRATION_CLAUDE_MODELS: &str = "orchestrationClaudeModels";
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// The history worker has 30 s for the same work.
const HISTORY_TIMEOUT: Duration = Duration::from_secs(35);
/// Past the two minutes that Node waits for the first status check of an instance.
const MODELS_TIMEOUT: Duration = Duration::from_secs(150);

const UNANSWERED: &str = "Could not read the models of this Claude instance. Try again.";

/// What the Claude sessions of ortresd share.
pub struct NodeClaudeHost {
    pub node: Arc<NodeCalls>,
    pub process: AcpProcessHost,
    /// The sessions that the session manager writes.
    pub mcp_sessions: McpProviderSessions,
    /// The queue that the continuation worker takes from.
    pub continuation_requests: ProviderContinuationRequests,
    pub base_dir: String,
    pub attachments_dir: String,
    /// `ProviderEventLoggers.native`, when Node logs native events.
    pub native_events: Option<EventNdjsonLogger>,
    /// Looks for the servers that agents start while one runs.
    pub ports: Arc<PortDiscovery>,
}

pub fn make_node_claude_adapter(host: NodeClaudeHost) -> MakeAdapter {
    let node = Arc::clone(&host.node);
    make_adapters(node, driver_env(host))
}

fn driver_env(host: NodeClaudeHost) -> ClaudeAdapterV2DriverEnv {
    let config_dir = host.process.environment.get("CLAUDE_CONFIG_DIR").cloned();
    let history = history(&host.node, config_dir);
    driver_env_over(host, history)
}

fn history(node: &Arc<NodeCalls>, config_dir: Option<String>) -> Arc<dyn ClaudeHistory> {
    if node.answers_here() {
        Arc::new(LocalHistory)
    } else {
        Arc::new(NodeHistory::new(Arc::clone(node), config_dir))
    }
}

pub(crate) fn driver_env_over(
    host: NodeClaudeHost,
    history: Arc<dyn ClaudeHistory>,
) -> ClaudeAdapterV2DriverEnv {
    let process = host.process;
    let host_environment: Vec<(String, String)> = process.environment.into_iter().collect();
    let query_runner = layer_query_runner(ClaudeQueryRunnerLayerInput {
        history: Arc::clone(&history),
        host_environment: host_environment.clone(),
        agent_scope: process.agent_scope,
        protocol_logger_for: host.native_events.map(native_log),
        get_subagent_messages: subagent_messages(Arc::clone(&history), host_environment.clone()),
        log_warning: Arc::new(
            |message, annotations| tracing::warn!(annotations = %annotations, "{message}"),
        ),
        provider_processes: process
            .process_watch
            .map(|watch| Arc::new(WatchedProcesses(watch)) as Arc<dyn ProcessOwnership>),
        track_agent: track_agent(host.ports),
    });
    let library = Path::new(&host.base_dir).join("library");
    let installation_gate = NodeInstallationGate(Arc::clone(&host.node));
    let settings = Arc::new(NodeServerSettings(host.node));
    ClaudeAdapterV2DriverEnv {
        query_runner: Arc::new(query_runner),
        continuation_requests: host.continuation_requests,
        mcp_sessions: host.mcp_sessions,
        installation_gate: Some(Arc::new(installation_gate)),
        resolve_settings: resolve_claude_settings(history, host_environment.clone()),
        host_environment,
        home_directory: process.home_directory,
        platform: process.platform,
        attachments_dir: host.attachments_dir,
        library_directory: Some(library.to_string_lossy().into_owned()),
        resolve_executable: Arc::new(|command, platform, environment| {
            SpawnExecutableResolution::default_value()(command, platform, environment)
        }),
        is_executable_file: Arc::new(Box::new(is_existing_file)),
        get_settings: Arc::new(move || {
            let settings = Arc::clone(&settings);
            async move {
                let settings = settings.get_settings().await;
                settings
                    .map(Value::Object)
                    .map_err(|error| error.to_string())
            }
            .boxed()
        }),
        clock: Arc::new(now_millis),
    }
}

/// Ends the CLIs of an ortresd that was killed, as the records of `ProviderProcesses` have the
/// next server do.
struct WatchedProcesses(AcpProcessWatch);

impl ProcessOwnership for WatchedProcesses {
    fn register(&self, pid: u32) -> Result<Box<dyn Send>, String> {
        Ok((self.0)(pid))
    }
}

fn native_log(logger: EventNdjsonLogger) -> ProtocolLoggerFor {
    let write = logger.write;
    claude_protocol_logger(Arc::new(move |event, thread_id| {
        write(event, Some(thread_id)).map(Ok).boxed()
    }))
}

fn track_agent(ports: Arc<PortDiscovery>) -> TrackAgent {
    Arc::new(move || {
        let agent = SyncMutex::new(Some(ports.track_agent()));
        Box::new(move || drop(agent.lock().unwrap_or_else(PoisonError::into_inner).take()))
    })
}

type Kept = HashMap<String, (ProviderDriverCreateInput<Value>, Arc<dyn ProviderAdapterV2>)>;

/// Keeps each adapter for as long as its input is the same.
fn make_adapters(node: Arc<NodeCalls>, env: ClaudeAdapterV2DriverEnv) -> MakeAdapter {
    let kept: Arc<Mutex<Kept>> = Arc::default();
    Arc::new(move |input| {
        let (node, env, kept) = (Arc::clone(&node), env.clone(), Arc::clone(&kept));
        async move {
            let mut kept = kept.lock().await;
            if let Some((made_from, adapter)) = kept.get(&input.instance_id)
                && *made_from == input
            {
                return Ok(Arc::clone(adapter));
            }
            let adapter = make(node, env, input.clone()).await?;
            kept.insert(input.instance_id.clone(), (input, Arc::clone(&adapter)));
            Ok(adapter)
        }
        .boxed()
    })
}

async fn make(
    node: Arc<NodeCalls>,
    env: ClaudeAdapterV2DriverEnv,
    input: ProviderDriverCreateInput<Value>,
) -> Result<Arc<dyn ProviderAdapterV2>, String> {
    // The parse error is dropped: it can quote the settings.
    let config = decode_claude_settings(&input.config)
        .map_err(|_| "The settings of this Claude instance are not valid.".to_owned())?;
    let options = options(&node, &input.instance_id);
    let input = ProviderDriverCreateInput {
        instance_id: input.instance_id,
        display_name: input.display_name,
        accent_color: input.accent_color,
        environment: input.environment,
        enabled: input.enabled,
        config,
        inference_server_id: input.inference_server_id,
    };
    create_claude_adapter_v2(env)(input, options).await
}

fn options(node: &Arc<NodeCalls>, instance_id: &str) -> ClaudeAdapterV2Options {
    let scoped_limit_names = Arc::new(SyncMutex::new(make_claude_scoped_limit_names()));
    ClaudeAdapterV2Options {
        model_catalog: node_catalog(node, instance_id, &scoped_limit_names),
        scoped_limit_names,
        on_usage_limits: node_usage_limits(node, instance_id),
        on_session_init: node_session_starts(node, instance_id),
        route_model_catalog: node_routes(node, instance_id),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    models: Vec<ClaudeCatalogModel>,
    #[serde(default)]
    overage_included: Option<String>,
}

/// Also brings the bucket name that the last status check saw.
fn node_catalog(
    node: &Arc<NodeCalls>,
    instance_id: &str,
    names: &Arc<SyncMutex<ClaudeScopedLimitNames>>,
) -> ReadClaudeModelCatalog {
    let (node, names) = (Arc::clone(node), Arc::clone(names));
    let payload = json!({ "op": "catalog", "providerInstanceId": instance_id });
    Arc::new(move || {
        let (node, names, payload) = (Arc::clone(&node), Arc::clone(&names), payload.clone());
        async move {
            let answer = node.call(ORCHESTRATION_CLAUDE, payload, CALL_TIMEOUT).await;
            let answer = answer.map_err(|_| UNANSWERED.to_owned())?;
            let catalog: Catalog =
                serde_json::from_value(answer).map_err(|_| UNANSWERED.to_owned())?;
            lock(&names).overage_included = catalog.overage_included;
            Ok(ClaudeModelCatalog {
                models: catalog.models,
            })
        }
        .boxed()
    })
}

#[derive(Deserialize)]
struct ReportedModels {
    models: Vec<ClaudeModelInfo>,
}

/// `ClaudeCodeModelRoutes.route` over what Node's last probe reported.
fn node_routes(node: &Arc<NodeCalls>, instance_id: &str) -> TryRouteClaudeModelCatalog {
    let (node, instance_id) = (Arc::clone(node), instance_id.to_owned());
    Arc::new(move |catalog, cwd, launch_settings| {
        let node = Arc::clone(&node);
        let payload = json!({ "providerInstanceId": instance_id, "cwd": cwd });
        async move {
            if launch_settings.as_ref().is_some_and(touches_model_settings) {
                return Ok(catalog);
            }
            let answer = node.call(ORCHESTRATION_CLAUDE_MODELS, payload, MODELS_TIMEOUT);
            let answer = answer.await.map_err(|_| UNANSWERED.to_owned())?;
            let reported: ReportedModels =
                serde_json::from_value(answer).map_err(|_| UNANSWERED.to_owned())?;
            Ok(with_claude_code_model_routes(&catalog, &reported.models))
        }
        .boxed()
    })
}

fn node_usage_limits(node: &Arc<NodeCalls>, instance_id: &str) -> OnClaudeUsageLimits {
    let (node, instance_id) = (Arc::clone(node), instance_id.to_owned());
    Arc::new(move |report| {
        let payload = json!({
            "op": "usageLimits",
            "providerInstanceId": instance_id,
            "report": usage_report(&report),
        });
        tell(Arc::clone(&node), payload).boxed()
    })
}

fn node_session_starts(
    node: &Arc<NodeCalls>,
    instance_id: &str,
) -> Arc<dyn Fn(String) + Send + Sync> {
    let (node, instance_id) = (Arc::clone(node), instance_id.to_owned());
    Arc::new(move |cwd| {
        let payload = json!({ "op": "started", "providerInstanceId": instance_id, "cwd": cwd });
        tokio::spawn(tell(Arc::clone(&node), payload));
    })
}

/// For what only refreshes the settings: the session goes on without an answer.
async fn tell(node: Arc<NodeCalls>, payload: Value) {
    let told = node.call(ORCHESTRATION_CLAUDE, payload, CALL_TIMEOUT).await;
    if told.is_err() {
        tracing::debug!("Node did not take what a Claude session told it");
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Worker {
    executable_path: String,
    is_executable: bool,
    entry: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum HistoryAnswer {
    Result(Value),
    Failed(String),
}

/// The Agent SDK reads `CLAUDE_CONFIG_DIR` from its own process, so Node answers for its own
/// config folder and the worker for any other. Node also uses the worker to resume a session,
/// whose history can be large.
struct NodeHistory {
    node: Arc<NodeCalls>,
    host_config_dir: Option<String>,
    worker: OnceCell<ClaudeHistoryWorkerHost>,
}

fn config_dir(environment: &[(String, String)]) -> Option<&str> {
    let mut environment = environment.iter();
    let config_dir = environment.find(|(name, _)| name == "CLAUDE_CONFIG_DIR");
    config_dir.map(|(_, value)| value.as_str())
}

type RunnerResult<T> = Result<T, ClaudeAgentSdkQueryRunnerError>;

impl NodeHistory {
    fn new(node: Arc<NodeCalls>, host_config_dir: Option<String>) -> Self {
        Self {
            node,
            host_config_dir,
            worker: OnceCell::new(),
        }
    }

    async fn ask(
        &self,
        method: &'static str,
        session_id: &str,
        options: &Value,
    ) -> RunnerResult<String> {
        let failed = |cause: String| ClaudeAgentSdkQueryRunnerError::message(method, cause);
        let payload = json!({
            "op": "history",
            "method": method,
            "sessionId": session_id,
            "options": options.to_string(),
        });
        let answer = self
            .node
            .call(ORCHESTRATION_CLAUDE, payload, HISTORY_TIMEOUT);
        let answer = answer.await.ok();
        match answer.and_then(|answer| serde_json::from_value(answer).ok()) {
            Some(HistoryAnswer::Result(result)) => Ok(result.to_string()),
            Some(HistoryAnswer::Failed(cause)) => Err(failed(cause)),
            None => Err(failed("The server did not answer.".to_owned())),
        }
    }

    async fn find_worker(&self) -> Option<ClaudeHistoryWorkerHost> {
        let payload = json!({ "op": "worker" });
        let answer = self.node.call(ORCHESTRATION_CLAUDE, payload, CALL_TIMEOUT);
        let worker: Worker = serde_json::from_value(answer.await.ok()?).ok()?;
        Some(ClaudeHistoryWorkerHost {
            executable_path: worker.executable_path,
            is_executable: worker.is_executable,
            entry: worker.entry,
        })
    }

    async fn worker(&self, method: &'static str) -> RunnerResult<&ClaudeHistoryWorkerHost> {
        self.worker
            .get_or_try_init(|| async {
                self.find_worker().await.ok_or_else(|| {
                    ClaudeAgentSdkQueryRunnerError::message(
                        method,
                        "The server did not say how to read Claude's sessions.",
                    )
                })
            })
            .await
    }
}

impl ClaudeHistory for NodeHistory {
    fn run<'a>(
        &'a self,
        method: &'static str,
        session_id: &'a str,
        options: &'a Value,
        environment: &'a [(String, String)],
    ) -> BoxFuture<'a, RunnerResult<String>> {
        async move {
            let is_nodes_own = config_dir(environment) == self.host_config_dir.as_deref();
            if is_nodes_own && method != "getSessionMessages" {
                return self.ask(method, session_id, options).await;
            }
            let worker = self.worker(method).await?;
            worker.run(method, session_id, options, environment).await
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "node_host_tests.rs"]
mod tests;
