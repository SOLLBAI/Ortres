#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use futures::StreamExt;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, HttpResponse, layer_over,
};
use crate::server_source_control_host::SourceControlHost;
use crate::source_control::source_control_services::built_in_drivers_for;
use crate::source_control::source_control_services::tests::services;
use crate::source_control::test_host::{ProbeHost, output};

#[path = "live_background_tests.rs"]
mod background_reads;
#[path = "live_forges_tests.rs"]
mod forges;
#[path = "live_golden_tests.rs"]
mod golden;
#[path = "live_guides_tests.rs"]
mod guide_runs;
#[path = "live_refresh_tests.rs"]
mod refreshing;
#[path = "live_writes_tests.rs"]
mod writes;

const OLD: &str = "1111111111111111111111111111111111111111";
const NEW: &str = "2222222222222222222222222222222222222222";

/// Every request the fake GitHub got, as `METHOD path` or the GraphQL operation.
type Asked = Arc<Mutex<Vec<String>>>;

fn answered(request: &HttpRequest) -> (String, String) {
    let path = request
        .url
        .trim_start_matches("https://api.github.com/")
        .to_owned();
    let diff = request
        .headers
        .iter()
        .any(|(name, value)| name == "accept" && value.contains("diff"));
    if path == "graphql" {
        let body = String::from_utf8_lossy(request.body.as_deref().unwrap_or_default());
        let pull = |fields: Value| json!({ "data": { "repository": fields } }).to_string();
        let (name, answer) = if body.contains("viewerViewedState") {
            let files = json!({
                "nodes": [{ "path": "src/a.ts", "viewerViewedState": "VIEWED" }],
                "pageInfo": { "hasNextPage": false, "endCursor": null },
            });
            (
                "filesViewed",
                pull(json!({ "pullRequest": { "files": files } })),
            )
        } else if body.contains("query PullRequestWatchFingerprint") {
            let watched = json!({
                "state": "OPEN",
                "mergeable": "MERGEABLE",
                "headRefOid": NEW,
                "comments": { "totalCount": 0, "nodes": [] },
                "reviews": { "totalCount": 0, "nodes": [] },
                "reviewThreads": { "totalCount": 0 },
                "mergeQueueRemovals": { "filteredCount": 0 },
                "commits": { "nodes": [] },
            });
            // The reads of one moment go out as one query, each under a name of its own.
            let answer = json!({ "data": { "_0_repository": { "pullRequest": watched } } });
            ("watched", answer.to_string())
        } else if body.contains("query PullRequestSubject") {
            let answer = json!({ "data": {
                "repository": { "pullRequest": { "id": "PR_7" } },
                "node": {
                    "__typename": "PullRequestReviewThread",
                    "id": "T1",
                    "threadPullRequest": { "id": "PR_7" },
                },
            }});
            ("subject", answer.to_string())
        } else if body.contains("resolveReviewThread") {
            let thread = json!({ "thread": { "isResolved": true } });
            (
                "resolve",
                json!({ "data": { "resolveReviewThread": thread } }).to_string(),
            )
        } else {
            let permissions = json!({
                "mergeCommitAllowed": true,
                "squashMergeAllowed": true,
                "rebaseMergeAllowed": true,
                "autoMergeAllowed": false,
                "viewerPermission": "WRITE",
                "pullRequest": {
                    "viewerCanUpdate": true,
                    "viewerDidAuthor": false,
                    "headRepository": null,
                },
            });
            ("permissions", pull(permissions))
        };
        return (name.to_owned(), answer);
    }
    let layers = json!([{
        "number": 7, "head": { "ref": "feature", "sha": NEW }, "state": "open", "draft": false,
    }]);
    let stack = json!({
        "number": 3,
        "url": "https://api.github.com/repos/acme/web/stacks/3",
        "base": { "ref": "main" },
        "pull_requests": layers,
    });
    let answer = if path == "user" {
        json!({ "id": 1, "login": "octocat" }).to_string()
    } else if path.ends_with("stacks?pull_request=7") {
        json!([stack]).to_string()
    } else if path.ends_with("stacks/3") {
        stack.to_string()
    } else if diff {
        "diff --git a/src/a.ts b/src/a.ts\n--- a/src/a.ts\n+++ b/src/a.ts\n@@ -1 +1 @@\n-one\n+two\n"
            .to_owned()
    } else if path.ends_with("pulls/7") {
        json!({ "base": { "sha": OLD }, "head": { "sha": NEW } }).to_string()
    } else if path.contains("/compare/") {
        json!({ "merge_base_commit": { "sha": OLD } }).to_string()
    } else if path.ends_with(&format!("contents/src/a.ts?ref={OLD}")) {
        "one\n".to_owned()
    } else if path.ends_with(&format!("contents/src/a.ts?ref={NEW}")) {
        "two\n".to_owned()
    } else {
        "[]".to_owned()
    };
    (format!("{} {path}", request.method), answer)
}

fn fake_git_hub(asked: Asked) -> HttpClient {
    Arc::new(move |request| {
        let (name, body) = answered(&request);
        lock(&asked).push(name);
        std::future::ready(Ok(HttpResponse {
            status: 200,
            headers: HashMap::from([("content-type".to_owned(), "application/json".to_owned())]),
            body: futures::stream::iter([Ok(body.into_bytes())]).boxed(),
        }))
        .boxed()
    })
}

/// A Node that answers each call, holding the epochs a test moves.
fn fake_node(epochs: Arc<Mutex<Value>>, told: Asked) -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let calls = Arc::clone(&node);
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let now = lock(&epochs).clone();
                let answer = match request["tag"].as_str() {
                    Some("pullRequestEpochs") => now,
                    Some("pullRequestListingEpochs") => {
                        let refs = request["payload"]["refs"].as_array().unwrap();
                        let mut answer = now.clone();
                        answer["pulls"] = refs.iter().map(|_| now.clone()).collect();
                        answer
                    }
                    _ => {
                        lock(&told).push(format!("{}", request["payload"]));
                        Value::Null
                    }
                };
                calls.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
            }
        }
    });
    node
}

/// A fake that never answers must fail the test, not hang the run.
async fn within<T>(call: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), call)
        .await
        .expect("no answer within 20 s")
}

struct Server {
    live: Arc<PullRequestLive>,
    asked: Asked,
    told: Asked,
    epochs: Arc<Mutex<Value>>,
    _folder: tempfile::TempDir,
}

fn git(cwd: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}");
}

async fn server_with(remote: &str, node: Option<Arc<NodeCalls>>) -> Server {
    let asked = Asked::default();
    server_over(remote, node, fake_git_hub(Arc::clone(&asked)), asked).await
}

/// `asked` is what `git_hub` writes to.
async fn server_over(
    remote: &str,
    node: Option<Arc<NodeCalls>>,
    git_hub: HttpClient,
    asked: Asked,
) -> Server {
    server_with_settings(remote, node, git_hub, asked, json!({})).await
}

async fn server_with_settings(
    remote: &str,
    node: Option<Arc<NodeCalls>>,
    git_hub: HttpClient,
    asked: Asked,
    settings: Value,
) -> Server {
    let folder = tempfile::tempdir().unwrap();
    let workspace = folder.path().join("web");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "--quiet"]);
    git(&workspace, &["remote", "add", "origin", remote]);
    let database = folder.path().join("state.sqlite");
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE projection_projects (
               project_id TEXT PRIMARY KEY, title TEXT NOT NULL, workspace_root TEXT NOT NULL,
               scripts_json TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
               deleted_at TEXT, default_model_selection_json TEXT, default_thread_env_mode TEXT,
               favicon_path TEXT, auto_pull INTEGER NOT NULL DEFAULT 0, project_icon_json TEXT,
               pinned_at TEXT, archived_at TEXT, has_custom_title INTEGER NOT NULL DEFAULT 0,
               tracked_folders_json TEXT NOT NULL DEFAULT '[]');
             CREATE TABLE pull_request_files_viewed (
               provider TEXT NOT NULL, host TEXT NOT NULL, repository TEXT NOT NULL,
               number INTEGER NOT NULL, viewer TEXT NOT NULL, path TEXT NOT NULL, revision TEXT,
               viewed_at TEXT NOT NULL,
               PRIMARY KEY (provider, host, repository, number, viewer, path))",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json,
               created_at, updated_at) VALUES ('p1', 'Web', ?1, '[]', ?2, ?2)",
            rusqlite::params![workspace.to_str().unwrap(), "2026-01-01T00:00:00.000Z"],
        )
        .unwrap();

    let told = Asked::default();
    let epochs = Arc::new(Mutex::new(json!({
        "instance": 1, "counter": 0, "reads": 0, "filesViewed": 0, "listings": 0,
        "everything": 0,
    })));
    let node = node.unwrap_or_else(|| fake_node(Arc::clone(&epochs), Arc::clone(&told)));

    let sign_ins = settings.get("sourceControlHosts").cloned();
    let app_client_id = sign_ins.is_some().then(|| "Iv-made-up".to_owned());
    let mut services = Arc::into_inner(services(folder.path()).await).unwrap();
    services.read_settings = Arc::new(move || Some(settings.clone()));
    let mut host = ProbeHost::versions(|_| None);
    if let Some(sign_ins) = sign_ins {
        host.settings = Arc::new(Mutex::new(json!({ "sourceControlHosts": sign_ins })));
    }
    host.run = Arc::new(|input| {
        if input.command == "glab" {
            return std::future::ready(forges::glab(&input)).boxed();
        }
        let token = if input.args.first().is_some_and(|arg| arg == "auth") {
            "gho_test\n"
        } else {
            ""
        };
        std::future::ready(Ok(output(token.to_owned()))).boxed()
    });
    let host = Arc::new(host);
    services.github = layer_over(
        git_hub,
        Arc::clone(&node),
        host.clone(),
        Arc::clone(&services.limits),
        ortres_shared::feature_flags::FeatureFlags(
            ortres_shared::feature_flags::FeatureFlagValues {
                secret_providers: false,
                tanstack_source: false,
                github_app_client_id: app_client_id,
            },
        ),
        HashMap::new(),
        folder.path().to_string_lossy().into_owned(),
    )
    .await;
    let forges: Arc<dyn SourceControlHost> = host.clone();
    services.drivers = built_in_drivers_for(&services.definitions, false, &forges)
        .await
        .unwrap();
    services.host = host;
    let live = PullRequestLive::new(Arc::new(services), node, database.to_str().unwrap()).unwrap();
    Server {
        live: Arc::new(live),
        asked,
        told,
        epochs,
        _folder: folder,
    }
}

async fn server() -> Server {
    server_with("https://github.com/acme/web.git", None).await
}

impl Server {
    async fn call(&self, method: &str, changes: Value) -> Result<Value, Failure> {
        let mut payload = json!({ "projectId": "p1", "repository": "acme/web", "number": 7 });
        for (key, value) in changes.as_object().unwrap() {
            payload[key] = value.clone();
        }
        within(Arc::clone(&self.live).call(&format!("pullRequests.{method}"), payload)).await
    }

    fn count(&self, name: &str) -> usize {
        lock(&self.asked)
            .iter()
            .filter(|asked| asked.contains(name))
            .count()
    }
}

#[test]
fn every_method_names_the_scope_the_server_requires() {
    for (method, scope) in METHODS {
        assert_eq!(
            crate::rpc_scopes::RPC_REQUIRED_SCOPES
                .iter()
                .find(|(name, _)| *name == method)
                .map(|(_, scope)| *scope),
            Some(scope),
            "{method}"
        );
    }
}

#[tokio::test]
async fn a_stack_is_held_until_node_says_it_is_old() {
    let server = server().await;
    let stack = server.call("stack", json!({})).await.unwrap();
    assert_eq!(stack["number"], 3);
    assert_eq!(stack["base"], "main");
    assert_eq!(stack["layers"][0]["headBranch"], "feature");
    server.call("stack", json!({})).await.unwrap();
    assert_eq!(server.count("stacks?pull_request=7"), 1);

    lock(&server.epochs)["reads"] = json!(4);
    server.call("stack", json!({})).await.unwrap();
    assert_eq!(server.count("stacks?pull_request=7"), 2);
}

#[tokio::test]
async fn files_seen_are_read_again_once_node_ticks_one() {
    let server = server().await;
    let seen = json!({ "files": [{ "path": "src/a.ts", "state": "viewed" }], "truncated": false });
    assert_eq!(server.call("filesViewed", json!({})).await.unwrap(), seen);
    server.call("filesViewed", json!({})).await.unwrap();
    assert_eq!(server.count("filesViewed"), 1);

    lock(&server.epochs)["filesViewed"] = json!(9);
    server.call("filesViewed", json!({})).await.unwrap();
    assert_eq!(server.count("filesViewed"), 2);
}

#[tokio::test]
async fn the_contents_of_a_changed_file_are_read_and_no_other() {
    let server = server().await;
    let file = |path: &str| json!({ "changeType": "change", "oldPath": path, "newPath": path });
    assert_eq!(
        server
            .call("diffFileContents", file("src/a.ts"))
            .await
            .unwrap(),
        json!({ "oldContents": "one\n", "newContents": "two\n" })
    );
    let Err(Failure::Fail(error)) = server.call("diffFileContents", file("secrets.env")).await
    else {
        panic!("expected a contract error");
    };
    assert_eq!(
        error["detail"],
        "This file is not part of the change request."
    );
    assert_eq!(server.count("contents/secrets.env"), 0);
}

#[tokio::test]
async fn resolving_a_conversation_is_reported_to_node() {
    let server = server().await;
    let resolve = json!({ "threadId": "T1", "resolved": true });
    assert_eq!(
        server.call("setThreadResolution", resolve).await.unwrap(),
        Value::Null
    );
    assert_eq!(server.count("resolve"), 1);
    let told: Vec<Value> = lock(&server.told)
        .iter()
        .map(|told| serde_json::from_str(told).unwrap())
        .collect();
    assert_eq!(
        told,
        [json!({
            "projectId": "p1", "host": "github.com", "repository": "acme/web", "number": 7,
            "succeeded": true,
        })]
    );
}

#[tokio::test]
async fn another_hosts_project_goes_back_to_node_unasked() {
    let server = server_with("https://gitlab.com/acme/web.git", None).await;
    for method in ["stack", "filesViewed"] {
        assert_eq!(server.call(method, json!({})).await, Err(hand_back()));
    }
    assert_eq!(lock(&server.asked).len(), 0);
}

#[tokio::test]
async fn without_node_nothing_is_asked_of_the_host() {
    let server = server_with(
        "https://github.com/acme/web.git",
        Some(Arc::new(NodeCalls::default())),
    )
    .await;
    let resolve = json!({ "threadId": "T1", "resolved": true });
    assert_eq!(
        server.call("setThreadResolution", resolve).await,
        Err(hand_back())
    );
    assert_eq!(server.call("stack", json!({})).await, Err(hand_back()));
    assert_eq!(lock(&server.asked).len(), 0);
}
