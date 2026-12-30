//! The thread launches of ortresd's threads, whoever asks: a client here, or Node for its scheduled
//! tasks, MCP tools and imports (`layerThreadLaunch` of OrtresdThreads.ts). One tracker holds every
//! worktree setup, so that a client sees each of them.
//!
//! A launch is stored in one commit, before its workspace is prepared, and its command id makes a
//! repeat answer the first one. So when ortresd stops, [`NodeLaunches::stop`] ends the preparations
//! and their runs fail, to be retried by the user; after a crash the recovery fails them. A launch
//! that comes after the stop stores nothing.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use ortres_orchestration::runtime_layer::OrchestrationRuntime;
use ortres_orchestration::thread_launch_service::{
    ThreadLaunchService, ThreadLaunchServices, layer,
};
use ortres_orchestration::worktree_setup_tracker::{self, WorktreeSetupTracker};
use ortres_protocol::server::ChunkStream;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use serde_json::json;

use super::node_instances::NodeInstances;
use super::node_settings::NodeServerSettings;
use crate::node_calls::NodeCalls;
use crate::orchestrator_host_ports::launch::{
    LaunchPorts, LaunchedProviders, is_git_clone_progress_line,
};

/// How long the preparations have to clean up. The agents still have to end after them.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

pub struct NodeLaunches {
    pub launches: Arc<ThreadLaunchService>,
    pub setups: WorktreeSetupTracker,
}

impl NodeLaunches {
    pub fn new(
        runtime: &OrchestrationRuntime,
        ports: LaunchPorts,
        providers: NodeInstances,
        node: Arc<NodeCalls>,
    ) -> Self {
        let setups = worktree_setup_tracker::make();
        let stores = &runtime.stores;
        let launches = layer(ThreadLaunchServices {
            threads: Arc::clone(&runtime.threads) as _,
            projects: ports.projects,
            clone_tracker: ports.clones,
            setup_tracker: setups.clone(),
            terminals: ports.terminals,
            git: ports.git,
            checkpoint_store: ports.checkpoint_store,
            setup_scripts: ports.setup_scripts,
            provider_registry: Arc::new(LaunchedProviders(providers)),
            server_settings: Arc::new(NodeServerSettings(node)),
            // Node keeps the threads under a policy (OrtresdOrchestration.ts).
            max_runtime_mode: None,
            text_generation: ports.text_generation,
            receipts: Arc::new(stores.sql.clone()),
            ids: Arc::new(IdAllocatorV2::default()),
            event_sink: Arc::clone(&stores.event_sink),
            managed_folders: ports.managed_folders,
            task_folders: ports.task_folders,
            clock: Arc::clone(&stores.clock),
            is_git_clone_progress_line,
        });
        Self {
            launches: Arc::new(launches),
            setups,
        }
    }

    /// Ends the preparations, before what their clean-up writes to stops.
    pub async fn stop(&self) {
        // While Windows closes ortresd, the threads after it need the time more.
        let limit = crate::shutdown::within(STOP_TIMEOUT, Duration::from_secs(3));
        let closed = tokio::time::timeout(limit, self.launches.close()).await;
        if closed.is_err() {
            tracing::warn!("a workspace was still being prepared when ortresd stopped");
        }
    }

    /// The setup card of a thread, then each change of it.
    pub fn follow_setup(&self, thread_id: &str) -> ChunkStream {
        let setup = self.setups.stream(thread_id);
        setup.map(|snapshot| Ok(vec![json!(snapshot)])).boxed()
    }
}
