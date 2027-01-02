//! `server.prepareAcpRegistryAgent`: `prepare` in AcpRegistrySupport.ts.
//!
//! Node may prepare, launch or uninstall the same agent, so nothing is installed without a lease
//! on the agent's install permit. Before the lease every failure hands the request back. With it
//! files may have changed, so a failure is the answer, in Node's words.
//!
//! The install stops, and cleans up before the lease goes back, once its client is gone or Node
//! no longer confirms the lease.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use ortres_protocol::Failure;
use ortres_provider::provider_acp_registry::server_acp_registry_support::paths::resolve_acp_registry_distribution;
use ortres_provider::provider_acp_registry::server_acp_registry_support::{
    AcpRegistryError, is_bounded_agent_id, resolve_acp_registry_platform_target,
};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::install::{Installer, Stop, install_failed};
use super::{ACQUIRE_TIMEOUT, AcpRegistryCatalog, CALL_TIMEOUT, RENEW_EVERY, now_ms};
use crate::methods::{Deferred, hand_back_because};
use crate::node_calls::NodeCalls;
use crate::vcs_write::Held;

pub const PREPARE_LEASE: &str = "acpRegistryPrepareLease";
pub const PREPARE_LEASE_RENEW: &str = "acpRegistryPrepareLeaseRenew";
pub const PREPARE_LEASE_RELEASE: &str = "acpRegistryPrepareLeaseRelease";

/// Stops the install when the request's future is dropped.
pub(crate) struct StopOnDrop(pub(crate) Arc<watch::Sender<bool>>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

impl AcpRegistryCatalog {
    pub async fn prepare(&self, node: &Arc<NodeCalls>, payload: &Value) -> Result<Value, Failure> {
        let environment = crate::usage_instances::node_environment()
            .ok_or_else(|| hand_back_because(Deferred::Unsupported))?;
        self.prepare_in(node, payload, environment.into_iter().collect())
            .await
    }

    pub(super) async fn prepare_in(
        &self,
        node: &Arc<NodeCalls>,
        payload: &Value,
        environment: HashMap<String, String>,
    ) -> Result<Value, Failure> {
        let agent_id = payload["agentId"].as_str().unwrap_or_default();
        // The id becomes a path.
        if !is_bounded_agent_id(agent_id) {
            return Err(hand_back_because(Deferred::Gate));
        }
        let unsupported = || hand_back_because(Deferred::Unsupported);
        let refused = |reason: &str, detail: String| {
            let reason = reason.to_owned();
            failure(&AcpRegistryError { reason, detail })
        };
        let index = match self.refreshed_index(now_ms()).await {
            Some(index) => index,
            None => self.cached_index().await?,
        };
        let host = self
            .host(node, &index)
            .await
            .ok_or_else(|| hand_back_because(Deferred::NodeCall))?;
        let platform_target =
            resolve_acp_registry_platform_target(&host.platform, &host.architecture);
        let agent = index
            .agents
            .iter()
            .find(|agent| agent.id == agent_id)
            .cloned()
            .ok_or_else(|| {
                let detail = format!("ACP Registry does not contain agent '{agent_id}'.");
                refused("agent_not_found", detail)
            })?;
        let distribution = resolve_acp_registry_distribution(&agent, "auto", platform_target);
        let distribution = distribution.ok_or_else(|| {
            let reason = match platform_target {
                None => "unsupported_platform",
                Some(_) => "unsupported_distribution",
            };
            let detail = format!(
                "ACP Registry agent {} has no compatible distribution for {}-{}.",
                agent.id, host.platform, host.architecture
            );
            refused(reason, detail)
        })?;

        let stopping = Arc::new(watch::Sender::new(false));
        let _stop_with_request = StopOnDrop(stopping.clone());
        let held = Arc::new(Held::default());
        let stop = Stop::new(stopping.subscribe(), Some(held.clone()));
        let installer = Installer {
            platform: host.platform,
            platform_target,
            environment,
            tools_dir: self.tools_dir.to_str().ok_or_else(unsupported)?.to_owned(),
            receipts_dir: self.cache_file.with_file_name("package-installs"),
            open_archive: self.open_archive.clone(),
            stop: stop.clone(),
        };
        let node = node.clone();
        let stopped_error = install_failed(format!(
            "Could not install ACP Registry agent {}.",
            agent.id
        ));
        let failed = failure(&stopped_error);
        tokio::spawn(async move {
            let Some(lease) = PrepareLease::acquire(&node, &agent.id, held, stopping, &stop).await
            else {
                let error = if stop.is_stopped() {
                    stopped_error
                } else {
                    AcpRegistryError {
                        reason: "install_failed".to_owned(),
                        detail: "Another action is still using this. Try again when it is done."
                            .to_owned(),
                    }
                };
                return Err(failure(&error));
            };
            let installed = installer.install(&agent, &distribution).await;
            let stopped = stop.is_stopped();
            let reserved =
                (installed.is_ok() && distribution.kind == "binary").then_some(&agent.id);
            lease.release(reserved).await;
            match installed {
                Ok(_) => Ok(json!({
                    "agentId": agent.id,
                    "version": agent.version,
                    "distribution": distribution.kind,
                    "prepared": true,
                })),
                Err(_) if stopped => Err(failure(&stopped_error)),
                Err(error) => Err(failure(&error)),
            }
        })
        .await
        .unwrap_or(Err(failed))
    }
}

/// `toAcpRegistryOperationError`, as its `Schema.Defect` cause goes over the wire.
pub(super) fn failure(error: &AcpRegistryError) -> Failure {
    Failure::Fail(json!({
        "_tag": "AcpRegistryOperationError",
        "reason": error.reason,
        "message": error.detail,
        "cause": { "name": "AcpRegistryError", "message": error.detail },
    }))
}

/// The agent's install permit in Node, held until `release`.
struct PrepareLease {
    node: Arc<NodeCalls>,
    id: String,
    renewer: tokio::task::JoinHandle<()>,
}

impl PrepareLease {
    /// `None` when Node did not give it, or the request stopped first. Nothing is held then.
    async fn acquire(
        node: &Arc<NodeCalls>,
        agent_id: &str,
        held: Arc<Held>,
        stopping: Arc<watch::Sender<bool>>,
        stop: &Stop,
    ) -> Option<Self> {
        let id = uuid::Uuid::new_v4().to_string();
        let payload = json!({ "leaseId": id, "agentId": agent_id });
        let given = tokio::select! {
            biased;
            () = stop.requested() => false,
            given = node.call(PREPARE_LEASE, payload, ACQUIRE_TIMEOUT) => given.is_ok(),
        };
        // The wait may have used up the lease's time, so it counts from a renewal.
        if !given || renew(node, &id, &held).await != Some(true) {
            // Cancels an acquisition still running in Node, or a lease it took late.
            give_back(node, json!({ "leaseId": id })).await;
            return None;
        }
        let renewer = tokio::spawn({
            let (node, id) = (node.clone(), id.clone());
            async move {
                loop {
                    tokio::time::sleep(RENEW_EVERY).await;
                    // One slow answer must not end an install that takes minutes.
                    let renewed = renew(&node, &id, &held).await;
                    if renewed == Some(false) || !held.is_held() {
                        stopping.send_replace(true);
                        return;
                    }
                }
            }
        });
        Some(Self {
            node: node.clone(),
            id,
            renewer,
        })
    }

    /// Node reserves the binary of `prepared` before it gives the permit back.
    async fn release(self, prepared: Option<&String>) {
        self.renewer.abort();
        let mut payload = json!({ "leaseId": self.id });
        if let Some(agent_id) = prepared {
            payload["preparedAgentId"] = json!(agent_id);
        }
        give_back(&self.node, payload).await;
    }
}

/// Whether Node still has the lease; `None` when it did not say.
async fn renew(node: &NodeCalls, id: &str, held: &Held) -> Option<bool> {
    let sent_at = SystemTime::now();
    let answer = node
        .call(PREPARE_LEASE_RENEW, json!({ "leaseId": id }), CALL_TIMEOUT)
        .await
        .ok()?;
    let renewed = answer == Value::Bool(true);
    held.set(renewed.then_some(sent_at));
    Some(renewed)
}

async fn give_back(node: &NodeCalls, payload: Value) {
    let released = node
        .call(PREPARE_LEASE_RELEASE, payload, CALL_TIMEOUT)
        .await;
    if released.is_err() {
        eprintln!("ortresd: Node did not take back an ACP install lease; it lapses on its own");
    }
}

#[cfg(test)]
#[path = "acp_registry_prepare_tests.rs"]
mod tests;
