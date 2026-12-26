#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::delegated_completion::tests::{results, with_results};
use crate::orchestrator::message::queue_message::tests::{agent, change_run, records};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, message};

fn compaction() -> Value {
    let fields = json!({"text": "/compact", "idleCompaction": "beforeCacheExpires"});
    message("a", "compact", agent("server", fields))
}

/// `{name, delivery, compacts}` of the TypeScript case.
#[tokio::test]
async fn compacts_before_the_cache_expires_only_when_no_result_is_waiting() {
    for (delivery, compacts) in [("none", true), ("pending", false), ("sent", false)] {
        let world = if delivery == "none" {
            with_results(true, &[("task", "delivered", "done")], &[]).await
        } else {
            with_results(true, &[("task", "claimed", "done")], &["task"]).await
        };
        if delivery == "sent" {
            world.dispatch(&results(&["task"])).await.unwrap();
        }
        let result = world.dispatch(&compaction()).await.unwrap();
        let projection = world.projection("a").await;
        let sent = find(list(&projection, "messages"), Some("message:compact"));
        assert_eq!(sent.is_some(), compacts, "{delivery}");
        if !compacts {
            assert_eq!(World::event_types(&result), ["thread.metadata-updated"]);
        }
    }
}

#[tokio::test]
async fn a_queued_or_running_thread_is_not_idle() {
    let world = with_results(true, &[], &[]).await;
    let is_idle = async || {
        let records = records(&world).await;
        let orchestrator = &world.orchestrator.orchestrator;
        orchestrator
            .idle_compaction_applies(&compaction(), &records)
            .unwrap()
    };
    assert!(is_idle().await);
    for status in ["queued", "waiting", "running"] {
        change_run(&world, 1, json!({"status": status})).await;
        assert!(!is_idle().await, "{status}");
    }
}
