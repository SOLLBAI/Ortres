#![allow(dead_code)]

//! What the terminal host needs of Node (apps/server/src/ortresd/OrtresdTerminals.ts): the
//! workspace leases, the provider settings with their secrets, and the port scanner.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::node_calls::NodeCalls;
use crate::terminal_host::{LaunchHooks, TerminalPorts};
use crate::terminal_session::{OpenInput, TerminalError};
use crate::terminal_wire::session_key;
use crate::vcs_write::{WriteLease, WriteLock};

pub const PROVIDER_ENVIRONMENT: &str = "terminalProviderEnvironment";
pub const PORTS: &str = "terminalPorts";
/// The restore half of `makePrepareTerminalLaunch` in
/// apps/server/src/workspace/restoreMissingWorktree.ts.
pub const RESTORE_WORKTREE: &str = "terminalRestoreWorktree";
/// Node does not limit a restore: it can check out a large repository.
const RESTORE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Past Node's own 40 s limit on an answer (`HANDLER_TIMEOUT`).
const ENVIRONMENT_TIMEOUT: Duration = Duration::from_secs(45);
/// Node waits 30 s for the lock (`ACQUIRE_TIMEOUT` in OrtresdWriteLeases.ts). An attempt this long
/// found it busy; `withWorkspaceLease` itself waits without a limit, so another follows.
const BUSY_AFTER: Duration = Duration::from_secs(29);

pub struct NodeLaunch {
    node: Arc<NodeCalls>,
}

impl NodeLaunch {
    pub fn new(node: Arc<NodeCalls>) -> Self {
        Self { node }
    }
}

fn unavailable(provider_instance_id: &str) -> TerminalError {
    TerminalError::Unavailable(format!(
        "Node did not answer with the environment of provider instance {provider_instance_id}"
    ))
}

/// A `TerminalError` as Node encoded it. The answer can hold secrets, so nothing else of it is kept.
fn environment_error(provider_instance_id: &str, error: &Value) -> TerminalError {
    let provider_instance_id = provider_instance_id.to_owned();
    match error["_tag"].as_str() {
        Some("TerminalProviderInstanceNotFoundError") => TerminalError::ProviderInstanceNotFound {
            provider_instance_id,
        },
        Some("TerminalProviderEnvironmentError") => {
            let cause = &error["cause"];
            let message = cause["message"].as_str().or_else(|| cause.as_str());
            TerminalError::ProviderEnvironment {
                provider_instance_id,
                cause: message.unwrap_or_default().to_owned(),
            }
        }
        _ => unavailable(&provider_instance_id),
    }
}

impl LaunchHooks for NodeLaunch {
    fn lease<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Box<dyn Send>, String>> {
        Box::pin(async move {
            loop {
                let asked_at = Instant::now();
                let lease = WriteLease::acquire(&self.node, path, WriteLock::Workspace).await;
                if let Some(lease) = lease {
                    return Ok(Box::new(lease) as Box<dyn Send>);
                }
                if asked_at.elapsed() < BUSY_AFTER {
                    return Err(format!("Node gave no workspace lease for {path}"));
                }
            }
        })
    }

    fn restore<'a>(&'a self, input: &'a OpenInput) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let mut payload = json!({ "threadId": input.thread_id, "cwd": input.cwd });
            if let Some(worktree_path) = &input.worktree_path {
                payload["worktreePath"] = json!(worktree_path);
            }
            let restored = self.node.call(RESTORE_WORKTREE, payload, RESTORE_TIMEOUT);
            restored.await == Ok(json!(true))
        })
    }

    fn provider_env<'a>(
        &'a self,
        provider_instance_id: &'a str,
        env: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<Vec<(String, String)>, TerminalError>> {
        Box::pin(async move {
            let env: Map<String, Value> = env
                .iter()
                .map(|(name, value)| (name.clone(), json!(value)))
                .collect();
            let payload = json!({ "providerInstanceId": provider_instance_id, "env": env });
            let answer = self
                .node
                .call(PROVIDER_ENVIRONMENT, payload, ENVIRONMENT_TIMEOUT)
                .await
                .map_err(|_| unavailable(provider_instance_id))?;
            if let Some(error) = answer.get("error") {
                return Err(environment_error(provider_instance_id, error));
            }
            answer["env"]
                .as_object()
                .and_then(|env| {
                    env.iter()
                        .map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                        .collect()
                })
                .ok_or_else(|| unavailable(provider_instance_id))
        })
    }
}

/// The newest value of each terminal, for a reader that may fall behind: it grows with the
/// terminals, not with what happens in them.
#[derive(Default)]
pub struct Newest {
    pending: Mutex<VecDeque<(String, Value)>>,
    ready: Notify,
}

impl Newest {
    fn pending(&self) -> MutexGuard<'_, VecDeque<(String, Value)>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn put(&self, key: String, value: Value) {
        let mut pending = self.pending();
        pending.retain(|(waiting, _)| *waiting != key);
        pending.push_back((key, value));
        drop(pending);
        self.ready.notify_one();
    }

    pub async fn next(&self) -> Value {
        loop {
            let first = self.pending().pop_front();
            if let Some((_, value)) = first {
                return value;
            }
            self.ready.notified().await;
        }
    }
}

/// Tells Node's port scanner, one call at a time: an ended terminal must not come back.
pub struct NodePorts {
    changes: Arc<Newest>,
    sender: JoinHandle<()>,
}

impl NodePorts {
    pub fn new(node: Arc<NodeCalls>) -> Self {
        let changes = Arc::new(Newest::default());
        let pending = changes.clone();
        let sender = tokio::spawn(async move {
            loop {
                let change = pending.next().await;
                if node.call(PORTS, change, CALL_TIMEOUT).await.is_err() {
                    tracing::warn!("Node's port scanner missed a change of a terminal");
                }
            }
        });
        Self { changes, sender }
    }

    fn send(&self, thread_id: &str, terminal_id: &str, change: Value) {
        self.changes
            .put(session_key(thread_id, terminal_id), change);
    }
}

impl Drop for NodePorts {
    fn drop(&mut self) {
        self.sender.abort();
    }
}

impl TerminalPorts for NodePorts {
    fn register(&self, thread_id: &str, terminal_id: &str, process_ids: &[u64]) {
        let change = json!({
            "threadId": thread_id, "terminalId": terminal_id, "processIds": process_ids,
        });
        self.send(thread_id, terminal_id, change);
    }

    fn unregister(&self, thread_id: &str, terminal_id: &str) {
        let change = json!({ "threadId": thread_id, "terminalId": terminal_id });
        self.send(thread_id, terminal_id, change);
    }
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
