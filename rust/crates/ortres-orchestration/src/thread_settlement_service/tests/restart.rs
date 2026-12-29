//! The service across restarts of the server, on the real orchestrator and store.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pretty_assertions::assert_eq;

use super::super::{ThreadSettlementServiceV2, ThreadSettlementServices};
use super::fixture::{DAY_MS, Harness, Options, World as Fakes, make_project};
use crate::orchestrator::world::{PROJECT, World, create};
use crate::pull_request_sync_reactor::test_hosts::TestHosts;

/// A started service after its first sweep. `fakes` are the services besides the threads.
async fn started(world: &World, fakes: &Arc<Fakes>) -> ThreadSettlementServiceV2 {
    static IDS: AtomicU64 = AtomicU64::new(0);
    let service = ThreadSettlementServiceV2::new(ThreadSettlementServices {
        orchestrator: world.orchestrator.clone(),
        projections: Arc::new(world.sql.clone()),
        projects: fakes.clone(),
        settings: fakes.clone(),
        git: fakes.clone(),
        pull_requests: fakes.clone(),
        terminals: fakes.clone(),
        scripts: fakes.clone(),
        files: fakes.clone(),
        source_control: Arc::new(TestHosts),
        // One id for all would hide a repeated command behind the receipt of the first.
        random_uuid: Arc::new(|| format!("uuid-{}", IDS.fetch_add(1, Ordering::SeqCst))),
        clock: world.clock.clone(),
        activation: None,
    });
    service.start().await.unwrap();
    for _ in 0..3 {
        world.settled().await;
        service.drain().await;
    }
    service
}

#[tokio::test]
async fn a_thread_that_went_idle_while_no_server_ran_settles_once() {
    let world = World::new().await;
    let create = create("a", serde_json::json!({}));
    world.dispatch(&create).await.unwrap();
    let options = Options {
        projects: Some(vec![make_project(PROJECT, "/work/p")]),
        ..Options::default()
    };
    let fakes = Harness::new(options).await.world;
    let settled = "SELECT event_id FROM orchestration_events WHERE event_type = 'thread.settled'";

    drop(started(&world, &fakes).await);
    assert_eq!(world.rows(settled).await.len(), 0);

    world.advance(4 * DAY_MS);
    drop(started(&world, &fakes).await);
    assert_eq!(world.rows(settled).await.len(), 1);
    assert_eq!(world.thread("a").await["settledOverride"], "settled");
    assert_eq!(fakes.closed_idle.take_all(), ["a"]);

    world.advance(4 * DAY_MS);
    drop(started(&world, &fakes).await);
    assert_eq!(world.rows(settled).await.len(), 1);
    assert!(fakes.closed_idle.take_all().is_empty());
}
