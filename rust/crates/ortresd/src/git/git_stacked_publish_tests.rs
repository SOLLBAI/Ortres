//! The cases of `fixtures/golden/git.runStackedAction/publish`, over the real providers, with Node
//! answered by a fake and `glab` and `ssh` by the recording's own scripts.

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::git_stacked_pull_request::PULL_REQUEST_TEXT;
use crate::project::project_clone_node::test_node::{self, FakeNode};
use crate::project::project_service::test_fixture::{git, temp_directory};
use crate::source_control::source_control_services::tests::services_for;

const FOLDER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/golden/git.runStackedAction/publish"
);

struct Fixture {
    _folder: tempfile::TempDir,
    root: String,
    vcs: Arc<VcsState>,
    services: Arc<SourceControlServices>,
    node: FakeNode,
    held: Arc<AtomicI64>,
}

/// `text` is what Node answers when it is asked for a pull request's title and body.
async fn fixture(text: Value) -> Fixture {
    let (folder, root) = temp_directory("stacked-publish-");
    let script = format!("{FOLDER}/repos.sh");
    let built = Command::new("sh").args([&script, &root]).status().unwrap();
    assert!(built.success());
    let vcs = Arc::new(VcsState::default());
    let held = Arc::new(AtomicI64::new(0));
    let leases = Arc::clone(&held);
    let text = Mutex::new(text);
    let node = test_node::start_on(Arc::clone(vcs.node()), move |tag, _| {
        Exit::Success(match tag {
            "vcsWriteLeaseRenew" => json!(true),
            "vcsWriteLease" => {
                leases.fetch_add(1, Ordering::SeqCst);
                Value::Null
            }
            "vcsWriteRelease" => {
                leases.fetch_sub(1, Ordering::SeqCst);
                Value::Null
            }
            "orchestrationDispatch" => json!({ "ok": null }),
            COMMIT_TEXT => json!({ "value": {
                "subject": "Write the change", "body": "What it does.", "branch": "Feature/New Thing",
            } }),
            PULL_REQUEST_TEXT => text.lock().unwrap().clone(),
            _ => Value::Null,
        })
    });
    let path = std::env::var("PATH").unwrap();
    let environment = HashMap::from([
        ("PATH".to_owned(), format!("{root}/bin:{path}")),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
    ]);
    let services = services_for(Path::new(&root), Arc::clone(vcs.node()), environment).await;
    Fixture {
        _folder: folder,
        root,
        vcs,
        services,
        node,
        held,
    }
}

fn written() -> Value {
    json!({ "value": { "title": "Add the change", "body": "What it does." } })
}

impl Fixture {
    fn start(&self, payload: &Value) -> BoxStream<'static, Result<Vec<Value>, Failure>> {
        let input = ActionInput::read(payload).unwrap();
        let services = Some(Arc::clone(&self.services));
        stream(services, Arc::clone(&self.vcs), "git".to_owned(), input)
    }

    async fn run(&self, payload: &Value) -> (Vec<Value>, Option<Failure>) {
        let (mut events, mut failure) = (Vec::new(), None);
        let mut items = self.start(payload);
        while let Some(item) = items.next().await {
            match item {
                Ok(batch) => events.extend(batch),
                Err(error) => failure = Some(error),
            }
        }
        (events, failure)
    }

    fn payload(&self, repo: &str, action: &str) -> Value {
        let cwd = format!("{}/repos/{repo}", self.root);
        json!({ "actionId": "a", "cwd": cwd, "action": action, "commitMessage": "Message" })
    }

    fn git(&self, repo: &str, args: &[&str]) -> String {
        let output = git(format!("{}/{repo}", self.root), args);
        output.trim().to_owned()
    }

    /// The input of every request to dispatch what follows an action.
    fn finished(&self) -> Vec<Value> {
        (self.node.asked().into_iter())
            .filter(|(tag, payload)| tag == "orchestrationDispatch" && payload["op"] == FINISHED)
            .map(|(_, payload)| payload["input"].clone())
            .collect()
    }

    async fn released(&self) {
        let released = async {
            while self.held.load(Ordering::SeqCst) != 0 {
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), released)
            .await
            .unwrap();
    }
}

/// Commit ids and Git's own words differ in every run.
fn masked(mut value: Value) -> Value {
    fn walk(value: &mut Value, sha: &str) {
        match value {
            Value::Object(members) => {
                for (key, member) in members {
                    if key == "stderrLength" || (key == "durationMs" && member.is_u64()) {
                        *member = json!("<n>");
                    }
                    walk(member, sha);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| walk(item, sha)),
            Value::String(text) if !sha.is_empty() => {
                *text = text.replace(sha, "<sha>").replace(&sha[..7], "<short>");
            }
            _ => {}
        }
    }
    let sha = (value["events"].as_array().into_iter().flatten())
        .find_map(|event| event.pointer("/result/commit/commitSha")?.as_str())
        .unwrap_or_default()
        .to_owned();
    walk(&mut value, &sha);
    value
}

/// Node hears of a hook late, so what tells of one is held by the commit's own cases.
fn without_hooks(events: Vec<Value>) -> Vec<Value> {
    let is_hook =
        |event: &Value| (event["kind"].as_str()).is_some_and(|kind| kind.starts_with("hook_"));
    events.into_iter().filter(|event| !is_hook(event)).collect()
}

#[tokio::test]
async fn answers_the_recorded_requests_as_node_does() {
    let fixture = fixture(written()).await;
    let recorded = |file: &str| {
        let text = std::fs::read_to_string(format!("{FOLDER}/{file}")).unwrap();
        text.replace("<root>", &fixture.root)
    };
    let cases: Vec<Value> = serde_json::from_str(&recorded("cases.json")).unwrap();
    let node = recorded("node.ndjson");
    assert_eq!((cases.len(), node.lines().count()), (24, 24));
    for (case, node) in cases.iter().zip(node.lines()) {
        let name = case["name"].as_str().unwrap();
        let mut node: Value = serde_json::from_str(node).unwrap();
        assert_eq!(node["name"], case["name"]);
        let (events, failure) = fixture.run(&case["payload"]).await;
        let exit = match failure {
            None => json!({ "_tag": "Success", "value": null }),
            Some(Failure::Fail(error)) => json!({
                "_tag": "Failure",
                "cause": [{ "_tag": "Fail", "error": error }],
            }),
            Some(other) => panic!("{name}: {other:?}"),
        };
        let expected: Vec<Value> = serde_json::from_value(node["chunks"].take()).unwrap();
        assert_eq!(
            masked(json!({ "events": without_hooks(events), "exit": exit })),
            masked(json!({ "events": without_hooks(expected), "exit": node["exit"] })),
            "{name}"
        );
        assert_eq!(fixture.held.load(Ordering::SeqCst), 0, "{name}");
    }

    // The base a branch was cut from is kept, and its own upstream recorded.
    let config = |key: &str| fixture.git("repos/base", &["config", "--get", key]);
    assert_eq!(config("branch.based.t3-merge-base"), "main");
    assert_eq!(
        config("branch.based.t3-merge-base-ref"),
        "refs/remotes/origin/main"
    );
    assert_eq!(config("branch.based.merge"), "refs/heads/based");
    // The commit whose push was rejected stands, and the retry did not repeat it.
    let ours = ["rev-list", "--count", "origin/main..shared"];
    assert_eq!(fixture.git("repos/diverged", &ours), "2");
    // What was refused, and was opened by the next try, was opened once.
    let created = std::fs::read_to_string(format!("{}/created", fixture.root)).unwrap();
    assert_eq!(
        created,
        concat!(
            "flaky main Add the change\nWhat it does.\n",
            "ten main Add the change\nWhat it does.\n",
            "feature/new-thing main Add the change\nWhat it does.\n",
        )
    );
    // The upstream stays with the remote that is pulled from.
    let upstream = ["config", "--get", "branch.topic.remote"];
    assert_eq!(fixture.git("repos/triangle", &upstream), "origin");
    let pushed = ["rev-parse", "refs/heads/topic"];
    assert_eq!(
        fixture.git("remotes/mine.git", &pushed),
        fixture.git("repos/triangle", &["rev-parse", "HEAD"])
    );
}

#[tokio::test]
async fn a_same_named_tag_does_not_replace_the_base_branch() {
    let fixture = fixture(written()).await;
    fixture.git("repos/base", &["tag", "main", "HEAD~1"]);
    let payload = fixture.payload("written", "commit_push_pr");
    let (events, failure) = fixture.run(&payload).await;
    assert_eq!(failure, None);
    assert_eq!(events.last().unwrap()["result"]["pr"]["baseBranch"], "main");
    let asked = fixture.node.asked();
    let (_, text) = (asked.iter())
        .find(|(tag, _)| tag == PULL_REQUEST_TEXT)
        .unwrap();
    assert_eq!(text["baseBranch"], "main");
    assert_eq!(text["baseRef"], "refs/heads/main");
}

#[tokio::test]
async fn tells_node_what_to_link_and_refresh() {
    let fixture = fixture(written()).await;
    let mut payload = fixture.payload("written", "commit_push_pr");
    payload["threadId"] = json!("thread");
    payload["projectId"] = json!("project");
    let (events, failure) = fixture.run(&payload).await;
    assert_eq!(failure, None);
    let result = &events.last().unwrap()["result"];
    assert_eq!(result["pr"]["number"], 12);
    assert_eq!(
        fixture.finished(),
        [json!({
            "cwd": payload["cwd"], "threadId": "thread", "projectId": "project", "result": result,
        })]
    );
    let asked = fixture.node.asked();
    let (_, text) = (asked.iter())
        .find(|(tag, _)| tag == PULL_REQUEST_TEXT)
        .unwrap();
    assert_eq!(
        *text,
        json!({
            "cwd": payload["cwd"], "threadId": "thread", "projectId": "project",
            "baseBranch": "main", "baseRef": "refs/heads/main", "headBranch": "ten",
        })
    );
}

#[tokio::test]
async fn ends_with_the_error_of_the_model() {
    let error = json!({
        "_tag": "TextGenerationError", "operation": "generatePrContent", "detail": "No.",
    });
    let text = json!({ "error": error, "message": "It failed: No." });
    let fixture = fixture(text).await;
    let payload = fixture.payload("written", "commit_push_pr");
    let (events, failure) = fixture.run(&payload).await;
    assert_eq!(failure, Some(Failure::Fail(error)));
    let last = events.last().unwrap();
    assert_eq!(
        json!([last["kind"], last["phase"], last["message"]]),
        json!(["action_failed", "pr", "It failed: No."])
    );
    // The commit and the push stand.
    assert_eq!(
        fixture.git("remotes/written.git", &["rev-parse", "refs/heads/ten"]),
        fixture.git("repos/written", &["rev-parse", "HEAD"])
    );
    assert_eq!(fixture.finished(), Vec::<Value>::new());
    assert!(!Path::new(&format!("{}/created", fixture.root)).exists());
}

#[tokio::test]
async fn ends_the_push_of_a_caller_that_left() {
    let fixture = fixture(written()).await;
    let hook = format!("{}/repos/fresh/.git/hooks/pre-push", fixture.root);
    let started = format!("{}/started", fixture.root);
    std::fs::write(
        &hook,
        format!("#!/bin/sh\n: > '{started}'\nexec sleep 30\n"),
    )
    .unwrap();
    let made = Command::new("chmod").args(["+x", &hook]).status().unwrap();
    assert!(made.success());
    let mut items = fixture.start(&fixture.payload("fresh", "push"));
    while !Path::new(&started).exists() {
        // Nothing arrives while the hook runs, so this only drives the stream.
        let waited = tokio::time::timeout(Duration::from_millis(20), items.next()).await;
        assert!(!matches!(waited, Ok(None)), "the push ended by itself");
    }
    drop(items);
    fixture.released().await;
    let refs = fixture.git("remotes/fresh.git", &["for-each-ref", "refs/heads/topic"]);
    assert_eq!(refs, "");
    let upstream = Command::new("git")
        .args(["config", "--get", "branch.topic.merge"])
        .current_dir(format!("{}/repos/fresh", fixture.root))
        .status();
    assert!(!upstream.unwrap().success(), "no upstream was recorded");
    assert_eq!(fixture.finished(), Vec::<Value>::new());
}

#[tokio::test]
async fn refuses_before_it_writes_without_services() {
    let fixture = fixture(written()).await;
    let unsupported = Some(hand_back_because(HandBack::Unsupported));

    // No services: a server that could not read its settings.
    let input = ActionInput::read(&fixture.payload("fresh", "push")).unwrap();
    let mut items = stream(None, Arc::clone(&fixture.vcs), "git".to_owned(), input);
    assert_eq!(items.next().await, unsupported.map(Err));
    assert!(items.next().await.is_none());
    fixture.released().await;
}
