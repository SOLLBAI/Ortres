//! `server.updateProvider`. Node runs the provider instances, so it keeps the whole update: its
//! locks, the gate that admits no new session, its states and its check of the result
//! (`apps/server/src/ortresd/OrtresdProviderUpdate.ts`). This process runs the program. Node
//! holds the update only while it is renewed here.
//!
//! The program's environment passes through: never log a payload.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::Failure;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_shared::shell::ResolvedSpawnCommand;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::process_runner::ChildProcessSpawner;
use crate::provider::provider_maintenance_runner::{run_resolved_command, update_command_spawner};

pub const METHOD: &str = "server.updateProvider";
pub const SCOPE: &str = "providers:manage";
const START: &str = "providerUpdateStart";
const RENEW: &str = "providerUpdateRenew";
const FINISH: &str = "providerUpdateFinish";
/// Node answers once the update's turn came and its provider work ended, which has no limit.
const WAIT: Duration = Duration::from_secs(24 * 60 * 60);
const RENEW_EVERY: Duration = Duration::from_secs(5);
const RENEW_TIMEOUT: Duration = Duration::from_secs(10);
const STOPPED: &str = "Update stopped before it finished.";

/// The program Node named. Holds the provider's environment: never logged.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    executable: String,
    lock_key: String,
    command: String,
    args: Vec<String>,
    shell: bool,
    /// The whole environment of the program.
    env: HashMap<String, String>,
}

struct Updates {
    node: Arc<NodeCalls>,
    spawner: Arc<dyn ChildProcessSpawner>,
    /// Node's lock ends with Node, while the program goes on here.
    installations: KeyedLock<String>,
}

static HOST: OnceLock<Arc<Updates>> = OnceLock::new();

fn updates(node: Arc<NodeCalls>) -> Arc<Updates> {
    Arc::new(Updates {
        node,
        spawner: Arc::new(update_command_spawner()),
        installations: keyed_lock::make(),
    })
}

pub fn serve(node: Arc<NodeCalls>) {
    HOST.get_or_init(|| updates(node));
}

/// Node decodes the input, and takes back what it does not accept.
pub fn is_valid_input(payload: &Value) -> bool {
    payload.get("provider").is_some_and(Value::is_string)
}

fn update_error(provider: &str, reason: &str) -> Failure {
    Failure::Fail(json!({
        "_tag": "ServerProviderUpdateError",
        "provider": provider,
        "reason": reason,
    }))
}

/// What Node's runner ended with.
fn settled(mut answer: Value, provider: &str) -> Result<Value, Failure> {
    if answer.get("providers").is_some() {
        return Ok(json!({ "providers": answer["providers"].take() }));
    }
    let failed = &answer["failed"];
    Err(update_error(
        failed["provider"].as_str().unwrap_or(provider),
        failed["reason"].as_str().unwrap_or(STOPPED),
    ))
}

impl Updates {
    /// `work`, telling Node meanwhile that this process still runs the update.
    async fn renewing<T>(&self, lease_id: &str, work: impl Future<Output = T>) -> T {
        let renew = async {
            loop {
                tokio::time::sleep(RENEW_EVERY).await;
                let payload = json!({ "leaseId": lease_id });
                // A missed renewal only counts against the update.
                let _ = self.node.call(RENEW, payload, RENEW_TIMEOUT).await;
            }
        };
        tokio::select! {
            biased;
            done = work => done,
            never = renew => match never {},
        }
    }

    fn progress(
        &self,
        lease_id: &str,
    ) -> impl Fn(String) -> BoxFuture<'static, ()> + Send + Sync + use<> {
        let (node, lease_id) = (Arc::clone(&self.node), lease_id.to_owned());
        move |line| {
            let node = Arc::clone(&node);
            let payload = json!({ "leaseId": lease_id, "line": line });
            async move {
                // The next line replaces a lost one.
                let _ = node.call(RENEW, payload, RENEW_TIMEOUT).await;
            }
            .boxed()
        }
    }

    /// Runs the program and says how it ended, as `providerUpdateFinish` takes it.
    async fn run(&self, lease_id: &str, run: Run) -> Value {
        let _installation = self.installations.lock(run.lock_key).await;
        let resolved = ResolvedSpawnCommand {
            command: run.command,
            args: run.args,
            shell: run.shell,
        };
        let on_progress = self.progress(lease_id);
        let result = run_resolved_command(
            self.spawner.as_ref(),
            &run.executable,
            resolved,
            Some(run.env),
            false,
            &on_progress,
        )
        .await;
        match result {
            Ok(result) => json!({
                "leaseId": lease_id,
                "result": {
                    "stdout": result.stdout,
                    "stderr": result.stderr,
                    "exitCode": result.exit_code,
                    "stdoutTruncated": result.stdout_truncated,
                    "stderrTruncated": result.stderr_truncated,
                },
            }),
            Err(error) => json!({ "leaseId": lease_id, "error": error.message }),
        }
    }

    /// Hands back only while no program ran.
    async fn update(&self, input: Value) -> Result<Value, Failure> {
        let provider = input["provider"].as_str().unwrap_or_default().to_owned();
        let stopped = || update_error(&provider, STOPPED);
        let lease_id = uuid::Uuid::new_v4().to_string();
        let payload = json!({ "leaseId": lease_id, "input": input });
        let start = self.node.call(START, payload, WAIT);
        let mut answer = match self.renewing(&lease_id, start).await {
            Ok(answer) => answer,
            // Node did not take the update up.
            Err(NodeCallError::NotConnected | NodeCallError::Busy | NodeCallError::Failed(_)) => {
                return Err(hand_back_because(HandBack::NodeCall));
            }
            // It may hold it still, and would refuse its own second run.
            Err(NodeCallError::Disconnected | NodeCallError::TimedOut) => return Err(stopped()),
        };
        if answer["unsupported"] == true {
            return Err(hand_back_because(HandBack::Unsupported));
        }
        let Some(run) = answer.get_mut("run").map(Value::take) else {
            return settled(answer, &provider);
        };
        let finished = match serde_json::from_value::<Run>(run) {
            Ok(run) => self.renewing(&lease_id, self.run(&lease_id, run)).await,
            Err(_) => json!({ "leaseId": lease_id }),
        };
        let finish = self.node.call(FINISH, finished, WAIT);
        let answer = self.renewing(&lease_id, finish).await;
        settled(answer.map_err(|_| stopped())?, &provider)
    }
}

/// Answers a client, whose scope the caller has checked. The update goes on when the client goes
/// away: an installer cannot be safely stopped half way.
pub async fn update_here(payload: Value) -> Result<Value, Failure> {
    let host = HOST.get().cloned();
    let host = host.ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
    outlive(host, payload).await
}

async fn outlive(host: Arc<Updates>, payload: Value) -> Result<Value, Failure> {
    let provider = payload["provider"].as_str().unwrap_or_default().to_owned();
    let task = tokio::spawn(async move { host.update(payload).await });
    let done = task.await;
    done.unwrap_or_else(|_| Err(update_error(&provider, STOPPED)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "server_update_provider_tests.rs"]
mod tests;
