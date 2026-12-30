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

/// A GitHub that tells of one change after the stream of a subscription opens.
fn telling_git_hub(asked: Asked) -> HttpClient {
    let other = fake_git_hub(Arc::clone(&asked));
    Arc::new(move |request| {
        const SUBSCRIPTIONS: &str = "https://api.github.com/event-subscriptions";
        let Some(path) = request.url.strip_prefix(SUBSCRIPTIONS) else {
            return other(request);
        };
        lock(&asked).push(format!("{} event-subscriptions{path}", request.method));
        let sent = |body: String| futures::stream::iter([Ok(body.into_bytes())]);
        let body = if path == "/5/events" {
            sent("event: com.github.pull_request.head.changed.v1\ndata: {}\n\n".to_owned())
                .chain(futures::stream::pending())
                .boxed()
        } else {
            let events_url = format!("{SUBSCRIPTIONS}/5/events");
            sent(json!({ "id": 5, "events_url": events_url }).to_string()).boxed()
        };
        std::future::ready(Ok(HttpResponse {
            status: 200,
            headers: HashMap::new(),
            body,
        }))
        .boxed()
    })
}

#[tokio::test]
async fn tells_a_watch_of_what_github_reports_to_the_app() {
    let session = json!({
        "accessToken": "ghu_made_up",
        "accessTokenExpiresAt": null,
        "refreshToken": null,
        "refreshTokenExpiresAt": null,
    });
    let signed_in = json!({ "sourceControlHosts": { "github": {
        "signIns": { "github.com": session.to_string() },
    } } });
    let subscribed = [
        "POST event-subscriptions",
        "GET event-subscriptions/5/events",
    ];
    // Without the app there is no feed, and the watch goes on with its sweeps.
    for (settings, changes, requests) in [
        (signed_in, 2, &subscribed[..]),
        (json!({}), 0, &subscribed[..0]),
    ] {
        let asked = Asked::default();
        let git_hub = telling_git_hub(Arc::clone(&asked));
        let remote = "https://github.com/acme/web.git";
        let server = server_with_settings(remote, None, git_hub, asked, settings).await;
        let reads = BackgroundPullRequests(Arc::clone(&server.live));
        // The opening counts as one, so that a watch reads what it missed.
        let told = reads.changes(reference()).take(2).count();
        assert_eq!(within(told).await, changes);
        let mut asked = lock(&server.asked).clone();
        asked.retain(|asked| asked.contains("event-subscriptions") && !asked.contains("DELETE"));
        assert_eq!(asked, requests);
    }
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
