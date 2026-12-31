#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use ortres_protocol::message::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::server_git_workflow::testkit::vcs_state;

/// Answers the next request with `answer` and returns it.
async fn answer(
    node: &NodeCalls,
    requests: &mut ortres_forge::node_calls::ChunkStream,
    answer: Value,
) -> Value {
    let request = requests.next().await.unwrap().unwrap().remove(0);
    node.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
    request
}

#[tokio::test]
async fn asks_node_for_the_pull_request_of_a_branch() {
    let vcs = vcs_state();
    let node = Arc::clone(vcs.node());
    let mut requests = node.subscribe();
    let statuses = BranchStatuses(vcs);
    let options = BranchPullRequestOptions {
        refresh: true,
        fresh_git_state: false,
        confirm_terminal: true,
    };
    let found = json!({ "number": 7, "state": "merged" });
    for (answered, expected) in [
        (json!({ "value": found }), Ok(Some(found.clone()))),
        (json!({ "value": null }), Ok(None)),
        (
            json!({ "error": { "_tag": "GitCommandError", "reason": "not_a_repository" } }),
            Err(json!({ "_tag": "GitCommandError", "reason": "not_a_repository" })),
        ),
    ] {
        let (read, request) = tokio::join!(
            statuses.branch_pull_request("/work", "topic", options),
            answer(&node, &mut requests, answered)
        );
        assert_eq!(read, expected);
        assert_eq!(request["tag"], json!(BRANCH_PULL_REQUEST));
        assert_eq!(
            request["payload"],
            json!({
                "cwd": "/work",
                "branch": "topic",
                "refresh": true,
                "freshGitState": false,
                "confirmTerminal": true,
            })
        );
    }
}

#[tokio::test]
async fn follows_the_settings_and_the_branches_of_node() {
    let node = Arc::<NodeCalls>::default();
    let mut requests = node.subscribe();
    let settings = FollowedSettings(Arc::clone(&node));
    let _changes = settings.subscribe_changes();
    let asked = answer(&node, &mut requests, Value::Null).await;
    assert_eq!(asked["payload"]["feed"], json!({ "topic": "settings" }));
    let _moves = branch_changes(&node);
    let asked = answer(&node, &mut requests, Value::Null).await;
    assert_eq!(asked["payload"]["feed"], json!({ "topic": "branches" }));
}
