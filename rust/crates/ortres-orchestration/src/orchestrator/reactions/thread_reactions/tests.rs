#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;

use tokio::sync::mpsc;

use super::ThreadReactions;
use crate::orchestrator::scope;

/// Enough to use up tokio's cooperative budget, which ends a poll before it reaches a lock.
const EVENTS: usize = 5_000;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_threads_reactions_run_in_event_order() {
    let (_scope, fibers) = scope::make();
    let reactions = ThreadReactions::new(fibers.clone());
    let (store, mut stored) = mpsc::unbounded_channel();
    let (react, mut reacted) = mpsc::unbounded_channel();
    fibers.fork(async move {
        while let Some(event) = stored.recv().await {
            let react = react.clone();
            reactions.run("a", async move {
                tokio::task::yield_now().await;
                react.send(event).unwrap();
            });
        }
    });
    for event in 0..EVENTS {
        store.send(event).unwrap();
    }
    let mut order = Vec::new();
    while order.len() < EVENTS {
        order.push(reacted.recv().await.unwrap());
    }
    let late = order.windows(2).filter(|pair| pair[0] > pair[1]).count();
    assert_eq!(late, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reaction_that_panics_ends_nothing_else() {
    let (_scope, fibers) = scope::make();
    let reactions = ThreadReactions::new(fibers.clone());
    let (store, mut stored) = mpsc::unbounded_channel();
    let (react, mut reacted) = mpsc::unbounded_channel();
    fibers.fork(async move {
        while let Some((thread_id, event)) = stored.recv().await {
            let react = react.clone();
            reactions.run(thread_id, async move {
                assert_ne!(event, 1, "this reaction panics");
                react.send(event).unwrap();
            });
        }
    });
    for stored in [("a", 1), ("a", 2), ("b", 3)] {
        store.send(stored).unwrap();
    }
    let mut events = [reacted.recv().await.unwrap(), reacted.recv().await.unwrap()];
    events.sort_unstable();
    assert_eq!(events, [2, 3]);
}

/// What waits holds the orchestrator, which holds the line.
#[tokio::test]
async fn closing_the_scope_frees_the_reactions_that_wait() {
    let (scope, fibers) = scope::make();
    let reactions = Arc::new(ThreadReactions::new(fibers));
    reactions.run("a", std::future::pending());
    let held = Arc::clone(&reactions);
    reactions.run("a", async move { drop(held) });
    tokio::task::yield_now().await;
    let watched = Arc::downgrade(&reactions);
    drop((reactions, scope));
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(watched.upgrade().is_none());
}
