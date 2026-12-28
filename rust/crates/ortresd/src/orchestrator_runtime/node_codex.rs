//! The Codex adapters of the threads ortresd runs, on the server's own processes and folders.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::ready;
use ortres_provider::provider_core::server_id_allocator::layer_with_legacy_subagent_threads;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::provider_core::server_snapshot_probe::ProbeCommands;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::host_process;

use super::node_instances::{KnownInstances, MakeAdapter};
use crate::node_calls::NodeCalls;
use crate::owned_tables::{now_iso, now_millis};
use crate::preview::port_scanner::discovery::PortDiscovery;
use crate::provider::codex_adapter_v2::create::CodexAdapterV2DriverEnv;
use crate::provider::codex_adapter_v2::node_host::make_node_codex_adapter;
use crate::provider::codex_provider::{CodexProviderServices, open_codex_app_server};
use crate::provider::drivers::codex_driver_env::codex_processes;
use crate::provider::event_ndjson_logger::EventNdjsonLogger;

pub struct NodeCodexInput {
    pub node: Arc<NodeCalls>,
    pub instances: KnownInstances,
    pub ports: Arc<PortDiscovery>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub native_events: Option<EventNdjsonLogger>,
    /// The sessions that the session manager writes.
    pub mcp_sessions: McpProviderSessions,
    /// The queue that the continuation worker takes from.
    pub continuation_requests: ProviderContinuationRequests,
    pub legacy_subagent_thread_ids: HashSet<String>,
    pub host_environment: HashMap<String, String>,
    pub base_dir: String,
    pub attachments_dir: String,
    pub provider_status_cache_dir: PathBuf,
}

pub fn make_adapter(input: NodeCodexInput) -> MakeAdapter {
    let (client_factory, watch_command_stops) =
        codex_processes(&input.ports, input.agent_scope, input.native_events);
    let env = CodexAdapterV2DriverEnv {
        codex: CodexProviderServices {
            open_app_server: open_codex_app_server(),
            commands: ProbeCommands {
                // Only a probe runs one, and Node probes.
                spawn_and_collect: Arc::new(|_, _, _, _| {
                    ready(Err("ortresd does not probe Codex".to_owned())).boxed()
                }),
                sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
            },
            home: host_process::home_directory(),
            now_ms: Arc::new(now_millis),
            now_iso: Arc::new(now_iso),
        },
        host_environment: input.host_environment,
        platform: host_process::platform().to_owned(),
        gateway: None,
        client_factory,
        mcp_sessions: input.mcp_sessions,
        base_dir: input.base_dir,
        attachments_dir: input.attachments_dir,
        provider_status_cache_dir: input.provider_status_cache_dir,
        id_allocator: layer_with_legacy_subagent_threads(input.legacy_subagent_thread_ids),
        continuation_requests: input.continuation_requests,
        watch_command_stops,
    };
    let instances = input.instances;
    let snapshot_of = Arc::new(move |instance_id: &str| instances.status(instance_id));
    make_node_codex_adapter(input.node, env, snapshot_of)
}
