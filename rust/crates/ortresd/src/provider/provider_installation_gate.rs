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
use tokio::sync::{
    Mutex, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock, Semaphore,
};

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
        let drained = self.drained(instance_ids).await;
        let result = effect.await;
        drop(drained);
        result
    }

    /// The rooms are given back before the turnstiles.
    async fn drained(
        &self,
        instance_ids: &[&str],
    ) -> (Vec<OwnedRwLockWriteGuard<()>>, Vec<OwnedSemaphorePermit>) {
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
        (rooms, turnstiles)
    }
}

const UNCHECKED: &str = "Could not check whether this provider is being updated. Try again";

/// Holds updates off until it is dropped. Its future resolves when that can no longer be told.
pub struct ExecutionPass(BoxFuture<'static, ()>);

impl ExecutionPass {
    /// Runs `work` under the pass, and drops it unfinished once the pass is lost: an update may
    /// start then. The error is like the one of [`ExecutionGate::enter`].
    pub async fn run<T>(self, work: impl Future<Output = T>) -> Result<T, String> {
        tokio::select! {
            biased;
            done = work => Ok(done),
            () = self.0 => Err(UNCHECKED.to_owned()),
        }
    }
}

/// Where a program of a provider instance may start only while no update replaces it.
pub trait ExecutionGate: Send + Sync {
    /// Resolves once no update of the instance's installation is running or waiting. The error is
    /// for the user, without the full stop that adapter errors add.
    fn enter<'a>(&'a self, instance_id: &'a str) -> BoxFuture<'a, Result<ExecutionPass, String>>;
}

impl ExecutionGate for ProviderInstallationGate {
    fn enter<'a>(&'a self, instance_id: &'a str) -> BoxFuture<'a, Result<ExecutionPass, String>> {
        self.room(instance_id)
            .map(|room| {
                let held = async move {
                    let _room = room;
                    std::future::pending().await
                };
                Ok(ExecutionPass(held.boxed()))
            })
            .boxed()
    }
}

/// Where an update replaces the installation of provider instances.
pub trait UpdateGate: Send + Sync {
    /// Waits for the instances' in-flight work and keeps new work out until the answer is
    /// dropped. The error is for the user.
    fn drain<'a>(
        &'a self,
        instance_ids: &'a [&'a str],
    ) -> BoxFuture<'a, Result<Box<dyn Any + Send>, String>>;
}

impl UpdateGate for ProviderInstallationGate {
    fn drain<'a>(
        &'a self,
        instance_ids: &'a [&'a str],
    ) -> BoxFuture<'a, Result<Box<dyn Any + Send>, String>> {
        self.drained(instance_ids)
            .map(|drained| Ok(Box::new(drained) as Box<dyn Any + Send>))
            .boxed()
    }
}

const UPDATE_HOLD: LeaseTags = LeaseTags {
    acquire: "providerUpdateHold",
    renew: "providerUpdateHoldRenew",
    release: "providerUpdateHoldRelease",
};
/// Past the week that Node waits for running work.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(7 * 24 * 60 * 60 + 60);

impl UpdateGate for NodeInstallationGate {
    fn drain<'a>(
        &'a self,
        instance_ids: &'a [&'a str],
    ) -> BoxFuture<'a, Result<Box<dyn Any + Send>, String>> {
        async move {
            let payload = json!({ "providerInstanceIds": instance_ids });
            let node = Arc::clone(&self.0);
            let held = NodeLease::acquire(node, &UPDATE_HOLD, payload, UPDATE_TIMEOUT).await;
            let (lease, _) = held.ok_or("Could not wait for running provider work. Try again.")?;
            Ok(Box::new(lease) as Box<dyn Any + Send>)
        }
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
            let (mut lease, _) = held.ok_or_else(|| UNCHECKED.to_owned())?;
            Ok(ExecutionPass(async move { lease.lapsed().await }.boxed()))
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

    #[tokio::test(start_paused = true)]
    async fn ends_work_once_node_no_longer_holds_the_gate() {
        let node = Arc::new(NodeCalls::default());
        let mut requests = node.subscribe();
        let answers = Arc::clone(&node);
        tokio::spawn(async move {
            let mut renewals = 0;
            while let Some(Ok(batch)) = requests.next().await {
                for request in batch {
                    let renewal = request["tag"] == "providerExecutionHoldRenew";
                    renewals += usize::from(renewal);
                    let held = json!(!renewal || renewals < 3);
                    answers.answer(request["id"].as_u64().unwrap(), Exit::Success(held));
                }
            }
        });
        let gate = NodeInstallationGate(node);
        let kept = gate.enter(INSTANCE_ID).await.unwrap();
        assert_eq!(kept.run(async { "opened" }).await, Ok("opened"));

        let (opening, mut opened) = tokio::sync::oneshot::channel::<()>();
        let lost = gate.enter(INSTANCE_ID).await.unwrap();
        let work = async move {
            let _process = opening;
            std::future::pending::<()>().await
        };
        assert_eq!(lost.run(work).await, Err(UNCHECKED.to_owned()));
        assert_eq!(
            opened.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
    }

    #[tokio::test]
    async fn a_hold_that_node_does_not_confirm_runs_out() {
        let held = crate::vcs_write::Held::default();
        let sent_at = std::time::SystemTime::now() - crate::vcs_write::HELD_FOR;
        held.set(Some(sent_at + Duration::from_millis(500)));
        assert!(held.is_held());
        held.lapsed().await;
        assert!(!held.is_held());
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
