//! What ends with the service, and what a failure leaves running. TypeScript has no such cases:
//! its scopes and causes do this by themselves.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::FutureExt;
use serde_json::json;

use super::fixture::{
    BranchCall, BranchHook, Harness, MINUTE_MS, Options, at_now, background_ended,
    make_branch_pull_request, make_thread, opens_on_dispatch, settings,
};
use crate::provider_session_manager::test_fixture::clock::{Latch, settle};

/// Says whether the future that holds it was dropped.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A `branchPullRequest` that never answers.
fn hangs(started: &Latch, dropped: &Arc<AtomicBool>) -> Option<BranchHook> {
    let (started, dropped) = (started.clone(), Arc::clone(dropped));
    Some(Arc::new(move |_: BranchCall| {
        let flag = DropFlag(Arc::clone(&dropped));
        started.open();
        async move {
            let _flag = flag;
            std::future::pending().await
        }
        .boxed()
    }))
}

#[tokio::test]
async fn a_dropped_service_ends_its_sweep_and_its_timer_and_frees_what_it_held() {
    let (started, dropped) = (Latch::default(), Arc::new(AtomicBool::new(false)));
    let harness = Harness::new(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": null }))),
        branch_pull_request: hangs(&started, &dropped),
        ..at_now(vec![make_thread("held", json!({ "branch": "feature" }))])
    })
    .await;
    harness.service.start().await.unwrap();
    harness.world.activation.open();
    started.wait().await;
    let Harness { world, service } = harness;
    // A second sweep of the thread waits on the same lookup when the service goes.
    world.publish_event(background_ended("event:held", "held", "run:held"));
    settle().await;
    let reads = world.candidate_reads.lock().unwrap().len();
    assert_eq!(reads, 2);
    drop(service);
    settle().await;
    assert!(dropped.load(Ordering::SeqCst), "the lookup still runs");
    assert_eq!(Arc::strong_count(&world), 1, "a fiber outlived the service");
    world.publish_event(background_ended("event:late", "held", "run:held"));
    world.publish_merge();
    world.clock.adjust(5 * MINUTE_MS).await;
    assert_eq!(world.candidate_reads.lock().unwrap().len(), reads);
    assert!(world.commands().is_empty());
}

#[tokio::test]
async fn a_service_dropped_before_it_is_in_charge_never_sweeps() {
    let harness = Harness::new(at_now(vec![make_thread("idle", json!({}))])).await;
    harness.service.start().await.unwrap();
    settle().await;
    let Harness { world, service } = harness;
    drop(service);
    world.activation.open();
    settle().await;
    assert!(world.candidate_reads.lock().unwrap().is_empty());
    assert_eq!(Arc::strong_count(&world), 1, "a fiber outlived the service");
}

#[tokio::test]
async fn a_panic_in_one_lookup_leaves_the_other_threads_and_the_next_sweep_running() {
    let panics = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&panics);
    let branch_pull_request: BranchHook = Arc::new(move |call: BranchCall| {
        let is_broken = call.branch == "broken";
        if is_broken {
            counted.fetch_add(1, Ordering::SeqCst);
        }
        async move {
            assert!(!is_broken, "the lookup broke");
            Ok(Some(make_branch_pull_request("merged")))
        }
        .boxed()
    });
    let dispatched = Latch::default();
    let harness = Harness::started(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": null }))),
        branch_pull_request: Some(branch_pull_request),
        on_dispatch: opens_on_dispatch(&dispatched),
        ..at_now(vec![
            make_thread("broken", json!({ "branch": "broken" })),
            make_thread("healthy", json!({ "branch": "healthy" })),
        ])
    })
    .await;
    assert!(dispatched.is_open());
    assert_eq!(harness.world.settled_ids(), ["healthy"]);
    harness.minute_sweep().await;
    assert_eq!(harness.world.settled_ids(), ["healthy", "healthy"]);
    // A lookup that failed waits its turn like a branch without a pull request.
    assert_eq!(panics.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn events_during_a_threads_sweep_sweep_it_once_more() {
    let (started, release) = (Latch::default(), Latch::default());
    let branch_pull_request: BranchHook = {
        let (started, release) = (started.clone(), release.clone());
        Arc::new(move |_: BranchCall| {
            started.open();
            let released = release.wait();
            async move {
                released.await;
                Ok(None)
            }
            .boxed()
        })
    };
    let harness = Harness::started(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": null }))),
        branch_pull_request: Some(branch_pull_request),
        ..at_now(Vec::new())
    })
    .await;
    let world = &harness.world;
    world.set_threads(vec![make_thread("busy", json!({ "branch": "feature" }))]);
    world.publish_event(background_ended("event:1", "busy", "run:busy"));
    started.wait().await;
    for event_id in ["event:2", "event:3"] {
        world.publish_event(background_ended(event_id, "busy", "run:busy"));
    }
    settle().await;
    let reads = || world.candidate_reads.lock().unwrap().clone();
    let busy = Some("busy".to_owned());
    assert_eq!(reads(), [None, busy.clone()]);
    release.open();
    settle().await;
    harness.service.drain().await;
    assert_eq!(reads(), [None, busy.clone(), busy]);
}
