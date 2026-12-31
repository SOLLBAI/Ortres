#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::node_calls::test_link::FakeLink as _;
use std::collections::HashMap;
use std::sync::Mutex as SyncMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use ortres_protocol::{CauseReason, Exit};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::vcs_write::{Held, WRITE_LEASE, WRITE_LEASE_RENEW, WRITE_RELEASE};
use crate::watch_directory_replacements::AbortOnDrop;

/// `CONCURRENCY` of OrtresdNodeRequests.ts: how many requests Node runs at once, not counting
/// renewals and releases.
const SLOTS: usize = 8;

type Guards = Arc<SyncMutex<HashMap<String, tokio::sync::OwnedMutexGuard<()>>>>;

/// Node's side of the leases on its file locks (OrtresdWriteLeases.ts). Each request it got
/// can be read once it was answered, a lease as soon as it has a slot.
pub struct FakeNode {
    pub calls: Arc<NodeCalls>,
    pub library: Arc<Mutex<()>>,
    pub agent_profiles: Arc<Mutex<()>>,
    pub keybindings: Arc<Mutex<()>>,
    pub settings: Arc<Mutex<()>>,
    refuses: Arc<AtomicBool>,
    guards: Guards,
    requests: UnboundedReceiver<String>,
    served: Option<AbortOnDrop>,
}

impl FakeNode {
    pub fn new() -> Self {
        let calls = Arc::new(NodeCalls::default());
        let (library, agent_profiles) = (Arc::new(Mutex::new(())), Arc::new(Mutex::new(())));
        let keybindings = Arc::new(Mutex::new(()));
        let settings = Arc::new(Mutex::new(()));
        let refuses = Arc::new(AtomicBool::new(false));
        let (sender, requests) = unbounded_channel();
        let mut incoming = calls.subscribe();
        let answering = Arc::clone(&calls);
        let locks = [&library, &agent_profiles, &keybindings, &settings].map(Arc::clone);
        let refusing = Arc::clone(&refuses);
        let guards = Guards::default();
        let slots = Arc::new(tokio::sync::Semaphore::new(SLOTS));
        let held = Arc::clone(&guards);
        let served = tokio::spawn(async move {
            let guards = held;
            while let Some(Ok(batch)) = incoming.next().await {
                for request in batch {
                    let id = request["id"].as_u64().unwrap();
                    let tag = request["tag"].as_str().unwrap().to_owned();
                    let payload = &request["payload"];
                    let lease = payload["leaseId"].as_str().unwrap().to_owned();
                    let success = match tag.as_str() {
                        WRITE_LEASE => {
                            let lock = payload["lock"].as_str().unwrap();
                            let asked = format!("{tag} {lock}");
                            if refusing.load(Ordering::SeqCst) {
                                sender.send(asked).unwrap();
                                let cause = vec![CauseReason::Die(json!("refused"))];
                                answering.answer(id, Exit::Failure(cause));
                                continue;
                            }
                            let lock = match lock {
                                "library" => Arc::clone(&locks[0]),
                                "agentProfiles" => Arc::clone(&locks[1]),
                                "keybindings" => Arc::clone(&locks[2]),
                                "settings" => Arc::clone(&locks[3]),
                                other => panic!("{other}"),
                            };
                            let (guards, answering) = (Arc::clone(&guards), Arc::clone(&answering));
                            let (slots, sender) = (Arc::clone(&slots), sender.clone());
                            tokio::spawn(async move {
                                let _slot = slots.acquire_owned().await.unwrap();
                                let _ = sender.send(asked);
                                let guard = lock.lock_owned().await;
                                guards.lock().unwrap().insert(lease, guard);
                                answering.answer(id, Exit::Success(Value::Null));
                            });
                            continue;
                        }
                        WRITE_LEASE_RENEW => {
                            Value::Bool(guards.lock().unwrap().contains_key(&lease))
                        }
                        WRITE_RELEASE => {
                            guards.lock().unwrap().remove(&lease);
                            Value::Null
                        }
                        other => panic!("{other}"),
                    };
                    answering.answer(id, Exit::Success(success));
                    sender.send(tag).unwrap();
                }
            }
        });
        Self {
            calls,
            library,
            agent_profiles,
            keybindings,
            settings,
            refuses,
            guards,
            requests,
            served: Some(AbortOnDrop(served)),
        }
    }

    pub fn refuse(&self, refuse: bool) {
        self.refuses.store(refuse, Ordering::SeqCst);
    }

    /// Takes every lock back, as for an ortresd that stopped renewing (`LEASE_TTL`).
    pub fn lapse(&self) {
        self.guards.lock().unwrap().clear();
    }

    /// Returns once the request `wanted` was seen.
    pub async fn saw(&mut self, wanted: &str) {
        while self.requests.recv().await.unwrap() != wanted {}
    }

    /// Ends the subscription, as a Node that exits does.
    async fn quit(&mut self) {
        let AbortOnDrop(served) = self.served.as_mut().unwrap();
        served.abort();
        let _ = served.await;
    }
}

#[tokio::test]
async fn waits_for_nodes_write_and_makes_node_wait_for_its_own() {
    for (files, lock) in [
        (SharedFiles::Library, "library"),
        (SharedFiles::AgentProfiles, "agentProfiles"),
        (SharedFiles::Keybindings, "keybindings"),
        (SharedFiles::Settings, "settings"),
    ] {
        let mut node = FakeNode::new();
        let nodes = match files {
            SharedFiles::Library => Arc::clone(&node.library),
            SharedFiles::AgentProfiles => Arc::clone(&node.agent_profiles),
            SharedFiles::Keybindings => Arc::clone(&node.keybindings),
            SharedFiles::Settings => Arc::clone(&node.settings),
        };
        let nodes_write = Arc::clone(&nodes).lock_owned().await;
        let calls = Arc::clone(&node.calls);
        let mut taking = Box::pin(async move { take_turn(Some(&calls), files).await });
        let asked = format!("{WRITE_LEASE} {lock}");
        tokio::select! {
            _ = &mut taking => panic!("{lock}: took its turn during Node's write"),
            () = node.saw(&asked) => {}
        }
        drop(nodes_write);
        let turn = taking.await.unwrap();
        assert!(turn.is_held());
        assert!(nodes.try_lock().is_err());
        turn.release().await;
        assert!(nodes.try_lock().is_ok());
    }
}

#[tokio::test]
async fn gives_a_dropped_turn_back() {
    let mut node = FakeNode::new();
    let turn = take_turn(Some(&node.calls), SharedFiles::Library).await;
    drop(turn.unwrap());
    node.saw(WRITE_RELEASE).await;
    assert!(node.library.try_lock().is_ok());
}

#[tokio::test]
async fn holds_nothing_when_node_refuses_or_is_gone() {
    let mut node = FakeNode::new();
    node.refuse(true);
    let refused = take_turn(Some(&node.calls), SharedFiles::Library).await;
    assert!(refused.is_none());
    node.refuse(false);
    let turn = take_turn(Some(&node.calls), SharedFiles::Library).await;
    turn.unwrap().release().await;

    node.quit().await;
    let gone = take_turn(Some(&node.calls), SharedFiles::Library).await;
    assert!(gone.is_none());
    let alone = take_turn(None, SharedFiles::Library).await;
    assert!(alone.unwrap().is_held());
}

#[tokio::test]
async fn renews_and_gives_back_while_every_slot_of_node_waits() {
    let mut node = FakeNode::new();
    let turn = take_turn(Some(&node.calls), SharedFiles::Library).await;
    let turn = turn.unwrap();
    // The turn's own request, so the loop below counts only the waiting ones.
    node.saw(&format!("{WRITE_LEASE} library")).await;
    let mut waiting = Vec::new();
    for _ in 0..SLOTS {
        let calls = Arc::clone(&node.calls);
        waiting.push(tokio::spawn(async move {
            WriteLease::acquire(&calls, "", WriteLock::Library).await
        }));
    }
    for _ in 0..SLOTS {
        node.saw(&format!("{WRITE_LEASE} library")).await;
    }
    let lease = turn.lease.as_ref().unwrap();
    assert!(lease.renews().await);
    turn.release().await;
    // Each of them gets the lock once the one before gave it back.
    let given_back = waiting.into_iter().map(|waiting| async {
        let lease = waiting.await.unwrap().unwrap();
        lease.release().await;
    });
    futures::future::join_all(given_back).await;
    assert!(node.library.try_lock().is_ok());
}

#[tokio::test]
async fn a_lock_node_took_back_no_longer_counts_as_held() {
    let node = FakeNode::new();
    let turn = take_turn(Some(&node.calls), SharedFiles::Library).await;
    let turn = turn.unwrap();
    let still_held = turn.still_held();
    assert!(turn.is_held() && still_held());
    node.lapse();
    assert!(!turn.lease.as_ref().unwrap().renews().await);
    assert!(!turn.is_held() && !still_held());
}

#[test]
fn stops_counting_as_held_well_before_node_takes_the_lock_back() {
    let held = Held::default();
    assert!(!held.is_held());
    let ago = |seconds| SystemTime::now().checked_sub(Duration::from_secs(seconds));
    held.set(ago(6));
    assert!(held.is_held());
    held.set(ago(13));
    assert!(!held.is_held());
    held.set(None);
    assert!(!held.is_held());
}
