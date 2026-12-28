//! Node's recorded answers about review guides (`rust/fixtures/golden/pullRequests/record-guides.mjs`)
//! asked of ortresd over the same replies, and what it asks of Node.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::Write;
use std::process::Stdio;

use futures::channel::mpsc;
use ortres_protocol::{
    CallError, Client, ClientOptions, Router, ServerOptions, Session, serve_connection,
};
use ortres_provider::provider_core::server_text_generation_prompts::{
    ReviewGuidePromptInput, build_review_guide_prompt,
};
use pretty_assertions::assert_eq;

use super::golden::{Replay, fixture, replaying};
use super::*;
use crate::methods::{is_local, may_hand_back, require_scope};
use crate::owned_tables::testing::{TestTables, tables, tables_expecting};
use crate::owned_tables::{Caller, OwnedTables};
use guides::{ReviewGuideInputs, ReviewGuides, ReviewGuidesHost};

const GET: &str = "pullRequests.reviewGuide";
const GENERATE: &str = "pullRequests.generateReviewGuide";
const NODE_GET: &str = "internal.reviewGuides.get";
const NODE_GENERATE: &str = "internal.reviewGuides.generate";

/// What a Node was asked beside the epochs, by tag, and how it answers.
struct Node {
    enabled: bool,
    /// By `read`, what it says of a pull request.
    reads: Value,
    asked: Vec<(String, Value)>,
}

fn guide_node(state: Arc<Mutex<Node>>) -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let calls = Arc::clone(&node);
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let tag = request["tag"].as_str().unwrap().to_owned();
                let payload = request["payload"].clone();
                let mut state = lock(&state);
                let answer = match tag.as_str() {
                    "pullRequestEpochs" => json!({
                        "instance": 1, "counter": 0, "reads": 0, "filesViewed": 0,
                        "listings": 0, "everything": 0,
                    }),
                    "reviewGuidePlan" => json!({
                        "enabled": state.enabled,
                        "instructions": "Mind the memory.",
                        "modelSelection": {
                            "instanceId": "claudeAgent", "model": "claude-haiku-4-5",
                        },
                    }),
                    "reviewGuideWrite" => {
                        let guide = fixture("generateReviewGuide", "model.json");
                        json!({ "value": serde_json::from_str::<Value>(&guide).unwrap() })
                    }
                    "reviewGuidePullRequest" => {
                        state.reads[payload["read"].as_str().unwrap()].clone()
                    }
                    "pullRequestDetailRead" => Value::Null,
                    other => panic!("{other}"),
                };
                state.asked.push((tag, payload));
                drop(state);
                calls.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
            }
        }
    });
    node
}

/// A client of the public and the internal methods over two in-memory pipes.
fn client(scopes: &[&str], host: &'static ReviewGuidesHost) -> Client {
    let scopes = Arc::new(scopes.iter().map(|scope| (*scope).to_owned()).collect());
    let router = guides::node_routes(guides::client_routes(Router::new(), &scopes, host), host);
    let (to_server, from_client) = mpsc::unbounded::<String>();
    let (to_client, from_server) = mpsc::unbounded::<String>();
    tokio::spawn(serve_connection(
        from_client,
        to_client,
        Arc::new(router),
        ServerOptions::default(),
    ));
    let (client, driver) = Client::connect(from_server, to_server, ClientOptions::default());
    tokio::spawn(driver);
    client
}

fn empty_host() -> &'static ReviewGuidesHost {
    Box::leak(Box::new(ReviewGuidesHost::new()))
}

struct Guided {
    client: Client,
    host: &'static ReviewGuidesHost,
    server: Server,
    worktrees: tempfile::TempDir,
    _tables: TestTables,
}

impl Guided {
    fn workspace(&self) -> std::path::PathBuf {
        self.server._folder.path().join("web")
    }
}

async fn guided(remote: &str, node: Arc<NodeCalls>, git_hub: HttpClient) -> Guided {
    let server = server_over(remote, Some(node), git_hub, Asked::default()).await;
    let tables = tables();
    tables
        .node()
        .execute_batch(
            "CREATE TABLE pull_request_review_guides (
               host TEXT NOT NULL, repository TEXT NOT NULL, number INTEGER NOT NULL,
               guide_json TEXT NOT NULL, PRIMARY KEY (host, repository, number)
             ) WITHOUT ROWID",
        )
        .unwrap();
    // Node's first request, which decides whose the tables are.
    tables.owned.ensure_owned(Caller::Node).await.unwrap();
    let worktrees = tempfile::tempdir().unwrap();
    let host = empty_host();
    host.settle(Some(ReviewGuides::new(ReviewGuideInputs {
        live: Arc::clone(&server.live),
        tables: Arc::clone(&tables.owned),
        database_path: tables.path.to_str().unwrap().to_owned(),
        worktrees_dir: worktrees.path().to_str().unwrap().to_owned(),
        git: "git".to_owned(),
    })));
    Guided {
        client: client(&["orchestration:read", "orchestration:operate"], host),
        host,
        server,
        worktrees,
        _tables: tables,
    }
}

fn reference() -> Value {
    json!({ "projectId": "p1", "repository": "acme/web", "number": 7 })
}

/// An answer as the recording writes it, without the times of the run.
fn recorded(answer: Result<Value, CallError>) -> Value {
    timeless(match answer {
        Ok(value) => json!({ "ok": value }),
        Err(CallError::Fail(error)) => json!({
            "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] },
        }),
        Err(other) => panic!("{other:?}"),
    })
}

fn timeless(mut exit: Value) -> Value {
    for time in [
        "/ok/guide/generatedAt",
        "/ok/run/startedAt",
        "/ok/run/failedAt",
    ] {
        if let Some(time) = exit.pointer_mut(time) {
            assert_eq!(time.as_str().map(str::len), Some(24), "{time}");
            *time = json!("<now>");
        }
    }
    exit
}

/// The repository the recording had, as the bare remote of the project.
fn remote_of(workspace: &Path) -> tempfile::TempDir {
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "--quiet", "--bare"]);
    let mut import = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(remote.path())
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let commits = fixture("generateReviewGuide", "repository.fast-import");
    let mut input = import.stdin.take().unwrap();
    input.write_all(commits.as_bytes()).unwrap();
    drop(input);
    assert!(import.wait().unwrap().success());
    let path = remote.path().to_str().unwrap().replace('\\', "/");
    git(
        workspace,
        &[
            "config",
            &format!("url.{path}.insteadOf"),
            "https://github.com/acme/web.git",
        ],
    );
    remote
}

#[tokio::test]
async fn answers_and_writes_like_node_in_the_recorded_cases() {
    let state = Arc::new(Mutex::new(Node {
        enabled: false,
        reads: Value::Null,
        asked: Vec::new(),
    }));
    let replay = Arc::new(Mutex::new(Replay::default()));
    for method in ["reviewGuide", "generateReviewGuide"] {
        let exchanges: Vec<Value> = serde_json::from_str(&fixture(method, "host.json")).unwrap();
        lock(&replay).recorded.extend(exchanges);
    }
    let guided = guided(
        "https://github.com/acme/web.git",
        guide_node(Arc::clone(&state)),
        replaying(Arc::clone(&replay)),
    )
    .await;
    let _remote = remote_of(&guided.workspace());

    let cases = |method: &str| -> Vec<(Value, Value)> {
        let cases: Vec<Value> = serde_json::from_str(&fixture(method, "cases.json")).unwrap();
        let answers = fixture(method, "node.ndjson");
        assert_eq!(cases.len(), answers.lines().count(), "{method}");
        let answers = answers
            .lines()
            .map(|line| serde_json::from_str(line).unwrap());
        cases.into_iter().zip(answers).collect()
    };
    let compare = async |(case, node): &(Value, Value)| {
        assert_eq!(case["name"], node["name"]);
        let method = case["method"].as_str().unwrap();
        let answer = within(guided.client.call(method, case["payload"].clone())).await;
        assert_eq!(
            recorded(answer),
            timeless(node["exit"].clone()),
            "{method} {}",
            case["name"]
        );
    };
    // In the order of the recording: guides are turned on after the first request for one, and
    // the last two cases of `reviewGuide` follow the end of both runs.
    let (gets, generates) = (cases("reviewGuide"), cases("generateReviewGuide"));
    assert_eq!((gets.len(), generates.len()), (5, 6));
    for case in gets[..3].iter().chain(&generates[..1]) {
        compare(case).await;
    }
    lock(&state).enabled = true;
    for case in &generates[1..] {
        compare(case).await;
    }
    within(guided.host.finished()).await;
    for case in &gets[3..] {
        compare(case).await;
    }

    let recorded = lock(&replay).recorded.clone();
    for asked in &lock(&replay).asked {
        let known = recorded.iter().any(|exchange| {
            ["method", "path", "diff", "body"]
                .iter()
                .all(|key| exchange[key] == asked[key])
        });
        assert!(known, "Node did not ask {asked}");
    }

    // The model was asked once, about a checkout that is gone, with what makes Node's prompt.
    let asked = lock(&state).asked.clone();
    let writes: Vec<&Value> = asked
        .iter()
        .filter(|(tag, _)| tag == "reviewGuideWrite")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(writes.len(), 1);
    let input = writes[0];
    let text = |key: &str| input[key].as_str().unwrap().to_owned();
    assert!(Path::new(&text("cwd")).starts_with(guided.worktrees.path()));
    assert_eq!(
        std::fs::read_dir(guided.worktrees.path()).unwrap().count(),
        0
    );
    assert_eq!(Path::new(&text("projectCwd")), guided.workspace());
    assert_eq!(input["projectId"], "p1");
    assert_eq!(
        input["modelSelection"],
        json!({ "instanceId": "claudeAgent", "model": "claude-haiku-4-5" })
    );
    let prompt = build_review_guide_prompt(ReviewGuidePromptInput {
        number: input["number"].as_i64().unwrap(),
        title: text("title"),
        description: text("description"),
        base_branch: text("baseBranch"),
        base_commit: text("baseCommit"),
        settled_review: text("settledReview"),
        instructions: Some(text("instructions")),
        stack: None,
    });
    assert_eq!(
        prompt["prompt"].as_str().unwrap(),
        fixture("generateReviewGuide", "prompt.txt")
    );

    // Node's tools are also told whether a run began.
    let mut failing = reference();
    failing["number"] = json!(12);
    let answer = within(guided.client.call(NODE_GENERATE, failing)).await;
    assert_eq!(answer.unwrap()["started"], true);
    within(guided.host.close()).await;
}

#[tokio::test]
async fn pull_requests_of_other_hosts_are_read_by_node() {
    let refused = json!({
        "_tag": "PullRequestOperationError", "operation": "detail", "detail": "Not here.",
    });
    let state = Arc::new(Mutex::new(Node {
        enabled: true,
        reads: json!({
            "account": { "value": null },
            "detail": { "value": { "headSha": "abc" } },
        }),
        asked: Vec::new(),
    }));
    let asked = Asked::default();
    let guided = guided(
        "https://gitlab.com/acme/web.git",
        guide_node(Arc::clone(&state)),
        fake_git_hub(Arc::clone(&asked)),
    )
    .await;
    let nothing = json!({ "guide": null, "run": null, "currentHeadSha": "abc" });
    let answer = within(guided.client.call(GET, reference())).await;
    assert_eq!(answer, Ok(nothing.clone()));

    // Node checks whose credential it is before anything is read.
    let mut routed = reference();
    routed["expectedAccountId"] = json!("42");
    let answer = within(guided.client.call(NODE_GET, routed.clone())).await;
    assert_eq!(answer, Ok(nothing));
    let reads = |state: &Mutex<Node>| -> Vec<Value> {
        let mut state = lock(state);
        let asked = std::mem::take(&mut state.asked);
        asked
            .iter()
            .map(|(_, payload)| payload["read"].clone())
            .collect()
    };
    assert_eq!(reads(&state), ["detail", "account", "detail"]);

    lock(&state).reads["account"] = json!({ "error": refused });
    for method in [GET, GENERATE, NODE_GET, NODE_GENERATE] {
        let answer = within(guided.client.call(method, routed.clone())).await;
        assert_eq!(answer, Err(CallError::Fail(refused.clone())), "{method}");
        assert_eq!(reads(&state), ["account"], "{method}");
    }
    assert_eq!(*lock(&asked), Vec::<String>::new());
}

fn is_deferral(answer: &Result<Value, CallError>) -> bool {
    matches!(answer, Err(CallError::Die(defect)) if defect["_tag"] == "OrtresdDefer")
}

#[tokio::test]
async fn node_starts_no_run_of_its_own_while_the_guides_are_ortresd_s() {
    // A Node that takes no requests.
    let guided = guided(
        "https://github.com/acme/web.git",
        Arc::new(NodeCalls::default()),
        fake_git_hub(Asked::default()),
    )
    .await;
    for (method, defers) in [
        (GET, true),
        (GENERATE, true),
        (NODE_GET, false),
        (NODE_GENERATE, false),
    ] {
        let answer = within(guided.client.call(method, reference())).await;
        assert!(matches!(answer, Err(CallError::Die(_))), "{answer:?}");
        assert_eq!(is_deferral(&answer), defers, "{method}");
    }

    let unsettled = client(&["orchestration:read"], empty_host());
    let answer = within(unsettled.call(NODE_GET, reference())).await;
    assert!(matches!(answer, Err(CallError::Die(_))), "{answer:?}");
    assert!(!is_deferral(&answer));
}

#[tokio::test]
async fn the_guides_are_node_s_when_the_tables_or_the_pull_requests_are() {
    let without = empty_host();
    without.settle(None);

    let server = server().await;
    // Migrated by a newer Node, so never ortresd's to write.
    let newer: TestTables = tables_expecting(crate::owned_tables::testing::HEAD - 1);
    let owned: Arc<OwnedTables> = Arc::clone(&newer.owned);
    let refused = empty_host();
    refused.settle(Some(ReviewGuides::new(ReviewGuideInputs {
        live: Arc::clone(&server.live),
        tables: owned,
        database_path: newer.path.to_str().unwrap().to_owned(),
        worktrees_dir: String::new(),
        git: "git".to_owned(),
    })));
    for host in [without, refused] {
        let client = client(&["orchestration:read", "orchestration:operate"], host);
        for method in [NODE_GET, NODE_GENERATE, GET, GENERATE] {
            let answer = within(client.call(method, reference())).await;
            assert!(is_deferral(&answer), "{method}: {answer:?}");
        }
    }
}

#[tokio::test]
async fn both_methods_ask_for_their_scope() {
    let client = client(&["filesystem:read"], empty_host());
    for (method, scope) in guides::METHODS {
        let Err(Failure::Fail(missing)) = require_scope(&[], scope) else {
            panic!("{scope}");
        };
        let refused = within(client.call(method, reference())).await;
        assert_eq!(refused, Err(CallError::Fail(missing)), "{method}");
        let required = crate::rpc_scopes::RPC_REQUIRED_SCOPES
            .iter()
            .find(|(name, _)| *name == method);
        assert_eq!(required, Some(&(method, scope)));
    }
}

#[test]
fn an_input_node_would_refuse_goes_to_node() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    for (method, _) in guides::METHODS {
        let local = |payload: Value| {
            let request = json!({
                "_tag": "Request", "id": "1", "tag": method, "payload": payload, "headers": [],
            });
            is_local(&request, &session)
        };
        assert!(local(reference()), "{method}");
        let mut unnumbered = reference();
        unnumbered["number"] = json!("7");
        for payload in [Value::Null, json!([]), json!({}), unnumbered] {
            assert!(!local(payload.clone()), "{method} {payload}");
        }
        assert!(may_hand_back(method), "{method}");
    }
}
