#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err
)]

use std::collections::BTreeSet;
use std::sync::Mutex;

use ortres_shared::server_settings::ModelSelection;
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::support::*;
use super::super::pull_request_merge_event::{PullRequestServiceDependencies, make};
use super::*;
use crate::forge::source_control_core::server_source_control_rate_limit::is_interactive;
use crate::pull_request::pull_request_provider_registry::PullRequestProviderRegistry;
use crate::pull_request::pull_request_review_guide_service::{
    self as guides, GitDriver, PullRequestReviewGuideDependencies, ReviewGuidePlan,
    tests::SqliteReviewGuides,
};

#[derive(Clone)]
struct Syncs(Held<Vec<ThreadPullRequestKey>>);

impl PullRequestSyncReactor for Syncs {
    fn request_sync(&self, key: ThreadPullRequestKey) -> BoxFuture<'_, ()> {
        self.0.push(key);
        Box::pin(std::future::ready(()))
    }
}

struct Server {
    rpc: PullRequestRpc,
    synced: Held<Vec<ThreadPullRequestKey>>,
}

/// The handlers over one project, with review guides turned off.
fn server(provider: Fake) -> Server {
    let harness = setup([web()], [provider]).build();
    server_over((*harness).clone())
}

fn server_over(pull_requests: PullRequestService) -> Server {
    let dependencies = &pull_requests.0.dependencies;
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE pull_request_review_guides (
                host TEXT NOT NULL,
                repository TEXT NOT NULL,
                number INTEGER NOT NULL,
                guide_json TEXT NOT NULL,
                PRIMARY KEY (host, repository, number)
            ) WITHOUT ROWID",
        )
        .unwrap();
    let review_guides = guides::make(PullRequestReviewGuideDependencies {
        pull_requests: Arc::new(pull_requests.clone()),
        guides: Arc::new(SqliteReviewGuides(Mutex::new(connection))),
        projects: Arc::clone(&dependencies.projects),
        definitions: Arc::clone(&dependencies.definitions),
        get_plan: Arc::new(|_| {
            Box::pin(std::future::ready(Ok(ReviewGuidePlan {
                enabled: false,
                instructions: String::new(),
                model_selection: ModelSelection {
                    instance_id: "codex".to_owned(),
                    model: "gpt-6-luna".to_owned(),
                    options: None,
                },
            })))
        }),
        generate_review_guide: Arc::new(|_| panic!("no guide may be written")),
        git: Arc::new(GitDriver("git".to_owned())),
        worktrees_dir: String::new(),
        clock: Arc::clone(&dependencies.clock),
    });
    let synced = Held::list();
    Server {
        rpc: PullRequestRpc {
            pull_requests,
            review_guides: Some(review_guides),
            sync: Some(Arc::new(Syncs(synced.clone()))),
        },
        synced,
    }
}

impl Server {
    async fn call(&self, method: &str, payload: Value) -> Result<Value, Failure> {
        self.rpc
            .call(&format!("pullRequests.{method}"), payload)
            .await
    }
}

fn readable() -> Fake {
    fake("github")
        .answers(
            ProviderMethod::GetChangeRequest,
            hosted_change_request("body"),
        )
        .answers(ProviderMethod::GetChangeRequestActivity, empty_activity())
}

fn key(number: i64) -> ThreadPullRequestKey {
    ThreadPullRequestKey {
        host: "github.com".to_owned(),
        repository: "acme/web".to_owned(),
        number,
    }
}

fn failure(answer: Result<Value, Failure>) -> Value {
    match answer {
        Err(Failure::Fail(error)) => error,
        other => panic!("expected a contract error, got {other:?}"),
    }
}

#[test]
fn every_method_names_the_scope_the_server_requires() {
    for (method, scope) in METHODS.into_iter().chain(STREAMS) {
        assert_eq!(
            crate::rpc_scopes::RPC_REQUIRED_SCOPES
                .iter()
                .find(|(name, _)| *name == method)
                .map(|(_, scope)| *scope),
            Some(scope),
            "{method}"
        );
    }
    let answered: BTreeSet<&str> = METHODS
        .iter()
        .chain(&STREAMS)
        .map(|(method, _)| *method)
        .collect();
    let left: Vec<&str> = crate::rpc_scopes::RPC_REQUIRED_SCOPES
        .iter()
        .map(|(method, _)| *method)
        .filter(|method| method.starts_with("pullRequests.") && !answered.contains(method))
        .collect();
    assert_eq!(left, ["pullRequests.linkedThreads"]);
}

fn names(fields: impl IntoIterator<Item = impl Into<String>>) -> BTreeSet<String> {
    fields.into_iter().map(Into::into).collect()
}

/// The decoder names the fields the generated contract schema names, and requires the same ones.
#[test]
fn every_payload_has_the_fields_of_its_contract_schema() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/rpc");
    for (method, _) in METHODS {
        let schema = std::fs::read_to_string(format!("{folder}/{method}.json")).unwrap();
        let schema: Value = serde_json::from_str(&schema).unwrap();
        let schema = &schema["payload"]["schema"];
        let fields = payload_fields(method).unwrap();
        let fields = || fields.iter().copied().flatten();
        assert_eq!(
            names(fields().map(|field| field.name)),
            names(schema["properties"].as_object().unwrap().keys()),
            "{method}"
        );
        let required = schema["required"].as_array().into_iter().flatten();
        assert_eq!(
            names(
                fields()
                    .filter(|field| field.required)
                    .map(|field| field.name)
            ),
            names(required.map(|name| name.as_str().unwrap())),
            "{method}"
        );
    }
}

fn decoded(method: &str, changes: Value) -> Option<Value> {
    decode_payload(
        &format!("pullRequests.{method}"),
        &with(&web_ref(), changes),
    )
}

#[test]
fn a_payload_is_trimmed_and_loses_nulls_and_unknown_fields() {
    let payload = json!({
        "host": null,
        "repository": " acme/web\n",
        "title": " T ",
        "body": "  code ",
        "extra": 1,
    });
    assert_eq!(
        decoded("update", payload),
        Some(json!({
            "projectId": "p1",
            "repository": "acme/web",
            "number": 1,
            "title": "T",
            "body": "  code ",
        }))
    );
    let list =
        json!({ "state": "open", "cursors": { " a ": " b " }, "filters": { "labels": [["x"]] } });
    assert_eq!(
        decode_payload("pullRequests.list", &list),
        Some(json!({ "state": "open", "filters": { "labels": [["x"]] }, "cursors": { "a": "b" } }))
    );
}

#[tokio::test]
async fn what_the_schema_would_reject_goes_back_to_node() {
    let server = server(fake("github"));
    let position = json!({ "kind": "context", "oldLine": 1, "newLine": 1 });
    for (method, changes) in [
        ("detail", json!({ "number": 0 })),
        ("detail", json!({ "projectId": " " })),
        ("detail", json!({ "allowStale": "no" })),
        ("comment", json!({ "body": "" })),
        ("comment", json!({ "body": "x".repeat(65_537) })),
        // Counted in UTF-16 units.
        ("comment", json!({ "body": "😀".repeat(32_769) })),
        ("update", json!({ "title": "x".repeat(1_025) })),
        ("setLabels", json!({ "labels": [], "applied": true })),
        (
            "setLabels",
            json!({ "labels": vec!["x"; 26], "applied": true }),
        ),
        ("setReaction", json!({ "content": "+1", "reacted": true })),
        ("runAction", json!({ "action": "delete" })),
        (
            "runAction",
            json!({ "action": "merge", "replyWithSummary": false }),
        ),
        (
            "setFilesViewed",
            json!({ "files": [{ "path": "", "viewed": true }] }),
        ),
        (
            "submitReview",
            json!({
                "verdict": "comment",
                "body": "",
                "comments": [{ "path": "a", "position": position, "body": "b" }],
            }),
        ),
        ("list", json!({ "state": "open", "limit": 501 })),
        ("list", json!({ "state": "open", "cursors": { "a": null } })),
        ("listStats", json!({ "refs": vec![web_ref(); 501] })),
        ("filterOptions", json!({ "kind": "assignees" })),
        ("linkedThreads", json!({})),
    ] {
        assert_eq!(
            server.call(method, with(&web_ref(), changes)).await,
            Err(hand_back()),
            "{method}"
        );
    }
    assert_eq!(
        server.call("detail", json!([])).await,
        Err(hand_back()),
        "not an object"
    );
}

#[tokio::test]
async fn a_failure_is_the_contract_error_with_a_defect_for_its_cause() {
    let failing = fake("github").fails(ProviderMethod::GetChangeRequest, request_failed());
    let error = failure(server(failing).call("detail", web_ref()).await);
    assert_eq!(error["_tag"], OPERATION_ERROR);
    assert_eq!(error["operation"], "detail");
    assert_eq!(
        error["cause"],
        json!({ "name": "PullRequestProviderError", "message": request_failed().message() })
    );
    let unusable = fake("github").fails(
        ProviderMethod::GetChangeRequest,
        unusable("github", "missing-tool"),
    );
    let error = failure(server(unusable).call("detail", web_ref()).await);
    assert_eq!(error["_tag"], UNAVAILABLE_ERROR);
    assert_eq!(error["reason"], "cli-missing");
}

#[tokio::test]
async fn an_operation_runs_only_as_the_account_the_caller_expects() {
    let commented = Held::count();
    let counted = commented.clone();
    let server = server(
        readable()
            .verifies(|| Ok(identity("101", "octocat", "credential")))
            .says(ProviderMethod::Comment, move |_| {
                counted.add();
                Value::Null
            }),
    );
    let comment = |account: &str| {
        let routed = json!({ "host": "github.com", "expectedAccountId": account, "body": "hi" });
        with(&web_ref(), routed)
    };
    let error = failure(server.call("comment", comment("202")).await);
    assert_eq!(error["operation"], "routeIdentity");
    assert_eq!(commented.get(), 0);
    assert_eq!(
        server.call("comment", comment("101")).await,
        Ok(Value::Null)
    );
    assert_eq!(commented.get(), 1);
}

#[tokio::test]
async fn only_an_opened_pull_request_is_read_as_interactive() {
    for (method, interactive) in [("detail", true), ("activity", true), ("summary", false)] {
        let seen = Held::list();
        let (detail, activity) = (seen.clone(), seen.clone());
        let server = server(
            fake("github")
                .says(ProviderMethod::GetChangeRequest, move |_| {
                    detail.push(is_interactive());
                    hosted_change_request("body")
                })
                .says(ProviderMethod::GetChangeRequestActivity, move |_| {
                    activity.push(is_interactive());
                    empty_activity()
                }),
        );
        server.call(method, web_ref()).await.unwrap();
        let seen = seen.get();
        assert!(!seen.is_empty(), "{method}");
        assert!(seen.iter().all(|read| *read == interactive), "{method}");
    }
}

#[tokio::test]
async fn an_action_asks_for_a_sync_once_it_succeeded() {
    let close = with(&web_ref(), json!({ "action": "close" }));
    let refusing = server(readable().fails(ProviderMethod::RunAction, request_failed()));
    failure(refusing.call("runAction", close.clone()).await);
    assert_eq!(refusing.synced.get(), []);
    let acting = server(readable());
    assert_eq!(acting.call("runAction", close).await, Ok(Value::Null));
    // Without a host, the project's own repository names it.
    assert_eq!(acting.synced.get(), [key(1)]);
}

#[tokio::test]
async fn invalidating_a_reference_asks_for_a_sync_unless_only_its_viewed_files_changed() {
    let hosted = |number: i64| {
        with(
            &web_ref(),
            json!({ "host": "github.com", "number": number }),
        )
    };
    let server = server(readable());
    let mut refreshes = server
        .rpc
        .subscribe("pullRequests.subscribeRefreshes")
        .unwrap();
    for payload in [
        json!({}),
        json!({ "reference": hosted(1), "filesViewedOnly": true }),
        json!({ "reference": hosted(2), "filesViewedOnly": false }),
        json!({ "reference": hosted(3) }),
    ] {
        assert_eq!(server.call("invalidate", payload).await, Ok(Value::Null));
    }
    assert_eq!(server.synced.get(), [key(2), key(3)]);
    assert!(refreshes.next().await.unwrap().is_i64());
}

#[tokio::test]
async fn linked_thread_refreshes_have_a_stream_of_their_own() {
    let server = server(readable());
    let mut refreshes = server
        .rpc
        .subscribe("pullRequests.subscribeLinkedThreadRefreshes")
        .unwrap();
    server.rpc.pull_requests.notify_linked_threads_changed();
    assert_eq!(refreshes.next().await, Some(json!(1)));
    assert!(server.rpc.subscribe("pullRequests.detail").is_none());
}

#[tokio::test]
async fn routing_answers_only_the_fields_the_contract_names() {
    let server = server(fake("github").answers(
        ProviderMethod::GetRoutingIdentity,
        json!({ "accountId": "101", "viewer": "octocat", "credentialFingerprint": "secret" }),
    ));
    assert_eq!(
        server.call("routing", web_ref()).await,
        Ok(json!({
            "host": "github.com",
            "provider": "github",
            "accountId": "101",
            "viewer": "octocat",
            "projectTitle": "web",
            "workspaceRoot": "/w",
        }))
    );
    assert_eq!(
        server
            .call("routingIdentity", json!({ "host": "github.com" }))
            .await,
        Ok(json!({
            "host": "github.com",
            "provider": "github",
            "accountId": "101",
            "viewer": "octocat",
        }))
    );
}

#[tokio::test]
async fn review_guides_answer_through_their_service() {
    let server = server(readable());
    let guide = server.call("reviewGuide", web_ref()).await.unwrap();
    assert_eq!(guide["guide"], Value::Null);
    assert_eq!(guide["run"], Value::Null);
    let error = failure(server.call("generateReviewGuide", web_ref()).await);
    assert_eq!(error["operation"], "generateReviewGuide");
    assert_eq!(
        error["detail"],
        "Review guides are off. Turn them on in Settings → Source control & issues."
    );
}

/// The server runs each handler in a task of its own.
#[test]
fn a_call_can_move_between_threads() {
    fn is_send<T: Send>(_: T) {}
    let server = server(fake("github"));
    is_send(server.rpc.call("pullRequests.detail", web_ref()));
}

/// ortresd answers on the main thread, whose stack is 1 MiB on Windows.
#[test]
fn every_method_fits_the_stack_of_the_main_thread() {
    let payloads = json!({
        "list": { "state": "open" },
        "listStats": { "refs": [web_ref()] },
        "filterOptions": { "kind": "labels" },
        "routingIdentity": { "host": "github.com" },
        "reportState": { "reference": web_ref(), "state": "open" },
        "invalidate": { "reference": web_ref() },
        "threadComments": { "threadId": "t", "cursor": "c" },
        "diffFileContents": { "changeType": "change", "oldPath": "a", "newPath": "a" },
        "setFilesViewed": { "files": [{ "path": "a", "viewed": true }] },
        "runAction": { "action": "merge", "mergeMethod": "merge" },
        "update": { "title": "New" },
        "comment": { "body": "b" },
        "updateComment": { "commentId": "1", "kind": "issue-comment", "body": "b" },
        "submitReview": { "verdict": "approve", "body": "", "comments": [] },
        "replyToThread": { "threadId": "t", "body": "b" },
        "setThreadResolution": { "threadId": "t", "resolved": true },
        "setReaction": { "content": "heart", "reacted": true },
        "requestReviewers": {
            "reviewers": [{ "id": "a", "kind": "user" }],
            "requested": true,
        },
        "setLabels": { "labels": ["bug"], "applied": true },
    });
    for (method, _) in METHODS {
        let name = method.strip_prefix("pullRequests.").unwrap();
        let payload = with(
            &web_ref(),
            payloads.get(name).cloned().unwrap_or_else(|| json!({})),
        );
        let answer = std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let provider = [
                    ProviderMethod::GetRoutingIdentity,
                    ProviderMethod::ListChangeRequestStats,
                    ProviderMethod::GetChangeRequestPreview,
                    ProviderMethod::GetChangeRequestChecks,
                    ProviderMethod::GetChangeRequestSummary,
                    ProviderMethod::GetChangeRequestStack,
                    ProviderMethod::GetReviewThreadComments,
                    ProviderMethod::GetDiff,
                    ProviderMethod::GetDiffFilePaths,
                    ProviderMethod::GetDiffFileContents,
                    ProviderMethod::GetFilesViewed,
                    ProviderMethod::GetFileStats,
                    ProviderMethod::SetFilesViewed,
                    ProviderMethod::GetFileRevisions,
                    ProviderMethod::ListLabelCandidates,
                    ProviderMethod::SetLabels,
                    ProviderMethod::ListRepositoryLabels,
                ]
                .into_iter()
                .fold(readable(), |provider, method| {
                    provider.fails(method, request_failed())
                });
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async { server(provider).rpc.call(method, payload).await })
            })
            .unwrap()
            .join()
            .unwrap_or_else(|_| panic!("{method} panicked"));
        assert_ne!(answer, Err(hand_back()), "{method}");
    }
}

#[tokio::test]
async fn settings_only_node_can_read_send_the_request_back() {
    let harness = setup([web()], [readable()]).build();
    let given = &harness.0.dependencies;
    let server = server_over(make(PullRequestServiceDependencies {
        registry: PullRequestProviderRegistry::from_providers(Vec::new()),
        definitions: Arc::clone(&given.definitions),
        get_settings: Arc::new(|| Box::pin(std::future::ready(Err(json!("managed"))))),
        projects: Arc::clone(&given.projects),
        resolve_repository_identity: Arc::clone(&given.resolve_repository_identity),
        source_control_providers: Arc::clone(&given.source_control_providers),
        rate_limits: Arc::clone(&given.rate_limits),
        files_viewed_store: Arc::clone(&given.files_viewed_store),
        read_cache: Arc::clone(&given.read_cache),
        clock: Arc::clone(&given.clock),
        sleep: Arc::clone(&given.sleep),
    }));
    for (method, payload) in [
        ("detail", web_ref()),
        ("comment", with(&web_ref(), json!({ "body": "b" }))),
        ("invalidate", json!({ "reference": web_ref() })),
    ] {
        assert_eq!(
            server.call(method, payload).await,
            Err(hand_back()),
            "{method}"
        );
    }
    assert!(server.synced.get().is_empty());
}
