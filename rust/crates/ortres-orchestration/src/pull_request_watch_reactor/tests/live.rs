//! What a started reactor reads between its sweeps, and in what order a pass reads.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::fixture::*;
use crate::orchestrator::world::create;
use crate::provider_session_manager::test_fixture::clock::Latch;
use crate::pull_request_watch_reactor::{
    PullRequestWatchReactor, PullRequestWatchServices, WatchFingerprint, WatchPullRequests,
};

/// "reads a watched pull request when the host reports a change, and wakes once per change".
#[tokio::test]
async fn reads_a_watched_pull_request_when_the_host_reports_a_change() {
    let (world, host) = (watching(&[15]).await, Host::new());
    let with = |status: &str| {
        host.set_detail(json!({ "headSha": "aaaaaaaaaa", "checks": [required("lint", status)] }));
    };
    with("pending");
    // A fresh fingerprint every time, so every pass reads the detail.
    let asked = AtomicU64::new(0);
    host.answer_fingerprint(move |_| {
        let status = asked.fetch_add(1, Ordering::SeqCst).to_string();
        Ok(Some(fingerprint(&status, "")))
    });
    let reactor = reactor(&world, &host);
    reactor.start();
    // The feed starts after the first sweep has read the pull request.
    host.following.wait().await;
    assert_eq!(host.reads(), 1);

    with("failure");
    host.changes.offer(());
    // The clock never moves, so no sweep can be the one that reads the failure.
    host.has_read(2).await;
    // Nothing new: this read must compare against the watch the last one recorded.
    host.changes.offer(());
    host.has_read(3).await;
    // A sweep waits for the change read in flight.
    sweep(&world, &reactor).await;
    let told = summaries(&world).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].contains("failed"), "{told:?}");
}

/// "reads a pull request when its watch starts, so checks that pass before a sweep wake".
#[tokio::test]
async fn reads_a_pull_request_when_its_watch_starts() {
    let (world, host) = (world().await, Host::new());
    let with = |status: &str| {
        host.set_detail(json!({ "headSha": "bbbbbbbbbb", "checks": [required("lint", status)] }));
    };
    with("pending");
    let listings = Listings::of(&world);
    let reactor = PullRequestWatchReactor::new(PullRequestWatchServices {
        projections: listings.clone(),
        ..services(&world, &host)
    });
    reactor.start();
    // The first sweep listed watches before this one existed, so it cannot be the read below.
    until(|| listings.of_all.load(Ordering::SeqCst) == 1).await;
    world.turns().await;

    watch(&world, THREAD, 16, true).await;
    // No two minutes have passed, so no sweep can be the read that sees the checks running.
    host.has_read(1).await;
    with("success");
    // A sweep waits for the watch-start read in flight.
    sweep(&world, &reactor).await;
    assert_eq!(summaries(&world).await, ["#16: checks passed"]);
}

/// Answers the fingerprint of #21 only after #22 has been read.
struct Slow {
    host: Arc<Host>,
    has_read_22: Latch,
}

impl WatchPullRequests for Slow {
    fn watch_fingerprint(
        &self,
        reference: Value,
    ) -> BoxFuture<'_, Result<Option<WatchFingerprint>, Value>> {
        Box::pin(async move {
            if reference["number"] == 21 {
                self.has_read_22.wait().await;
            }
            Ok(None)
        })
    }

    fn invalidate(&self, reference: Value, notify_readers: bool) -> BoxFuture<'_, ()> {
        self.host.invalidate(reference, notify_readers)
    }

    fn fresh_detail(&self, reference: Value) -> BoxFuture<'_, Result<Value, Value>> {
        if reference["number"] == 22 {
            self.has_read_22.open();
        }
        self.host.fresh_detail(reference)
    }

    fn activity(&self, reference: Value) -> BoxFuture<'_, Result<Value, Value>> {
        self.host.activity(reference)
    }

    fn thread_comments(&self, input: Value) -> BoxFuture<'_, Result<Value, Value>> {
        self.host.thread_comments(input)
    }

    fn changes(&self, reference: Value) -> BoxStream<'static, ()> {
        self.host.changes(reference)
    }
}

/// "reads each watched PR as soon as its own fingerprint lands".
#[tokio::test]
async fn reads_each_pull_request_as_soon_as_its_fingerprint_lands() {
    let world = watching(&[21]).await;
    world.dispatch(&create("b", json!({}))).await.unwrap();
    watch(&world, "b", 22, true).await;
    let slow = Slow {
        host: Host::new(),
        has_read_22: Latch::default(),
    };
    let reactor = PullRequestWatchReactor::new(PullRequestWatchServices {
        pull_requests: Arc::new(slow),
        ..services(&world, &Host::new())
    });
    sweep(&world, &reactor).await;
    for thread_id in [THREAD, "b"] {
        assert_eq!(watch_of(&world, thread_id).await["headSha"], "abc1234def");
    }
}

/// Dropping the reactor ends its sweeps and its feeds.
#[tokio::test]
async fn a_dropped_reactor_reads_nothing() {
    let (world, host) = (watching(&[15]).await, Host::new());
    let reactor = reactor(&world, &host);
    reactor.start();
    host.following.wait().await;
    drop(reactor);
    world.turns().await;
    host.changes.offer(());
    world.advance(10 * MINUTE_MS);
    world.turns().await;
    assert_eq!(host.reads(), 1);
}
