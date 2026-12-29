//! Against `rust/fixtures/golden/linked_thread_changes/`, which holds what Node's
//! `makeLinkedThreadsChangeDetector` answered event by event.

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::stream;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::source_control::thread_pull_requests::thread_pull_requests;

fn golden() -> Vec<Value> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden/linked_thread_changes/node.json"
    );
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn tells_the_changes_node_tells() {
    let runs = golden();
    assert_eq!(runs.len(), 7);
    for run in runs {
        let mut changes = Changes::new(thread_pull_requests().unwrap());
        for (at, step) in list(&run, "events").iter().enumerate() {
            let change = changes.of(&step["event"]).map(|change| match change {
                Change::Changed => "changed",
                Change::Reordered => "reordered",
            });
            assert_eq!(json!(change), step["change"], "{} {at}", run["name"]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn tells_a_change_at_once_and_reorders_every_ten_seconds() {
    let activity = json!({ "type": "message.updated", "threadId": "a" });
    let linked = json!({
        "type": "thread.issue-synced", "threadId": "b",
        "payload": {
            "lineage": {}, "title": "B", "projectId": "p",
            "updatedAt": "2026-11-12T00:00:00.000Z",
            "issues": [{ "tracker": "linear", "host": "linear.app", "scope": "eng", "key": "E-1" }],
        },
    });
    let events = stream::unfold(0_u32, move |at| {
        let event = if at == 5 {
            linked.clone()
        } else {
            activity.clone()
        };
        async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            (at < 6).then_some((event, at + 1))
        }
    });
    let events = events.chain(stream::pending()).boxed();
    let told = AtomicUsize::new(0);
    let following = follow_events(events, thread_pull_requests().unwrap(), || {
        told.fetch_add(1, Ordering::Relaxed);
    });
    tokio::pin!(following);
    let mut after = async |millis| {
        let waited = tokio::time::timeout(Duration::from_millis(millis), &mut following).await;
        assert!(waited.is_err());
        told.load(Ordering::Relaxed)
    };
    assert_eq!(after(1_500).await, 1);
    assert_eq!(after(4_000).await, 1);
    assert_eq!(after(1_000).await, 2);
    assert_eq!(after(4_000).await, 2);
    assert_eq!(after(1_000).await, 3);
    assert_eq!(after(60_000).await, 3);
}
