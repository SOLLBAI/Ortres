#![allow(dead_code)]
//! Provider installation gate, ported from
//! `apps/server/src/provider/ProviderInstallationGate.ts`.

use std::any::Any;
use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::json;
use tokio::sync::{Mutex, OwnedRwLockReadGuard, RwLock, Semaphore};

use crate::node_calls::NodeCalls;
use crate::provider::runtime_hold::{LeaseTags, NodeLease};

pub const ROOM_PERMITS: usize = 9_007_199_254_740_991;

// Executions share `room` and an update drains it. A Semaphore lets a smaller request overtake a
// waiting larger one, so an update first holds `turnstile` and new executions queue behind it.
/// `InstanceGate`.
pub struct InstanceGate {
    pub turnstile: Arc<Semaphore>,
    /// The shared room; executions hold a read guard and an update drains it with a write guard.
    pub room: Arc<RwLock<()>>,
}

pub struct ProviderInstallationGate {
    gates: Mutex<HashMap<String, Arc<InstanceGate>>>,
}

impl ProviderInstallationGate {
    async fn gate_for(&self, instance_id: &str) -> Arc<InstanceGate> {
        let mut gates = self.gates.lock().await;
        if let Some(existing) = gates.get(instance_id) {
            return Arc::clone(existing);
        }
        let gate = Arc::new(InstanceGate {
            turnstile: Arc::new(Semaphore::new(1)),
            room: Arc::new(RwLock::new(())),
        });
        gates.insert(instance_id.to_owned(), Arc::clone(&gate));
        gate
    }

    /// Runs provider work once no update of the instance's installation is running or waiting.
    pub async fn execute<A, E, F>(&self, instance_id: &str, effect: F) -> Result<A, E>
    where
        F: Future<Output = Result<A, E>>,
    {
        let room = self.room(instance_id).await;
        let result = effect.await;
        drop(room);
        result
    }

    async fn room(&self, instance_id: &str) -> OwnedRwLockReadGuard<()> {
        let gate = self.gate_for(instance_id).await;
        if let Ok(permit) = gate.turnstile.clone().acquire_owned().await {
            drop(permit);
        }
        gate.room.clone().read_owned().await
    }

    /// Runs an installation update after the instances' in-flight work, excluding new work.
    pub async fn update<A, E, F>(&self, instance_ids: &[&str], effect: F) -> Result<A, E>
    where
        F: Future<Output = Result<A, E>>,
    {
        // A stable order keeps two updates that share instances from deadlocking.
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        for instance_id in instance_ids {
            ids.insert(*instance_id);
        }
        let mut instance_gates: Vec<Arc<InstanceGate>> = Vec::new();
        for instance_id in ids {
            instance_gates.push(self.gate_for(instance_id).await);
        }
        let mut turnstiles = Vec::with_capacity(instance_gates.len());
        for gate in &instance_gates {
            if let Ok(permit) = gate.turnstile.clone().acquire_owned().await {
                turnstiles.push(permit);
            }
        }
        let mut rooms = Vec::with_capacity(instance_gates.len());
        for gate in &instance_gates {
            rooms.push(gate.room.clone().write_owned().await);
        }
        let result = effect.await;
        drop(rooms);
        drop(turnstiles);
        result
    }
}

/// Holds updates off until it is dropped.
pub type ExecutionPass = Box<dyn Any + Send + Sync>;

/// Where a program of a provider instance may start only while no update replaces it.
pub trait ExecutionGate: Send + Sync {
    /// Resolves once no update of the instance's installation is running or waiting. The error is
    /// for the user, without the full stop that adapter errors add.
    fn enter<'a>(&'a self, instance_id: &'a str) -> BoxFuture<'a, Result<ExecutionPass, String>>;
}

impl ExecutionGate for ProviderInstallationGate {
    fn enter<'a>(&'a self, instance_id: &'a str) -> BoxFuture<'a, Result<ExecutionPass, String>> {
        self.room(instance_id)
            .map(|room| Ok(Box::new(room) as ExecutionPass))
            .boxed()
    }
}

const EXECUTION_HOLD: LeaseTags = LeaseTags {
    acquire: "providerExecutionHold",
    renew: "providerExecutionHoldRenew",
    release: "providerExecutionHoldRelease",
};
/// Past the 15 minutes that Node waits for a running update.
const EXECUTION_TIMEOUT: Duration = Duration::from_secs(15 * 60 + 5);

/// The gate of the Node server, which runs the updates
/// (`apps/server/src/ortresd/OrtresdInstallation.ts`).
pub struct NodeInstallationGate(pub Arc<NodeCalls>);

impl ExecutionGate for NodeInstallationGate {
    fn enter<'a>(&'a self, instance_id: &'a str) -> BoxFuture<'a, Result<ExecutionPass, String>> {
        async move {
            let payload = json!({ "providerInstanceId": instance_id });
            let node = Arc::clone(&self.0);
            let held = NodeLease::acquire(node, &EXECUTION_HOLD, payload, EXECUTION_TIMEOUT).await;
            held.map(|(lease, _)| Box::new(lease) as ExecutionPass)
                .ok_or_else(|| {
                    "Could not check whether this provider is being updated. Try again".to_owned()
                })
        }
        .boxed()
    }
}

/// `layer`.
pub fn layer() -> ProviderInstallationGate {
    ProviderInstallationGate {
        gates: Mutex::new(HashMap::new()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use futures::StreamExt as _;
    use ortres_protocol::Exit;
    use pretty_assertions::assert_eq;

    const INSTANCE_ID: &str = "codex";

    #[tokio::test]
    async fn holds_the_gate_of_node_until_the_pass_is_dropped() {
        let node = Arc::new(NodeCalls::default());
        let mut requests = node.subscribe();
        let (answers, asked) = (Arc::clone(&node), tokio::sync::mpsc::unbounded_channel());
        let (tell, mut asked) = asked;
        tokio::spawn(async move {
            while let Some(Ok(batch)) = requests.next().await {
                for request in batch {
                    answers.answer(request["id"].as_u64().unwrap(), Exit::Success(json!(true)));
                    tell.send(request).unwrap();
                }
            }
        });
        let gate = NodeInstallationGate(node);
        let pass = gate.enter(INSTANCE_ID).await.unwrap();
        let acquired = asked.recv().await.unwrap();
        assert_eq!(acquired["tag"], "providerExecutionHold");
        assert_eq!(acquired["payload"]["providerInstanceId"], INSTANCE_ID);
        let renewed = asked.recv().await.unwrap();
        assert_eq!(renewed["tag"], "providerExecutionHoldRenew");
        assert!(asked.try_recv().is_err());
        drop(pass);
        let released = asked.recv().await.unwrap();
        assert_eq!(released["tag"], "providerExecutionHoldRelease");
        assert_eq!(
            released["payload"]["leaseId"],
            acquired["payload"]["leaseId"]
        );
    }

    #[tokio::test]
    async fn lets_nothing_start_without_an_answer_of_node() {
        let gate = NodeInstallationGate(Arc::new(NodeCalls::default()));
        assert!(gate.enter(INSTANCE_ID).await.is_err());
    }

    #[tokio::test]
    async fn queues_work_that_starts_while_an_update_waits_for_in_flight_work() {
        let gate = Arc::new(layer());
        let (in_flight_started_tx, in_flight_started_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_in_flight_tx, release_in_flight_rx) = tokio::sync::oneshot::channel::<()>();
        let log: Arc<std::sync::Mutex<Vec<&'static str>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));

        let gate_for_in_flight = Arc::clone(&gate);
        let log_for_in_flight = Arc::clone(&log);
        let in_flight = tokio::spawn(async move {
            gate_for_in_flight
                .execute(INSTANCE_ID, async move {
                    let _ = in_flight_started_tx.send(());
                    let _ = release_in_flight_rx.await;
                    log_for_in_flight
                        .lock()
                        .unwrap()
                        .push("in-flight work finished");
                    Ok::<(), ()>(())
                })
                .await
        });
        in_flight_started_rx.await.expect("in-flight started");

        let gate_for_update = Arc::clone(&gate);
        let log_for_update = Arc::clone(&log);
        let update = tokio::spawn(async move {
            gate_for_update
                .update(&[INSTANCE_ID], async move {
                    log_for_update.lock().unwrap().push("update ran");
                    Ok::<(), ()>(())
                })
                .await
        });
        tokio::task::yield_now().await;

        let gate_for_later = Arc::clone(&gate);
        let log_for_later = Arc::clone(&log);
        let later = tokio::spawn(async move {
            gate_for_later
                .execute(INSTANCE_ID, async move {
                    log_for_later.lock().unwrap().push("later work ran");
                    Ok::<(), ()>(())
                })
                .await
        });
        let _ = release_in_flight_tx.send(());
        in_flight.await.expect("in-flight join").expect("in-flight");
        update.await.expect("update join").expect("update");
        later.await.expect("later join").expect("later");

        assert_eq!(
            *log.lock().unwrap(),
            vec!["in-flight work finished", "update ran", "later work ran"]
        );
    }
}
