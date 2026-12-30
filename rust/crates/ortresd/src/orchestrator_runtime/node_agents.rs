#![allow(dead_code)]

//! The ACP Registry agents of the threads ortresd runs. Node keeps the installed agents, the
//! native event log and what the settings show of a running agent
//! (apps/server/src/ortresd/OrtresdThreadAgents.ts).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use ortres_provider::provider_acp::server_native_logging::NativeEventWrite;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::{
    AcpRegistryRuntimeCoordinator, make as make_runtime_coordinator,
};
use ortres_provider::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::ResolvedAcpRegistryAgent;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpRegistryCatalog;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::layer_with_legacy_subagent_threads;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessHost;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_provider::settings::AcpRegistrySettings;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::node_instances::MakeAdapter;
use crate::acp_registry_host::{AcpRegistryHost, AcpRegistryHostInput, MakeSessionRuntimes};
use crate::acp_registry_routes::{ConnectPayload, watch_instance};
use crate::node_calls::NodeCalls;
use crate::provider::event_ndjson_logger::EventNdjsonLogger;

const RESOLVE: &str = "orchestrationAgentResolve";
const EVENTS: &str = "orchestrationAgentEvents";
/// Resolving can install the agent first.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const EVENTS_TIMEOUT: Duration = Duration::from_secs(10);
const EVENTS_AT_ONCE: usize = 256;
/// What waits while Node is away. The rest is dropped: a log line or a status that is sent again.
const EVENTS_WAITING: usize = 4096;

/// Node installs and finds the agents.
struct NodeCatalog(Arc<NodeCalls>);

#[derive(Deserialize)]
struct Refused {
    reason: String,
    detail: String,
}

#[derive(Deserialize)]
struct Resolved {
    #[serde(default)]
    agent: Option<ResolvedAcpRegistryAgent>,
    #[serde(default)]
    error: Option<Refused>,
}

impl AcpRegistryCatalog for NodeCatalog {
    fn resolve<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        cwd: &'a str,
        environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        async move {
            let request = json!({ "settings": settings, "cwd": cwd, "environment": environment });
            let answer = self.0.call(RESOLVE, request, RESOLVE_TIMEOUT).await;
            let answer = answer.ok().and_then(|it| serde_json::from_value(it).ok());
            match answer {
                Some(Resolved {
                    agent: Some(agent), ..
                }) => Ok(agent),
                Some(Resolved {
                    error: Some(refused),
                    ..
                }) => Err(AcpRegistryError {
                    reason: refused.reason,
                    detail: refused.detail,
                }),
                _ => Err(AcpRegistryError {
                    reason: "runner_unavailable".to_owned(),
                    detail: "The server did not resolve the ACP agent.".to_owned(),
                }),
            }
        }
        .boxed()
    }
}

/// What the agents tell Node, in the order they told it.
#[derive(Clone)]
struct Told(mpsc::Sender<Value>, Arc<AtomicU64>);

impl Told {
    fn new(node: Arc<NodeCalls>, tasks: &mut JoinSet<()>) -> Self {
        let (sender, mut waiting) = mpsc::channel(EVENTS_WAITING);
        let dropped = Arc::<AtomicU64>::default();
        let lost = Arc::clone(&dropped);
        tasks.spawn(async move {
            let mut events = Vec::new();
            while waiting.recv_many(&mut events, EVENTS_AT_ONCE).await > 0 {
                let request = json!({ "events": std::mem::take(&mut events) });
                // One call at a time keeps the order.
                let taken = node.call(EVENTS, request, EVENTS_TIMEOUT).await.is_ok();
                let lost = lost.swap(0, Ordering::Relaxed);
                if !taken || lost > 0 {
                    tracing::warn!(taken, lost, "Node did not get everything the agents told");
                }
            }
        });
        Self(sender, dropped)
    }

    fn tell(&self, event: Value) {
        if self.0.try_send(event).is_err() {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct ThreadAgentsInput {
    pub node: Arc<NodeCalls>,
    /// What Node says of itself when it lets ortresd begin.
    pub host: ConnectPayload,
    /// The sessions that the session manager writes.
    pub mcp_sessions: McpProviderSessions,
    /// The queue that the continuation worker takes from.
    pub continuation_requests: ProviderContinuationRequests,
    pub process: AcpProcessHost,
    pub session_runtimes: Option<MakeSessionRuntimes>,
}

pub struct ThreadAgents {
    host: AcpRegistryHost,
    coordinator: AcpRegistryRuntimeCoordinator,
    told: Told,
    /// Whether Node logs native events.
    native_events: bool,
    /// The instances whose published commands, options and sign-in links Node gets.
    watched: Mutex<HashSet<String>>,
    tasks: Mutex<JoinSet<()>>,
}

impl ThreadAgents {
    pub fn new(input: ThreadAgentsInput) -> Arc<Self> {
        let mut tasks = JoinSet::new();
        let told = Told::new(Arc::clone(&input.node), &mut tasks);
        let coordinator = make_runtime_coordinator();
        let logged = told.clone();
        let logs_native_events = input.host.native_events;
        let native_events = logs_native_events.then(|| {
            let write: NativeEventWrite = Arc::new(move |event, thread_id| {
                logged.tell(json!({
                    "_tag": "NativeEvent",
                    "event": event,
                    "threadId": thread_id,
                }));
                ready(Ok(())).boxed()
            });
            write
        });
        let continuation_requests = input.continuation_requests;
        let host = AcpRegistryHost::new(AcpRegistryHostInput {
            paths: input.host.paths.into(),
            id_allocator: layer_with_legacy_subagent_threads(input.host.legacy_subagent_thread_ids),
            mcp_sessions: input.mcp_sessions,
            continuation_requests: Arc::new(move |request| {
                continuation_requests.offer(request);
                ready(()).boxed()
            }),
            catalog: Arc::new(NodeCatalog(input.node)),
            runtime_coordinator: coordinator.clone(),
            native_events,
            self_invocation: input.host.self_invocation.into(),
            process: input.process,
            session_runtimes: input.session_runtimes,
        });
        Arc::new(Self {
            host,
            coordinator,
            told,
            native_events: logs_native_events,
            watched: Mutex::default(),
            tasks: Mutex::new(tasks),
        })
    }

    /// What the other ACP drivers make their adapters from.
    pub fn driver_services(&self) -> &AcpDriverServices {
        self.host.driver_services()
    }

    /// Node's native event log, for the other providers. `None` when it keeps none.
    pub fn native_event_logger(&self) -> Option<EventNdjsonLogger> {
        let told = self.told.clone();
        self.native_events.then(|| EventNdjsonLogger {
            // Only Node knows the file.
            file_path: String::new(),
            write: Arc::new(move |event, thread_id| {
                told.tell(json!({
                    "_tag": "NativeEvent",
                    "event": event,
                    "threadId": thread_id,
                }));
                ready(()).boxed()
            }),
            close: Arc::new(|| ready(()).boxed()),
        })
    }

    /// The user accepted the sign-in link of an agent in Node.
    pub async fn accept_url_authentication(&self, input: &Value) -> bool {
        self.coordinator.accept_url_authentication(input).await
    }

    fn watch(&self, instance_id: &str) {
        let mut watched = self.watched.lock().unwrap_or_else(PoisonError::into_inner);
        if !watched.insert(instance_id.to_owned()) {
            return;
        }
        let told = self.told.clone();
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        watch_instance(&self.coordinator, instance_id, &mut tasks, move |update| {
            told.tell(update);
        });
    }

    pub fn make_adapter(self: &Arc<Self>) -> MakeAdapter {
        let agents = Arc::clone(self);
        Arc::new(move |instance| {
            let agents = Arc::clone(&agents);
            async move {
                // The parse error can quote the settings, which can hold secrets.
                let config = serde_json::from_value::<AcpRegistrySettings>(instance.config)
                    .map_err(|_| "The settings of this provider cannot be read.".to_owned())?;
                agents.watch(&instance.instance_id);
                let instance = ProviderDriverCreateInput {
                    instance_id: instance.instance_id,
                    display_name: instance.display_name,
                    accent_color: instance.accent_color,
                    environment: instance.environment,
                    enabled: instance.enabled,
                    config,
                    inference_server_id: instance.inference_server_id,
                };
                agents.host.provider_adapter(&instance).await
            }
            .boxed()
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "node_agents_tests.rs"]
mod tests;
