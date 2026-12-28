//! The reads of the orchestrator's background services: GitHub's here, the other hosts' at Node.

use ortres_orchestration::pull_request_sync_reactor::{
    PullRequestSummaries, SummaryOptions, SyncPullRequests,
};
use ortres_orchestration::pull_request_watch_reactor::WatchPullRequests;
use pretty_assertions::assert_eq;

use super::*;
use crate::pull_request::pull_request_service::live::background::BackgroundPullRequests;

fn reference() -> Value {
    json!({ "projectId": "p1", "host": "github.com", "repository": "acme/web", "number": 7 })
}

/// A Node that answers what `answer` says of a request and keeps each one.
fn node_answering(answer: fn(&Value) -> Value) -> (Arc<NodeCalls>, Arc<Mutex<Vec<Value>>>) {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let (calls, asked) = (Arc::clone(&node), Arc::<Mutex<Vec<Value>>>::default());
    let kept = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                lock(&kept).push(json!([request["tag"], request["payload"]]));
                let answer = Exit::Success(answer(&request));
                calls.answer(request["id"].as_u64().unwrap(), answer);
            }
        }
    });
    (node, asked)
}

#[tokio::test]
async fn reads_a_stack_of_github_here_until_it_is_forgotten() {
    let server = server().await;
    let reads = BackgroundPullRequests(Arc::clone(&server.live));
    let stack = within(SyncPullRequests::stack(&reads, reference())).await;
    assert_eq!(stack.unwrap().unwrap()["number"], 3);
    within(SyncPullRequests::stack(&reads, reference()))
        .await
        .unwrap();
    assert_eq!(server.count("stacks?pull_request=7"), 1);

    within(SyncPullRequests::invalidate(&reads, reference())).await;
    let told = json!({ "reference": reference() }).to_string();
    assert_eq!(*lock(&server.told), [told]);
    within(SyncPullRequests::stack(&reads, reference()))
        .await
        .unwrap();
    assert_eq!(server.count("stacks?pull_request=7"), 2);
}

#[tokio::test]
async fn reads_what_a_watch_of_github_compares_here() {
    let server = server().await;
    let reads = BackgroundPullRequests(Arc::clone(&server.live));
    let found = within(reads.watch_fingerprint(reference())).await.unwrap();
    let found = found.expect("a fingerprint");
    assert!(found.status.contains(NEW), "{}", found.status);
    assert!(!found.covers_detail);
    assert_eq!(server.count("watched"), 1);
}

#[tokio::test]
async fn asks_node_for_a_pull_request_of_another_host() {
    let reference = || {
        let mut reference = reference();
        reference["host"] = json!("gitlab.com");
        reference
    };
    let (node, asked) = node_answering(|request| match request["payload"]["read"].as_str() {
        Some("watchFingerprint") => json!({ "value": {
            "status": "s", "remarks": "r", "coversDetail": true,
        }}),
        Some("stack") => json!({ "value": null }),
        Some("batchesReads") => json!({ "value": true }),
        Some("summary") => json!({ "error": {
            "_tag": "PullRequestOperationError",
            "message": "Pull request operation summary failed: Wait",
            "cause": { "_tag": "PullRequestProviderError", "reason": "rate-limited" },
        }}),
        _ => Value::Null,
    });
    let server = server_with("https://gitlab.com/acme/web.git", Some(node)).await;
    let reads = BackgroundPullRequests(Arc::clone(&server.live));
    let found = within(reads.watch_fingerprint(reference())).await.unwrap();
    let found = found.unwrap();
    assert_eq!((found.status.as_str(), found.remarks.as_str()), ("s", "r"));
    assert!(found.covers_detail);
    let stack = within(SyncPullRequests::stack(&reads, reference())).await;
    assert_eq!(stack, Ok(None));
    assert!(within(reads.batches_reads(reference())).await);

    lock(&asked).clear();
    let options = SummaryOptions {
        recover_transient_failure: false,
        bypass_cache: true,
    };
    let failed = within(reads.summary(reference(), options)).await;
    let failed = failed.unwrap_err();
    assert_eq!(failed["cause"]["reason"], "rate-limited");
    let payload = json!({
        "read": "summary",
        "reference": reference(),
        "recoverTransientFailure": false,
        "bypassCache": true,
    });
    assert_eq!(
        *lock(&asked),
        [json!(["orchestrationPullRequestRead", payload])]
    );
    let unread = within(reads.activity(reference())).await.unwrap_err();
    assert_eq!(unread["_tag"], "PullRequestOperationError");
    assert!(server.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tells_the_readers_of_news_it_found() {
    let (node, asked) = node_answering(|_| Value::Null);
    let server = server_with("https://github.com/acme/web.git", Some(node)).await;
    let reads = BackgroundPullRequests(Arc::clone(&server.live));
    within(WatchPullRequests::invalidate(&reads, reference(), true)).await;
    within(WatchPullRequests::invalidate(&reads, reference(), false)).await;
    let input = json!({ "reference": reference() });
    assert_eq!(
        *lock(&asked),
        [
            json!(["pullRequestsInvalidated", input]),
            json!(["orchestrationPullRequestForget", input]),
        ]
    );
}
