//! The providers as Node keeps them (`orchestrator_runtime/node_instances.rs`).

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::OrchestratorMcpProviders;
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::node_instances::{KnownInstances, REFRESH, REFRESH_TIMEOUT};
use crate::server_refresh_providers::RUN;

pub struct NodeProviders {
    known: KnownInstances,
    node: Arc<NodeCalls>,
}

impl NodeProviders {
    pub fn new(known: KnownInstances, node: Arc<NodeCalls>) -> Self {
        Self { known, node }
    }
}

impl OrchestratorMcpProviders for NodeProviders {
    fn get_providers(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async { self.known.providers() })
    }

    fn refresh_instance<'a>(&'a self, instance_id: &'a str) -> BoxFuture<'a, Vec<Value>> {
        Box::pin(async move {
            let request = json!({ "instanceId": instance_id });
            let refreshed = self.node.call(REFRESH, request, REFRESH_TIMEOUT).await;
            let mut providers = self.known.providers();
            // Without an answer the last status stands.
            if let Ok(refreshed) = refreshed
                && refreshed.is_object()
                && let Some(provider) = providers
                    .iter_mut()
                    .find(|provider| provider["instanceId"] == instance_id)
            {
                *provider = refreshed;
            }
            providers
        })
    }

    fn refresh_workspace_snapshot<'a>(
        &'a self,
        instance_id: &'a str,
        cwd: &'a str,
        _scan_cwd: &'a str,
    ) -> BoxFuture<'a, Option<Vec<Value>>> {
        Box::pin(scan_workspace(&self.node, instance_id, cwd))
    }
}

/// The providers after a scan of `cwd`, whose scan directory the registry looks up itself. `None`
/// with a Node behind this process, which scans for the tools it answers.
pub async fn scan_workspace(node: &NodeCalls, instance_id: &str, cwd: &str) -> Option<Vec<Value>> {
    if !node.answers_here() {
        return None;
    }
    let request = json!({ "instanceId": instance_id, "cwd": cwd });
    let mut answer = node.call(RUN, request, REFRESH_TIMEOUT).await.ok()?;
    match answer["providers"].take() {
        Value::Array(providers) => Some(providers),
        _ => None,
    }
}
