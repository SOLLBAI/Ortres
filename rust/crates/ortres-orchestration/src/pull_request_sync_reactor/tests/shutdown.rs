//! What ends with the reactor, and what a failure leaves running. TypeScript has no such cases: its
//! scopes and causes do this by themselves.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt;
use serde_json::{Value, json};

use super::fixture::{
    Harness, MINUTE_MS, Options, SummaryHook, command_ran, key, make_link, make_summary,
    make_thread, sorted_numbers, synced_link, with,
};
use crate::provider_session_manager::test_fixture::clock::{Latch, settle};

/// Says whether the future that holds it was dropped.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_dropped_reactor_ends_its_read_and_its_timer_and_frees_what_it_held() {
    let (started, dropped) = (Latch::default(), Arc::new(AtomicBool::new(false)));
    let summary: SummaryHook = {
        let (started, dropped) = (started.clone(), Arc::clone(&dropped));
        Arc::new(move |_: Value| {
            let flag = DropFlag(Arc::clone(&dropped));
            started.open();
            async move {
                let _flag = flag;
                std::future::pending().await
            }
            .boxed()
        })
    };
    let links = vec![synced_link(
        7,
        json!({ "updatedAt": "2026-08-28T11:59:00.000Z" }),
    )];
    let harness = Harness::new(Options {
        summary: Some(summary),
        ..with(vec![make_thread("agent", links)])
    })
    .await;
    harness.reactor.start();
    harness.world.activation.open();
    started.wait().await;
    let Harness {
        world,
        clock,
        reactor,
    } = harness;
    // A second sweep waits behind the read when the reactor goes.
    reactor.request_sync(&key(7));
    drop(reactor);
    settle().await;
    assert!(dropped.load(Ordering::SeqCst), "the read still runs");
    assert_eq!(Arc::strong_count(&world), 1, "a fiber outlived the reactor");
    let reads = world.snapshot_reads.take_all().len();
    assert_eq!(reads, 1);
    clock.adjust(5 * MINUTE_MS).await;
    assert!(world.snapshot_reads.take_all().is_empty());
    assert!(world.synced().is_empty());
}

#[tokio::test]
async fn a_reactor_dropped_before_it_is_in_charge_reads_nothing() {
    let harness = Harness::new(with(vec![make_thread("agent", vec![make_link(7)])])).await;
    harness.reactor.start();
    settle().await;
    let Harness { world, reactor, .. } = harness;
    drop(reactor);
    world.activation.open();
    settle().await;
    assert!(world.snapshot_reads.take_all().is_empty());
    assert_eq!(Arc::strong_count(&world), 1, "a fiber outlived the reactor");
}

#[tokio::test]
async fn a_panic_in_one_read_leaves_the_other_links_the_next_sweep_and_the_events_running() {
    let summary: SummaryHook = Arc::new(|input: Value| {
        async move {
            assert!(input["number"] != 7, "the read broke");
            Ok(make_summary(&input, json!({})))
        }
        .boxed()
    });
    let harness = Harness::started(Options {
        summary: Some(summary),
        ..with(vec![
            make_thread("broken", vec![make_link(7)]),
            make_thread("healthy", vec![make_link(8)]),
        ])
    })
    .await;
    let world = &harness.world;
    assert_eq!(sorted_numbers(&world.synced()), [8]);
    // It backs off like any other failure: a sweep later, then two sweeps after that.
    harness.sweep_for(3).await;
    assert_eq!(world.reads_of(7), 3);
    world.apply_recorded_syncs();
    world.publish(command_ran("healthy", "gh pr merge 8", "merge"));
    harness.next_reaction().await;
    assert_eq!(world.invalidated_numbers(), [8]);
}

/// What a sweep keeps of a pull request goes once nothing links it.
#[tokio::test]
async fn a_link_that_comes_back_starts_over() {
    let is_missing = Arc::new(AtomicBool::new(true));
    let fails = Arc::clone(&is_missing);
    let harness = Harness::started(Options {
        summary: super::fixture::answers(move |input| {
            if fails.load(Ordering::SeqCst) {
                return Err(super::fixture::missing_summary());
            }
            Ok(make_summary(input, json!({})))
        }),
        ..with(vec![make_thread("one", vec![make_link(7)])])
    })
    .await;
    let world = &harness.world;
    harness.sweep_again().await;
    assert_eq!(world.reads_of(7), 1);
    world.set_threads(Vec::new());
    harness.sweep_again().await;
    world.set_threads(vec![make_thread("one", vec![make_link(7)])]);
    is_missing.store(false, Ordering::SeqCst);
    harness.sweep_again().await;
    assert_eq!(world.reads_of(7), 2);
    assert_eq!(sorted_numbers(&world.synced()), [7]);
}
