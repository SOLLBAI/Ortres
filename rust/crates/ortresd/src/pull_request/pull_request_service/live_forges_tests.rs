//! A project on GitLab: served here without a Node, and Node's beside one.

use std::sync::LazyLock;

use pretty_assertions::assert_eq;

use super::*;
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};

const REMOTE: &str = "https://gitlab.com/acme/web.git";

static RECORDED: LazyLock<Value> = LazyLock::new(|| {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/pull_request_hosts/gitlab.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
});

/// The GraphQL query, whatever its variables.
fn query(stdin: Option<&str>) -> Option<Value> {
    let sent: Value = serde_json::from_str(stdin?).ok()?;
    sent.get("query").cloned()
}

/// The first recorded reply to a command of these arguments, in whichever folder and host.
pub(super) fn glab(input: &SourceControlProcessInput) -> Result<SourceControlProcessOutput, Value> {
    let (args, asked) = (json!(input.args), query(input.stdin.as_deref()));
    let steps = (RECORDED["cases"].as_array().unwrap().iter())
        .flat_map(|case| case["steps"].as_array().unwrap());
    let reply = steps
        .flat_map(|step| step["calls"].as_array().unwrap())
        .filter(|call| call["args"] == args && query(call["stdin"].as_str()) == asked)
        .find_map(|call| call["stdout"].as_str());
    reply
        .map(|reply| output(reply.to_owned()))
        .ok_or_else(|| json!({ "_tag": "VcsProcessExitError", "failureKind": "command-failed" }))
}

/// A process without a Node, which answers the questions about its own reads itself.
fn alone() -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    node.answer_here(Box::new(|tag, _| {
        let answer = if tag == "pullRequestEpochs" {
            json!({ "instance": 1, "counter": 0, "reads": 0, "filesViewed": 0, "everything": 0 })
        } else {
            Value::Null
        };
        Some(std::future::ready(Ok(answer)).boxed())
    }));
    node
}

#[tokio::test]
async fn a_gitlab_project_is_read_here_without_node() {
    let server = server_with(REMOTE, Some(alone())).await;
    let detail = server.call("detail", json!({})).await.unwrap();
    assert_eq!(detail["provider"], "gitlab");
    assert_eq!(detail["title"], "Add the café page");
    assert_eq!(detail["headSha"], "b".repeat(40));
    assert!(within(server.live.serves_project("p1")).await);
    assert_eq!(lock(&server.asked).len(), 0);
}

#[tokio::test]
async fn the_files_seen_on_gitlab_are_kept_here_without_node() {
    let server = server_with(REMOTE, Some(alone())).await;
    let seen = |files: Value| json!({ "files": files, "truncated": false });
    let before = server.call("filesViewed", json!({})).await.unwrap();
    assert_eq!(before, seen(json!([])));
    for (viewed, after) in [
        (true, json!([{ "path": "src/a.ts", "state": "viewed" }])),
        (false, json!([])),
    ] {
        let files = json!({ "files": [{ "path": "src/a.ts", "viewed": viewed }] });
        server.call("setFilesViewed", files).await.unwrap();
        let now = server.call("filesViewed", json!({})).await.unwrap();
        assert_eq!(now, seen(after));
    }
}

#[tokio::test]
async fn a_gitlab_project_stays_with_node_beside_one() {
    let server = server_with(REMOTE, None).await;
    let files = json!({ "files": [{ "path": "src/a.ts", "viewed": true }] });
    for (method, input) in [("detail", json!({})), ("setFilesViewed", files)] {
        assert_eq!(server.call(method, input).await, Err(hand_back()));
    }
    assert!(!within(server.live.serves_project("p1")).await);
}
