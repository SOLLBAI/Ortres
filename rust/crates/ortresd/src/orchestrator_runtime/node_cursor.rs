//! Cursor for the threads ortresd runs. Its SDK is JavaScript, so one Node process hosts it for
//! all sessions (`CursorAgentSdkWorker.ts`), and Node keeps the sign-in and the model catalog.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, join_all};
use ortres_provider::cursor_models::CursorSdkModel;
use ortres_provider::provider_acp::server_native_logging::NativeEventWrite;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_cursor::server_adapter::cursor_projection_target::{
    CursorAdapterServices, CursorAdapterV2Options, CursorProviderHost, make_cursor_adapter_v2,
    t3_orchestration_prompt,
};
use ortres_provider::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::{
    EventNdjsonWriteFn, make_cursor_agent_sdk_protocol_logger,
};
use ortres_provider::provider_cursor::server_cursor_agent_sdk::{
    CursorAgentSdkOpenInput, CursorAgentSdkRunner, CursorAgentSdkRunnerError,
    CursorAgentSdkSession, CursorAgentSdkTextGenerateInput, CursorSdkCall,
};
use ortres_provider::provider_cursor::server_cursor_agent_sdk_process_runner::{
    CursorAgentSdkProcessRunner, CursorAgentSdkProcessRunnerOptions, CursorSdkWorkerLaunch,
    RegisterProcess, make_cursor_agent_sdk_process_runner,
};
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessWatch;
use ortres_shared::agent_scope::AgentScopeShape;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::node_drivers::NodeDriversInput;
use crate::acp_registry_host::open_code_host;
use crate::node_calls::NodeCalls;

const CURSOR_KEY: &str = "orchestrationCursorKey";
const SDK_WORKER: &str = "orchestrationSdkWorker";
const TIMEOUT: Duration = Duration::from_secs(10);

/// How to start Node as the host of a provider's SDK.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkWorker {
    pub command: String,
    pub args: Vec<String>,
    /// What that Node needs on top of the environment of the process it starts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

pub type ResolveSdkWorker =
    Arc<dyn Fn() -> BoxFuture<'static, Result<SdkWorker, String>> + Send + Sync>;

pub async fn sdk_worker(node: &NodeCalls, worker: &str) -> Result<SdkWorker, String> {
    let answer = node.call(SDK_WORKER, json!({ "worker": worker }), TIMEOUT);
    let answer = answer.await.ok();
    // Of a server that has no Node to run it with.
    if let Some(detail) = answer.as_ref().and_then(|it| it["refused"].as_str()) {
        return Err(detail.to_owned());
    }
    answer
        .and_then(|answer| serde_json::from_value(answer).ok())
        .ok_or_else(|| "The server did not say how to start this agent. Try again.".to_owned())
}

static RUNNERS: Mutex<Vec<Weak<CursorAgentSdkProcessRunner>>> = Mutex::new(Vec::new());

/// Stops every Cursor worker of this process. Call it after their sessions have ended.
pub async fn close_all() {
    let runners: Vec<_> = {
        let runners = RUNNERS.lock().unwrap_or_else(PoisonError::into_inner);
        runners.iter().filter_map(Weak::upgrade).collect()
    };
    join_all(runners.iter().map(|runner| runner.finalize())).await;
}

pub type CursorRunner = Arc<dyn CursorAgentSdkRunner>;

/// The one for all instances: they share its worker.
pub fn make_runner(input: &NodeDriversInput) -> CursorRunner {
    let (node, process) = (Arc::clone(&input.node), &input.process);
    runner_over(
        Arc::new(move || {
            let node = Arc::clone(&node);
            async move { sdk_worker(&node, "cursor").await }.boxed()
        }),
        Arc::clone(&process.agent_scope),
        process.watch.clone(),
        process.environment.clone(),
        input.acp.native_events.clone(),
    )
}

/// Starts the worker with its first session, and ends it with the last.
pub fn runner_over(
    resolve: ResolveSdkWorker,
    agent_scope: Arc<dyn AgentScopeShape>,
    watch: Option<AcpProcessWatch>,
    environment: HashMap<String, String>,
    native_events: Option<NativeEventWrite>,
) -> CursorRunner {
    let register: Option<RegisterProcess> = watch.map(|watch| {
        Arc::new(move |pid| {
            let watched = watch(pid);
            Ok(Box::new(move || drop(watched)) as Box<dyn FnOnce() + Send>)
        }) as RegisterProcess
    });
    let events = native_events.map(|write| {
        Arc::new(move |event, thread_id| {
            let written = write(event, thread_id);
            async move { written.await.map_err(|error| error.to_string()) }.boxed()
        }) as EventNdjsonWriteFn
    });
    let options = CursorAgentSdkProcessRunnerOptions {
        resolve_launch: Arc::new(move || {
            let (worker, register_process) = (resolve(), register.clone());
            async move {
                let worker = worker.await.map_err(Value::String)?;
                Ok(CursorSdkWorkerLaunch {
                    command: worker.command,
                    args: worker.args,
                    env: Some(
                        (worker.env.into_iter())
                            .map(|(name, value)| (name, Some(value)))
                            .collect(),
                    ),
                    register_process,
                })
            }
            .boxed()
        }),
        protocol_logger_for: Arc::new(move |input| {
            make_cursor_agent_sdk_protocol_logger(
                events.clone(),
                input.thread_id.clone(),
                input.provider_session_id.clone(),
            )
        }),
        on_worker_terminated: None,
    };
    let runner = make_cursor_agent_sdk_process_runner(options, agent_scope, environment);
    let mut runners = RUNNERS.lock().unwrap_or_else(PoisonError::into_inner);
    runners.retain(|runner| runner.strong_count() > 0);
    runners.push(Arc::downgrade(&runner));
    Arc::new(runner)
}

/// Opens each session with the key Node has for the instance. A sign-out needs nothing here: Node
/// has ortresd stop the instance's sessions first.
struct NodeKeyRunner {
    node: Arc<NodeCalls>,
    instance_id: String,
    runner: CursorRunner,
}

async fn api_key(node: &NodeCalls, instance_id: &str) -> Result<Value, String> {
    let request = json!({ "instanceId": instance_id });
    let answer = node.call(CURSOR_KEY, request, TIMEOUT).await;
    let mut answer = answer.map_err(|_| "Could not read the Cursor sign-in. Try again.")?;
    match answer["refused"].as_str() {
        Some(detail) => Err(detail.to_owned()),
        None => Ok(answer["apiKey"].take()),
    }
}

impl CursorAgentSdkRunner for NodeKeyRunner {
    fn open(
        &self,
        mut input: CursorAgentSdkOpenInput,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkSession>> {
        let (node, runner) = (Arc::clone(&self.node), Arc::clone(&self.runner));
        let instance_id = self.instance_id.clone();
        async move {
            let key = api_key(&node, &instance_id).await;
            let key = key.map_err(|cause| CursorAgentSdkRunnerError::new("open", cause))?;
            if let Value::Object(options) = &mut input.options {
                options.insert("apiKey".to_owned(), key);
            }
            runner.open(input).await
        }
        .boxed()
    }

    fn assert_complete(&self) -> CursorSdkCall<()> {
        self.runner.assert_complete()
    }

    fn text_generate(
        &self,
        input: CursorAgentSdkTextGenerateInput,
    ) -> Option<CursorSdkCall<Value>> {
        self.runner.text_generate(input)
    }
}

pub fn make_cursor(
    input: &NodeDriversInput,
    runner: CursorRunner,
    instance: ProviderDriverCreateInput<Value>,
) -> Arc<dyn ProviderAdapterV2> {
    let NodeDriversInput {
        node,
        acp,
        instances,
        continuation_requests,
        ..
    } = input;
    let catalog = {
        let (instances, id) = (instances.clone(), instance.instance_id.clone());
        move |list: &str| instances.cursor_catalog(&id)[list].take()
    };
    let models = catalog.clone();
    let options = CursorAdapterV2Options {
        instance_id: instance.instance_id.clone(),
        environment: acp.merge_environment(&instance.environment),
        get_models: Some(Arc::new(move || match models("models") {
            Value::Array(models) => models,
            _ => Vec::new(),
        })),
        get_sdk_models: Some(Arc::new(move || {
            let models = serde_json::from_value::<Vec<CursorSdkModel>>(catalog("sdkModels"));
            models.unwrap_or_default()
        })),
    };
    let host = open_code_host(&acp.adapter.paths);
    let services = CursorAdapterServices {
        log_warning: Arc::new(|message, annotations| {
            tracing::warn!(%annotations, "{message}");
        }),
        ..CursorAdapterServices::new(
            Arc::new(NodeKeyRunner {
                node: Arc::clone(node),
                instance_id: instance.instance_id,
                runner,
            }),
            CursorProviderHost {
                base_dir: host.base_dir,
                resolve_attachment_path: host.resolve_attachment_path,
                resolve_extracted_text_path: host.resolve_extracted_text_path,
            },
            acp.adapter.mcp_sessions.clone(),
            continuation_requests.clone(),
            Arc::new(t3_orchestration_prompt),
        )
    };
    Arc::new(make_cursor_adapter_v2(options, services))
}
