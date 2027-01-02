#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;

use super::super::server_git_cafe_api::testing::{
    FakeGitCafe, Reply, Route, SentRequest, fixed, moved, refused, route,
};
use super::limit::{DiffFileInput, ListChangeRequestsInput, SubmitReviewInput};
use super::read_comments::RunActionInput;
use super::*;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderDiffFileContents, ProviderDiffFilePath, ProviderDiffFilePaths, PullRequestInvolvement,
    PullRequestReactionContent,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequestPage, ProviderCheckReference, ProviderListCursor, PullRequestActor,
    PullRequestLabel, PullRequestMergeCapabilities,
};

const TIMESTAMP: &str = "2026-09-12T12:00:00Z";
const HEAD_OID: &str = "0123456789abcdef0123456789abcdef01234567";
const BASE_OID: &str = "89abcdef0123456789abcdef0123456789abcdef";
const PULL: &str = "GET /repos/owner/repo/pulls/7";
const PULLS: &str = "GET /repos/owner/repo/pulls";
const CHANGES: &str = "GET /repos/owner/repo/pulls/7/changes";
const DIFF_FILES: &str = "POST /repos/owner/repo/pulls/7/diff-files";
const STACK: &str = "GET /repos/owner/repo/pulls/7/stack";
const REVIEWERS: &str = "GET /repos/owner/repo/pulls/7/reviewers";
const CANDIDATES: &str = "GET /repos/owner/repo/pulls/7/reviewer-candidates";
const PULL_LABELS: &str = "GET /repos/owner/repo/pulls/7/labels";
const LABELS: &str = "GET /repos/owner/repo/labels";
const STATUS: &str = "GET /repos/owner/repo/pulls/7/status";
const MERGE: &str = "POST /repos/owner/repo/pulls/7/merge";
const BLOB: &str = "GET /repos/owner/repo/blob";

fn on(host: &str) -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: "/repo".to_string(),
        repository: "owner/repo".to_string(),
        host: host.to_string(),
    }
}

fn target() -> ProviderRepositoryRef {
    on("git.cafe")
}

fn provider(server: &FakeGitCafe) -> GitCafePullRequestProvider {
    GitCafePullRequestProvider::make(Arc::clone(&server.api))
}

/// `{ ...base, ...fields }`.
fn with(mut base: Value, fields: Value) -> Value {
    let Value::Object(fields) = fields else {
        panic!("expected an object");
    };
    base.as_object_mut().unwrap().extend(fields);
    base
}

fn actor() -> Value {
    json!({
        "kind": "local",
        "actorId": "act_one",
        "handle": "alice",
        "displayName": null,
        "avatarUrl": "/avatars/one",
    })
}

fn pull() -> Value {
    json!({
        "id": "pr_one",
        "number": 7,
        "title": "Change",
        "state": "open",
        "draft": false,
        "sourceBranch": "feature",
        "targetBranch": "main",
        "headOid": HEAD_OID,
        "observedBaseOid": BASE_OID,
        "mergeRoute": "provider",
        "author": actor(),
        "createdAt": TIMESTAMP,
        "updatedAt": TIMESTAMP,
        "version": 4,
        "description": "Body",
        "closedAt": null,
        "mergedAt": null,
        "sourceRepo": null,
        "capabilities": {
            "comment": true, "review": true, "merge": true, "edit": true, "moderate": true,
        },
    })
}

fn page(items: Value) -> Value {
    json!({ "items": items, "next": null })
}

fn labels() -> [Value; 2] {
    [
        json!({ "id": "label_bug", "name": "bug", "color": "#d73a4a", "description": null }),
        json!({
            "id": "label_docs",
            "name": "docs",
            "color": "#0075ca",
            "description": "Documentation",
        }),
    ]
}

fn root() -> Value {
    json!({
        "id": "root",
        "threadId": "root",
        "version": 2,
        "author": actor(),
        "body": "Review",
        "path": "file.ts",
        "line": 3,
        "side": "right",
        "createdAt": TIMESTAMP,
        "commitOid": HEAD_OID,
        "resolvedAt": null,
        "capabilities": {
            "edit": true,
            "hide": false,
            "unhide": false,
            "delete": false,
            "resolve": true,
            "unresolve": false,
        },
    })
}

/// The stack route and one pull per `(number, head, state)`.
fn stack(members: &[(i64, &str, &str)]) -> Vec<(String, Route)> {
    let layers: Vec<Value> = members
        .iter()
        .enumerate()
        .map(|(index, (number, _, state))| {
            json!({
                "pullRequestNumber": number,
                "title": format!("Layer {number}"),
                "state": state,
                "draft": false,
                "sourceBranch": format!("layer-{number}"),
                "position": index + 1,
            })
        })
        .collect();
    let stack = json!({
        "stack": {
            "id": "stack-one",
            "number": 3,
            "revision": 5,
            "landingBase": "main",
            "members": layers,
        },
    });
    let mut routes = vec![fixed(STACK, stack)];
    routes.extend(members.iter().map(|(number, head_oid, _)| {
        fixed(
            &format!("GET /repos/owner/repo/pulls/{number}"),
            with(pull(), json!({ "number": number, "headOid": head_oid })),
        )
    }));
    routes
}

fn assert_request_id(body: &Value) {
    let pattern =
        Regex::new("^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")
            .unwrap();
    assert!(pattern.is_match(body["requestId"].as_str().unwrap()));
}

/// `assert.deepInclude`.
fn assert_includes(actual: &Value, expected: Value) {
    for (name, value) in expected.as_object().unwrap() {
        assert_eq!(&actual[name], value, "{name}");
    }
}

fn snapshot() -> Value {
    json!({ "version": 4, "headOid": HEAD_OID, "comparisonBaseOid": BASE_OID })
}

#[derive(Debug, Clone, Copy)]
enum DiffRead {
    Diff,
    Paths,
}

const DIFF_READS: [DiffRead; 2] = [DiffRead::Diff, DiffRead::Paths];

impl DiffRead {
    /// The next cursor of the page read.
    async fn read(
        self,
        provider: &GitCafePullRequestProvider,
        cursor: Option<&str>,
    ) -> Result<Option<String>, PullRequestProviderError> {
        match self {
            Self::Diff => provider
                .get_diff(&target(), 7, cursor, None)
                .await
                .map(|slice| slice.next_cursor),
            Self::Paths => provider
                .get_diff_file_paths(&target(), 7, cursor, None)
                .await
                .map(|paths| paths.next_cursor),
        }
    }
}

#[tokio::test]
async fn pages_changed_paths_without_fetching_diff_file_hunks() {
    let server = FakeGitCafe::new(vec![
        fixed(PULL, pull()),
        route(CHANGES, |request| {
            let later = request.query("after").is_some();
            let item = if later {
                json!({ "path": "gone.ts", "status": "deleted" })
            } else {
                json!({ "path": "new name.ts", "oldPath": "old name.ts", "status": "renamed" })
            };
            let next = (!later).then_some("next-page");
            with(snapshot(), json!({ "items": [item], "next": next }))
        }),
    ]);
    let provider = provider(&server);
    let first = provider
        .get_diff_file_paths(&target(), 7, None, None)
        .await
        .unwrap();
    let second = provider
        .get_diff_file_paths(&target(), 7, first.next_cursor.as_deref(), None)
        .await
        .unwrap();
    let paths = |old_path: &str, new_path: &str| {
        vec![ProviderDiffFilePath {
            old_path: old_path.to_string(),
            new_path: new_path.to_string(),
        }]
    };
    assert!(first.next_cursor.is_some());
    assert_eq!(first.files, paths("old name.ts", "new name.ts"));
    assert_eq!(
        second,
        ProviderDiffFilePaths {
            files: paths("gone.ts", "gone.ts"),
            next_cursor: None,
        }
    );
    assert!(
        !server
            .sent()
            .iter()
            .any(|request| request.path.contains("/diff-file"))
    );
}

#[tokio::test]
async fn rejects_a_repeated_continuation_cursor() {
    for method in DIFF_READS {
        let server = FakeGitCafe::new(vec![
            fixed(PULL, pull()),
            fixed(
                CHANGES,
                with(snapshot(), json!({ "items": [], "next": "same-page" })),
            ),
        ]);
        let provider = provider(&server);
        let cursor = method.read(&provider, None).await.unwrap().unwrap();
        let repeated = method.read(&provider, Some(&cursor)).await;
        assert!(repeated.is_err(), "{method:?}");
    }
}

#[tokio::test]
async fn refuses_a_continuation_from_a_different_revision() {
    for method in DIFF_READS {
        for changed in [
            json!({ "version": 5 }),
            json!({ "headOid": BASE_OID }),
            json!({ "comparisonBaseOid": HEAD_OID }),
        ] {
            let fields = changed.clone();
            let server = FakeGitCafe::new(vec![
                fixed(PULL, pull()),
                route(CHANGES, move |request| {
                    let page = with(snapshot(), json!({ "items": [], "next": "next-page" }));
                    if request.query("after").is_none() {
                        return page;
                    }
                    with(with(page, json!({ "next": null })), fields.clone())
                }),
            ]);
            let provider = provider(&server);
            let cursor = method.read(&provider, None).await.unwrap().unwrap();
            let continued = method.read(&provider, Some(&cursor)).await;
            assert!(continued.is_err(), "{method:?} {changed}");
        }
    }
}

#[tokio::test]
async fn reads_a_pull_that_reports_no_head_yet() {
    for method in DIFF_READS {
        let server = FakeGitCafe::new(vec![
            fixed(PULL, with(pull(), json!({ "headOid": null }))),
            fixed(CHANGES, with(snapshot(), page(json!([])))),
        ]);
        let cursor = method.read(&provider(&server), None).await.unwrap();
        assert_eq!(cursor, None, "{method:?}");
    }
}

#[tokio::test]
async fn refuses_initial_changed_paths_from_a_different_pull_revision() {
    for changed in [json!({ "version": 5 }), json!({ "headOid": BASE_OID })] {
        let server = FakeGitCafe::new(vec![
            fixed(PULL, pull()),
            fixed(
                CHANGES,
                with(with(snapshot(), changed.clone()), page(json!([]))),
            ),
        ]);
        let read = DiffRead::Paths.read(&provider(&server), None).await;
        assert!(read.is_err(), "{changed}");
    }
}

fn comparison_base() -> String {
    "a".repeat(40)
}

fn source_snapshot() -> Value {
    with(
        snapshot(),
        json!({ "comparisonBaseOid": comparison_base() }),
    )
}

const RENAMED: DiffFileInput<'static> = DiffFileInput {
    commit: None,
    change_type: "rename-changed",
    old_path: "old name.ts",
    new_path: "src/new #name.ts",
};

fn blob(request: &SentRequest) -> Value {
    json!({
        "commit": request.query("oid"),
        "oid": "b".repeat(40),
        "path": request.query("path"),
        "size": 16,
        "binary": false,
        "content": "const value = 1;",
    })
}

/// The routes a source read needs, with `overrides` winning.
fn source_server(overrides: Vec<(String, Route)>) -> FakeGitCafe {
    let mut routes = vec![
        fixed(PULL, pull()),
        fixed(CHANGES, source_snapshot()),
        route(BLOB, blob),
    ];
    routes.extend(overrides);
    FakeGitCafe::new(routes)
}

async fn read_source(
    server: &FakeGitCafe,
    file: DiffFileInput<'_>,
) -> Result<ProviderDiffFileContents, PullRequestProviderError> {
    provider(server)
        .get_diff_file_contents(&target(), 7, file)
        .await
}

fn blob_reads(server: &FakeGitCafe) -> Vec<SentRequest> {
    let mut sent = server.sent();
    sent.retain(|request| request.path.ends_with("/blob"));
    sent
}

#[tokio::test]
async fn pins_rename_source_to_the_comparison_base_and_fork_head_without_reading_branches() {
    let fork = json!({ "sourceRepo": { "owner": "fork", "name": "project" } });
    let server = source_server(vec![
        fixed(PULL, with(pull(), fork)),
        route("GET /repos/fork/project/blob", blob),
    ]);
    let result = read_source(&server, RENAMED).await.unwrap();
    assert_eq!(result.old_contents, "const value = 1;");
    assert_eq!(result.new_contents, "const value = 1;");
    let sent = server.sent();
    let changes = sent
        .iter()
        .find(|request| request.path.ends_with("/changes"))
        .unwrap();
    assert_eq!(changes.query("expectedVersion"), Some("4"));
    assert_eq!(changes.query("limit"), Some("1"));
    let reads = blob_reads(&server);
    let reads: Vec<_> = reads
        .iter()
        .map(|request| {
            (
                request.path.as_str(),
                request.query("oid").unwrap(),
                request.query("path").unwrap(),
                request.query("ref"),
            )
        })
        .collect();
    assert_eq!(
        reads,
        [
            (
                "/repos/owner/repo/blob",
                comparison_base().as_str(),
                RENAMED.old_path,
                None,
            ),
            ("/repos/fork/project/blob", HEAD_OID, RENAMED.new_path, None,),
        ]
    );
    assert!(server.writes().is_empty());
}

#[tokio::test]
async fn skips_the_absent_side_of_a_new_or_deleted_file() {
    for change_type in ["new", "deleted"] {
        let server = source_server(Vec::new());
        let file = DiffFileInput {
            change_type,
            ..RENAMED
        };
        let result = read_source(&server, file).await.unwrap();
        let absent = if change_type == "new" {
            result.old_contents
        } else {
            result.new_contents
        };
        assert_eq!(absent, "");
        assert_eq!(blob_reads(&server).len(), 1);
    }
}

#[tokio::test]
async fn refuses_a_changed_or_nonimmutable_comparison_snapshot() {
    for changed in [
        json!({ "version": 5 }),
        json!({ "headOid": BASE_OID }),
        json!({ "comparisonBaseOid": "main" }),
    ] {
        let response = with(source_snapshot(), changed.clone());
        let server = source_server(vec![fixed(CHANGES, response)]);
        let result = read_source(&server, RENAMED).await;
        assert!(result.is_err(), "{changed}");
        assert!(blob_reads(&server).is_empty(), "{changed}");
    }
}

#[tokio::test]
async fn refuses_unavailable_oversized_binary_or_mismatched_blobs() {
    for (index, fields) in [
        json!({ "binary": true, "content": null }),
        json!({ "content": "binary\0data" }),
        json!({ "size": 1_048_577 }),
        json!({ "size": 1, "content": "x".repeat(1_048_577) }),
        json!({ "size": 1, "content": "é".repeat(524_289) }),
        json!({ "commit": BASE_OID }),
        json!({ "path": "another.ts" }),
        json!({ "content": null }),
    ]
    .into_iter()
    .enumerate()
    {
        let server = source_server(vec![route(BLOB, move |request| {
            with(blob(request), fields.clone())
        })]);
        let result = read_source(&server, RENAMED).await;
        assert!(result.is_err(), "case {index}");
        assert!(server.writes().is_empty(), "case {index}");
    }
}

const NEW_FILE: DiffFileInput<'static> = DiffFileInput {
    change_type: "new",
    ..RENAMED
};

#[tokio::test]
async fn marks_http_413_and_501_blob_refusals_permanently_unavailable() {
    for (status, reason) in [(413, "oversized"), (501, "unavailable")] {
        let server = source_server(vec![refused(BLOB, status, "{}")]);
        let error = read_source(&server, NEW_FILE).await.unwrap_err();
        let cause: Value = serde_json::from_str(&error.cause.unwrap()).unwrap();
        assert_eq!(cause["_tag"], "GitCafeDiffSourceUnavailableError");
        assert_eq!(cause["reason"], reason);
    }
}

#[tokio::test]
async fn preserves_authentication_failures_from_blob_access() {
    let server = source_server(vec![refused(BLOB, 401, "{}")]);
    let error = read_source(&server, NEW_FILE).await.unwrap_err();
    assert_eq!(error.reason, "unauthenticated");
    assert_eq!(error.operation, "getDiffFileContents");
}

#[tokio::test]
async fn refuses_commit_specific_contents_consistently_with_unsupported_commit_diffs() {
    let server = FakeGitCafe::new(Vec::new());
    let file = DiffFileInput {
        commit: Some(HEAD_OID),
        ..RENAMED
    };
    assert!(read_source(&server, file).await.is_err());
    assert!(server.sent().is_empty());
}

#[tokio::test]
async fn keeps_a_staging_repositorys_requests_and_links_on_staging() {
    let server = FakeGitCafe::with(
        vec![fixed(PULL, pull())],
        200,
        &[
            ("CAFE_TOKEN", "env-token"),
            ("CAFE_HOST", "staging.git.cafe"),
        ],
    );
    let provider = provider(&server);
    let input = on("staging.git.cafe");
    let preview = provider
        .get_change_request_preview(&input, 7)
        .await
        .unwrap();
    assert_eq!(preview.number, 7);
    assert_eq!(preview.title, "Change");
    assert_eq!(preview.url, "https://staging.git.cafe/owner/repo/pulls/7");
    assert_eq!(
        preview.author,
        Some(PullRequestActor {
            is_bot: None,
            login: "alice".to_string(),
            name: None,
            avatar_url: Some("https://staging.git.cafe/avatars/one".to_string()),
        })
    );
    assert_eq!(preview.state, "open");
    assert!(!preview.is_draft);
    assert_eq!(preview.created_at, TIMESTAMP);
    let summary = provider
        .get_change_request_summary(&input, 7)
        .await
        .unwrap();
    assert_eq!(summary.url, "https://staging.git.cafe/owner/repo/pulls/7");
    assert!(
        server
            .sent()
            .iter()
            .all(|request| request.host == "staging.git.cafe")
    );
    assert_eq!(server.lines(), [PULL, PULL, CHANGES]);
}

#[tokio::test]
async fn refuses_a_repository_outside_gitcafes_hosts_before_sending_anything() {
    let server = FakeGitCafe::new(Vec::new());
    let result = provider(&server)
        .get_change_request(&on("github.com"), 7)
        .await;
    assert!(result.is_err());
    assert!(server.sent().is_empty());
}

#[tokio::test]
async fn reports_a_refused_token_as_unauthenticated_and_a_limit_as_rate_limited() {
    for (status, reason) in [(401, "unauthenticated"), (429, "rate-limited")] {
        let server = FakeGitCafe::with(
            vec![fixed(STACK, json!({ "stack": null }))],
            status,
            &[("CAFE_TOKEN", "env-token")],
        );
        let error = provider(&server)
            .get_change_request_stack(&target(), 7)
            .await
            .unwrap_err();
        assert_eq!(error.reason, reason);
    }
}

/// TS checks fetch's `redirect: "manual"`. The Rust client has no such setting to read, so this
/// checks that an answer sending the token elsewhere ends the request.
#[tokio::test]
async fn never_follows_a_redirect_with_the_token() {
    let elsewhere = "https://evil.example/api/repos/owner/repo/pulls/7/stack";
    let server = FakeGitCafe::new(vec![moved(STACK, 302, elsewhere)]);
    let result = provider(&server)
        .get_change_request_stack(&target(), 7)
        .await;
    assert!(result.is_err());
    assert_eq!(server.lines(), [STACK]);
}

#[tokio::test]
async fn follows_a_renumbered_pull_requests_redirect_only_within_the_hosts_api() {
    let renumbered = FakeGitCafe::new(vec![
        moved(STACK, 301, "/api/repos/owner/repo/pulls/8/stack"),
        fixed(
            "GET /repos/owner/repo/pulls/8/stack",
            json!({ "stack": null }),
        ),
    ]);
    let stack = provider(&renumbered)
        .get_change_request_stack(&target(), 7)
        .await;
    assert_eq!(stack.unwrap(), None);
    let urls: Vec<String> = renumbered
        .sent()
        .iter()
        .map(|request| format!("{}{}", request.host, request.path))
        .collect();
    assert_eq!(
        urls,
        [
            "git.cafe/repos/owner/repo/pulls/7/stack",
            "git.cafe/repos/owner/repo/pulls/8/stack",
        ]
    );
    for location in [
        "https://evil.example/api/repos/owner/repo/pulls/8/stack",
        "//evil.example/api/repos/owner/repo/pulls/8/stack",
        "https://staging.git.cafe/api/repos/owner/repo/pulls/8/stack",
        "/repos/owner/repo/pulls/8/stack",
    ] {
        let elsewhere = FakeGitCafe::new(vec![moved(STACK, 301, location)]);
        let error = provider(&elsewhere)
            .get_change_request_stack(&target(), 7)
            .await
            .unwrap_err();
        assert_eq!(error.detail, "GitCafe answered HTTP 301.");
        assert_eq!(elsewhere.sent().len(), 1);
    }
}

#[tokio::test]
async fn reads_the_stack_a_pull_request_belongs_to_with_each_open_layers_head() {
    let mut routes = stack(&[(6, BASE_OID, "merged"), (7, HEAD_OID, "open")]);
    routes.retain(|(line, _)| line != "GET /repos/owner/repo/pulls/6");
    let server = FakeGitCafe::new(routes);
    let stack = provider(&server)
        .get_change_request_stack(&target(), 7)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stack.number, 3);
    let layers: Vec<_> = stack
        .layers
        .iter()
        .map(|layer| (layer.number, layer.head_sha.as_deref()))
        .collect();
    assert_eq!(layers, [(6, None), (7, Some(HEAD_OID))]);
}

#[tokio::test]
async fn resolves_a_thread_through_its_root_at_the_roots_version() {
    let resolve = "POST /repos/owner/repo/pulls/7/comments/root/resolve";
    let server = FakeGitCafe::new(vec![
        fixed(
            "GET /repos/owner/repo/pulls/7/comments",
            page(json!([root()])),
        ),
        fixed(
            resolve,
            json!({ "id": "root", "threadId": "root", "version": 3 }),
        ),
    ]);
    provider(&server)
        .set_thread_resolution(&target(), 7, "root", true)
        .await
        .unwrap();
    assert_eq!(server.writes(), [resolve]);
    assert_eq!(*server.last().body(), json!({ "expectedVersion": 2 }));
}

#[tokio::test]
async fn keeps_the_timeline_when_gitcafe_no_longer_has_the_heads_commits() {
    let comment = with(
        root(),
        json!({ "id": "c1", "threadId": "c1", "body": "Looks good", "path": null }),
    );
    let server = FakeGitCafe::new(vec![
        fixed(
            PULL,
            with(pull(), json!({ "state": "closed", "closedAt": TIMESTAMP })),
        ),
        fixed(
            "GET /repos/owner/repo/pulls/7/comments",
            page(json!([comment])),
        ),
        fixed("GET /repos/owner/repo/pulls/7/reviews", page(json!([]))),
    ]);
    let activity = provider(&server)
        .get_change_request_activity(&target(), 7)
        .await
        .unwrap();
    let bodies: Vec<&str> = activity
        .comments
        .iter()
        .map(|entry| entry.body.as_str())
        .collect();
    assert_eq!(bodies, ["Looks good"]);
}

#[tokio::test]
async fn submits_a_review_against_the_pull_requests_current_head() {
    let reviews = "POST /repos/owner/repo/pulls/7/reviews";
    let server = FakeGitCafe::new(vec![
        fixed(PULL, pull()),
        fixed(reviews, json!({ "id": "review-1" })),
    ]);
    let provider = provider(&server);
    let review = SubmitReviewInput {
        repository: target(),
        number: 7,
        verdict: PullRequestReviewVerdict::RequestChanges,
        body: "Please fix".to_string(),
        comments: Vec::new(),
        expected_head_sha: None,
    };
    provider.submit_review(&review).await.unwrap();
    assert_eq!(server.writes(), [reviews]);
    let sent = server.last();
    assert_includes(
        sent.body(),
        json!({
            "verdict": "request_changes",
            "body": "Please fix",
            "commitOid": HEAD_OID,
        }),
    );
    assert_request_id(sent.body());

    // GitCafe rejects a null body; an empty review leaves it out.
    provider
        .submit_review(&SubmitReviewInput {
            verdict: PullRequestReviewVerdict::Approve,
            body: String::new(),
            ..review
        })
        .await
        .unwrap();
    let sent = server.last();
    assert_eq!(sent.body().get("body"), None);
    assert_request_id(sent.body());
}

fn action(action: PullRequestAction) -> RunActionInput {
    RunActionInput {
        repository: target(),
        number: 7,
        action,
        stack_number: None,
        expected_stack_heads: None,
        expected_head_sha: None,
        merge_method: None,
    }
}

#[tokio::test]
async fn merges_synchronously_and_reads_the_outcome() {
    for (state, succeeds) in [("completed", true), ("failed", false)] {
        let server = FakeGitCafe::new(vec![
            fixed(PULL, pull()),
            fixed(
                MERGE,
                json!({ "id": "merge-1", "state": state, "reason": "Blocked" }),
            ),
        ]);
        let result = provider(&server)
            .run_action(&RunActionInput {
                merge_method: Some(PullRequestMergeMethod::Squash),
                expected_head_sha: Some(BASE_OID.to_string()),
                ..action(PullRequestAction::Merge)
            })
            .await;
        assert_eq!(result.is_ok(), succeeds, "{state}");
        assert_eq!(server.writes(), [MERGE]);
        let sent = server.last();
        assert_includes(
            sent.body(),
            json!({ "headOid": BASE_OID, "strategy": "squash", "expectedVersion": 4 }),
        );
        assert_request_id(sent.body());
    }
}

#[tokio::test]
async fn reads_a_github_mirrored_checks_log_and_reruns_only_gitcafe_actions_runs() {
    let rerun = "POST /repos/owner/repo/actions/runs/actwfrun_abc/rerun";
    let server = FakeGitCafe::new(vec![
        fixed(
            "GET /repos/owner/repo/ci/github/checks/555/log",
            json!({ "content": "install\ntest\nFAIL a.test.ts\n", "truncated": true }),
        ),
        fixed(rerun, json!({})),
        refused("GET /repos/owner/repo/ci/github/checks/401/log", 401, "{}"),
    ]);
    let check = |name: &str, url: &str| ProviderCheckReference {
        name: name.to_string(),
        url: Some(url.to_string()),
        native_id: None,
    };
    let mirrored = check("Test", "https://github.com/owner/repo/runs/555");
    let missing = check("Gone", "https://github.com/owner/repo/runs/404");
    let signed_out = check("Lint", "https://github.com/owner/repo/runs/401");
    let native = check(
        "Build",
        "https://git.cafe/owner/repo/actions/runs/actwfrun_abc",
    );
    let provider = provider(&server);
    let logs = provider
        .get_check_logs(&target(), &[mirrored.clone(), missing], 1)
        .await
        .unwrap();
    assert_eq!(logs[0].log.as_deref(), Some("FAIL a.test.ts"));
    assert!(logs[0].truncated);
    assert_eq!(logs[0].detail, None);
    assert!(logs[1].detail.is_some());
    let refused = provider
        .get_check_logs(&target(), &[signed_out], 1)
        .await
        .unwrap_err();
    assert_eq!(refused.reason, "unauthenticated");
    let reruns = provider
        .rerun_checks(&target(), &[mirrored, native])
        .await
        .unwrap();
    let reruns: Vec<_> = reruns
        .iter()
        .map(|check| (check.name.as_str(), check.rerun))
        .collect();
    assert_eq!(reruns, [("Test", false), ("Build", true)]);
    assert_eq!(server.writes(), [rerun]);
}

#[tokio::test]
async fn lands_a_stack_through_a_layer_only_while_its_heads_are_the_ones_the_reader_saw() {
    let land = "POST /repos/owner/repo/pulls/stacks/3/land-through";
    let mut routes = stack(&[(6, BASE_OID, "open"), (7, HEAD_OID, "open")]);
    routes.push(fixed(
        land,
        json!({
            "id": "land-1",
            "state": "completed",
            "landedCount": 2,
            "stepCount": 2,
            "stopReason": null,
            "error": null,
            "steps": [],
        }),
    ));
    let server = FakeGitCafe::new(routes);
    let provider = provider(&server);
    let head = |number: i64, head_sha: &str| PullRequestStackHead {
        number,
        head_sha: head_sha.to_string(),
    };
    let stale = provider
        .run_action(&RunActionInput {
            stack_number: Some(3),
            expected_stack_heads: Some(vec![head(6, BASE_OID), head(7, BASE_OID)]),
            ..action(PullRequestAction::Merge)
        })
        .await;
    assert!(stale.is_err());
    assert!(server.writes().is_empty());

    provider
        .run_action(&RunActionInput {
            stack_number: Some(3),
            expected_stack_heads: Some(vec![head(6, BASE_OID), head(7, HEAD_OID)]),
            merge_method: Some(PullRequestMergeMethod::Merge),
            ..action(PullRequestAction::Merge)
        })
        .await
        .unwrap();
    assert_eq!(server.writes(), [land]);
    let sent = server.last();
    assert_includes(
        sent.body(),
        json!({
            "expectedRevision": 5,
            "throughPullRequestNumber": 7,
            "strategy": "merge",
        }),
    );
    assert_request_id(sent.body());
}

fn listing(involvement: PullRequestInvolvement) -> ListChangeRequestsInput {
    ListChangeRequestsInput {
        repository: target(),
        state: "open".to_string(),
        involvement: Some(involvement),
        viewer: "alice".to_string(),
        limit: 10,
        query: None,
        cursor: None,
        filters: None,
    }
}

fn numbers(page: &ProviderChangeRequestPage) -> Vec<i64> {
    page.items.iter().map(|item| item.number).collect()
}

fn asks_alice(page: &ProviderChangeRequestPage) -> bool {
    page.items[0]
        .review_request_logins
        .iter()
        .any(|login| login == "alice")
}

#[tokio::test]
async fn filters_pull_requests_by_the_viewers_actor_on_gitcafe() {
    for (involvement, key) in [
        (PullRequestInvolvement::Authored, "authors"),
        (PullRequestInvolvement::Reviewing, "reviewers"),
    ] {
        let server = FakeGitCafe::new(vec![
            fixed(
                "GET /auth/principal",
                json!({ "actorId": "act_one", "handle": "Alice" }),
            ),
            fixed(PULLS, page(json!([pull()]))),
        ]);
        let page = provider(&server)
            .list_change_requests(&listing(involvement))
            .await
            .unwrap();
        assert_eq!(server.last().query(key), Some("[\"act_one\"]"));
        assert_eq!(
            asks_alice(&page),
            involvement == PullRequestInvolvement::Reviewing
        );
    }
}

#[tokio::test]
async fn narrows_a_listing_by_label_ids_draft_state_and_the_authors_actor() {
    let server = FakeGitCafe::new(vec![
        fixed(LABELS, page(json!(labels()))),
        fixed(
            "GET /users/bob",
            json!({ "actorId": "act_bob", "handle": "bob" }),
        ),
        fixed(PULLS, page(json!([pull()]))),
    ]);
    let names =
        |names: &[&str]| -> Vec<String> { names.iter().map(|name| name.to_string()).collect() };
    provider(&server)
        .list_change_requests(&ListChangeRequestsInput {
            filters: Some(PullRequestListFilters {
                draft: Some("hide".to_string()),
                labels: Some(vec![names(&["missing"]), names(&["Bug", "docs"])]),
                excluded_labels: Some(names(&["docs", "missing"])),
                author: Some("bob".to_string()),
                ..Default::default()
            }),
            ..listing(PullRequestInvolvement::All)
        })
        .await
        .unwrap();
    let sent = server.last();
    assert_eq!(sent.path, "/repos/owner/repo/pulls");
    assert_eq!(sent.query("labels"), Some("[\"label_bug\",\"label_docs\"]"));
    assert_eq!(sent.query("labelNots"), Some("[\"label_docs\"]"));
    assert_eq!(sent.query("stateNots"), Some("[\"draft\"]"));
    assert_eq!(sent.query("authors"), Some("[\"act_bob\"]"));
}

#[tokio::test]
async fn finds_a_github_synced_authors_actor_on_their_pull_requests_to_narrow_by_it() {
    let synced = with(
        pull(),
        json!({
            "number": 8,
            "author": {
                "kind": "github",
                "actorId": "act_synced",
                "login": "Synced",
                "avatarUrl": null,
            },
        }),
    );
    let server = FakeGitCafe::new(vec![route(PULLS, move |request| {
        let narrowed = request.query("authors") == Some("[\"act_synced\"]");
        if narrowed || request.query("after").is_some() {
            page(json!([synced]))
        } else {
            json!({ "items": [pull()], "next": "o1" })
        }
    })]);
    let provider = provider(&server);
    let by = |author: &str| ListChangeRequestsInput {
        filters: Some(PullRequestListFilters {
            author: Some(author.to_string()),
            ..Default::default()
        }),
        ..listing(PullRequestInvolvement::All)
    };
    let page = provider.list_change_requests(&by("synced")).await.unwrap();
    assert_eq!(numbers(&page), [8]);
    assert_eq!(server.last().query("authors"), Some("[\"act_synced\"]"));
    // Once seen, the actor is narrowed by straight away.
    let sent_before = server.sent().len();
    provider.list_change_requests(&by("synced")).await.unwrap();
    let sent = server.sent();
    let authors: Vec<_> = sent[sent_before..]
        .iter()
        .map(|request| request.query("authors"))
        .collect();
    assert_eq!(authors, [None, Some("[\"act_synced\"]")]);
    // An author on none of the pages it reads gets nothing rather than unnarrowed rows a
    // continuation would count against a different listing.
    let missing = provider.list_change_requests(&by("nobody")).await.unwrap();
    assert_eq!(
        missing,
        ProviderChangeRequestPage {
            items: Vec::new(),
            truncated: false,
            cursor_advance: None,
            resume_after: None,
            continues: false,
        }
    );
}

#[tokio::test]
async fn carries_a_listing_on_after_the_last_row_delivered_when_rows_above_it_close() {
    let rows: Vec<Value> = (1..=5)
        .map(|number| {
            let created = format!("2026-09-12T12:00:0{}Z", 9 - number);
            with(pull(), json!({ "number": number, "createdAt": created }))
        })
        .collect();
    let pulls = Arc::new(Mutex::new(rows));
    let served = Arc::clone(&pulls);
    let server = FakeGitCafe::new(vec![route(PULLS, move |request| {
        let pulls = served.lock().unwrap();
        let offset: usize = request
            .query("after")
            .map_or(0, |after| after[1..].parse().unwrap());
        let limit: usize = request.query("limit").unwrap().parse().unwrap();
        let end = offset + limit;
        let items = &pulls[offset.min(pulls.len())..end.min(pulls.len())];
        let next = (end < pulls.len()).then(|| format!("o{end}"));
        json!({ "items": items, "next": next })
    })]);
    let provider = provider(&server);
    let input = ListChangeRequestsInput {
        limit: 2,
        ..listing(PullRequestInvolvement::All)
    };
    let first = provider.list_change_requests(&input).await.unwrap();
    assert_eq!(numbers(&first), [1, 2]);
    pulls.lock().unwrap().remove(0);
    assert!(first.resume_after.is_some());
    let next = provider
        .list_change_requests(&ListChangeRequestsInput {
            cursor: Some(ProviderListCursor {
                updated_before: TIMESTAMP.to_string(),
                delivered: 2,
                seen_at: None,
                resume_after: first.resume_after,
            }),
            ..input
        })
        .await
        .unwrap();
    assert_eq!(numbers(&next), [3, 4]);
    assert!(next.truncated);
    assert!(next.continues);
}

#[tokio::test]
async fn lists_nothing_for_a_viewer_the_token_does_not_belong_to() {
    let server = FakeGitCafe::new(vec![fixed(
        "GET /auth/principal",
        json!({ "actorId": "act_two", "handle": "bob" }),
    )]);
    let page = provider(&server)
        .list_change_requests(&listing(PullRequestInvolvement::Authored))
        .await
        .unwrap();
    assert!(page.items.is_empty());
    assert_eq!(server.lines(), ["GET /auth/principal"]);
}

#[tokio::test]
async fn lists_unnarrowed_when_gitcafe_cant_say_who_the_viewer_is() {
    for (involvement, key) in [
        (PullRequestInvolvement::Authored, "authors"),
        (PullRequestInvolvement::Reviewing, "reviewers"),
    ] {
        let server = FakeGitCafe::new(vec![fixed(PULLS, page(json!([pull()])))]);
        let page = provider(&server)
            .list_change_requests(&listing(involvement))
            .await
            .unwrap();
        let sent = server.sent();
        let listed = sent
            .iter()
            .find(|request| request.path == "/repos/owner/repo/pulls")
            .unwrap();
        assert_eq!(listed.query(key), None);
        assert!(!asks_alice(&page));
    }
}

fn bug_label() -> PullRequestLabel {
    PullRequestLabel {
        name: "bug".to_string(),
        color: Some("#d73a4a".to_string()),
        description: None,
    }
}

fn commit_checks() -> String {
    format!("GET /repos/owner/repo/commits/{HEAD_OID}/checks")
}

#[tokio::test]
async fn reads_line_counts_open_merge_strategies_reviewers_and_labels() {
    let change_page = AtomicUsize::new(0);
    let server = FakeGitCafe::new(vec![
        fixed(PULL, pull()),
        fixed(
            REVIEWERS,
            page(json!([{ "id": "act_one", "actor": actor() }])),
        ),
        fixed(PULL_LABELS, page(json!([labels()[0]]))),
        fixed(
            STATUS,
            json!({
                "merge": {
                    "conflicts": "none",
                    "fastForward": true,
                    "strategies": ["merge", "squash", "rebase"],
                    "blockers": [{ "blockedStrategies": ["squash"] }, {}],
                },
                "checks": { "pending": 0, "failing": 0, "total": 0 },
            }),
        ),
        route(&commit_checks(), |request| {
            let later = request.query("after").is_some();
            json!({
                "items": [{
                    "name": if later { "late" } else { "early" },
                    "status": "completed",
                    "conclusion": if later { "failure" } else { "success" },
                    "summary": null,
                    "detailsUrl": null,
                }],
                "next": (!later).then_some("checks-1"),
            })
        }),
        route(CHANGES, move |_| {
            let fields = if change_page.fetch_add(1, Ordering::SeqCst) == 0 {
                json!({ "items": [{ "path": "f0.ts" }, { "path": "f1.ts" }], "next": "cursor-1" })
            } else {
                page(json!([{ "path": "f2.ts" }]))
            };
            with(snapshot(), fields)
        }),
        route(DIFF_FILES, |request| {
            let paths = request.body()["paths"].as_array().unwrap();
            let items: Vec<Value> = paths
                .iter()
                .map(|path| json!({ "path": path, "additions": 2, "deletions": 1 }))
                .collect();
            with(snapshot(), json!({ "items": items }))
        }),
    ]);
    let detail = provider(&server)
        .get_change_request(&target(), 7)
        .await
        .unwrap();
    assert_eq!(
        (detail.additions, detail.deletions, detail.changed_files),
        (6, 3, 3)
    );
    assert_eq!(detail.mergeability, "mergeable");
    let sent = server.sent();
    let second = sent
        .iter()
        .filter(|request| request.path.ends_with("/changes"))
        .nth(1)
        .unwrap();
    assert_eq!(second.query("after"), Some("cursor-1"));
    assert_eq!(
        detail.merge_capabilities,
        PullRequestMergeCapabilities {
            merge: true,
            squash: false,
            rebase: true,
            fast_forward: None,
            merge_trains_enabled: None,
        }
    );
    let checks: Vec<&str> = detail
        .checks
        .iter()
        .map(|check| check.name.as_str())
        .collect();
    assert_eq!(checks, ["late", "early"]);
    let reviewers: Vec<&str> = detail
        .reviewers
        .iter()
        .map(|reviewer| reviewer.login.as_str())
        .collect();
    assert_eq!(reviewers, ["alice"]);
    assert_eq!(detail.review_request_logins, ["alice"]);
    assert_eq!(detail.labels, [bug_label()]);
}

#[tokio::test]
async fn reads_the_checks_state_from_each_checks_newest_run() {
    let run = |id: &str, conclusion: &str| {
        json!({
            "id": id,
            "name": "Check",
            "status": "completed",
            "conclusion": conclusion,
            "summary": null,
            "detailsUrl": null,
        })
    };
    let items = json!([
        run("120859457782", "success"),
        run("120857059247", "failure")
    ]);
    let server_with = |checks: (String, Route)| {
        FakeGitCafe::new(vec![
            fixed(PULL, pull()),
            fixed(REVIEWERS, page(json!([]))),
            fixed(PULL_LABELS, page(json!([]))),
            fixed(
                STATUS,
                json!({
                    "merge": { "conflicts": "none", "fastForward": null, "strategies": [] },
                    // GitCafe counts the cancelled run's failure beside the re-run that passed.
                    "checks": { "pending": 0, "failing": 1, "total": 2 },
                }),
            ),
            checks,
            fixed(CHANGES, with(snapshot(), page(json!([])))),
        ])
    };
    let whole = server_with(fixed(&commit_checks(), page(items.clone())));
    let detail = provider(&whole)
        .get_change_request(&target(), 7)
        .await
        .unwrap();
    let checks: Vec<_> = detail
        .checks
        .iter()
        .map(|check| (check.name.as_str(), check.status.as_str()))
        .collect();
    assert_eq!(checks, [("Check", "success")]);
    assert_eq!(detail.checks_state.as_deref(), Some("passing"));

    // A listing cut off at the page limit may hide a failure, so GitCafe's counts decide.
    let cut = server_with(route(&commit_checks(), move |request| {
        let after: u64 = request
            .query("after")
            .map_or(0, |after| after.parse().unwrap());
        json!({ "items": items, "next": (after + 1).to_string() })
    }));
    let truncated = provider(&cut)
        .get_change_request(&target(), 7)
        .await
        .unwrap();
    assert_eq!(truncated.checks_state.as_deref(), Some("failing"));
}

/// A pull with no head, so only its status, reviewers and labels are read.
fn detail_server(overrides: Value, reasons: &[&str], routes: Vec<(String, Route)>) -> FakeGitCafe {
    let headless = with(pull(), json!({ "headOid": null }));
    let mut all = vec![
        fixed(PULL, with(headless, overrides)),
        fixed(REVIEWERS, page(json!([]))),
        fixed(PULL_LABELS, page(json!([]))),
        fixed(
            STATUS,
            json!({
                "merge": {
                    "conflicts": "none",
                    "fastForward": null,
                    "strategies": ["squash"],
                    "reasons": reasons,
                },
                "checks": { "pending": 0, "failing": 0, "total": 0 },
            }),
        ),
    ];
    all.extend(routes);
    FakeGitCafe::new(all)
}

fn unknown_status() -> (String, Route) {
    fixed(
        STATUS,
        json!({
            "merge": { "conflicts": "unknown", "fastForward": null, "strategies": [] },
            "checks": { "pending": 0, "failing": 0, "total": 0 },
        }),
    )
}

#[tokio::test]
async fn still_reads_a_pull_request_whose_reviewers_the_token_may_not_see() {
    let forbidden = json!({ "type": "https://cafe.sh/errors/forbidden" }).to_string();
    let server = detail_server(
        json!({}),
        &[],
        vec![
            refused(REVIEWERS, 403, &forbidden),
            fixed(PULL_LABELS, page(json!([labels()[0]]))),
            unknown_status(),
        ],
    );
    let detail = provider(&server)
        .get_change_request(&target(), 7)
        .await
        .unwrap();
    assert!(detail.reviewers.is_empty());
    assert_eq!(detail.labels, [bug_label()]);
}

#[tokio::test]
async fn fails_the_detail_rather_than_hide_reviewers_gitcafe_could_not_serve() {
    let server = detail_server(
        json!({}),
        &[],
        vec![refused(REVIEWERS, 503, ""), unknown_status()],
    );
    let result = provider(&server).get_change_request(&target(), 7).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn shows_a_merge_gitcafe_accepted_as_armed_until_it_lands() {
    let server = detail_server(json!({}), &["provider-merge-pending"], Vec::new());
    let detail = provider(&server)
        .get_change_request(&target(), 7)
        .await
        .unwrap();
    assert_eq!(detail.auto_merge_enabled, Some(true));
    let actions = &detail.viewer_permissions.actions;
    assert!(!actions.iter().any(|action| action == "merge"));
}

#[tokio::test]
async fn reads_a_pull_request_github_merged_as_merged_before_the_sync_reports_it() {
    let merged_at = "2026-09-12T13:00:00Z";
    let merge_commit_oid = "3b2f958603a51d8c42c4ede02eee7b8cb310b2d9";
    let server = detail_server(
        json!({
            "providerMerge": { "mergedAt": merged_at, "mergeCommitOid": merge_commit_oid },
        }),
        &[],
        Vec::new(),
    );
    let provider = provider(&server);
    let detail = provider.get_change_request(&target(), 7).await.unwrap();
    assert_eq!(detail.state, "merged");
    assert_eq!(detail.merged_at.as_deref(), Some(merged_at));
    let preview = provider
        .get_change_request_preview(&target(), 7)
        .await
        .unwrap();
    assert_eq!(preview.state, "merged");
    assert_eq!(detail.merge_commit_sha.as_deref(), Some(merge_commit_oid));
}

#[tokio::test]
async fn leaves_the_author_only_a_comment_on_their_own_pull_request() {
    let synced = json!({
        "kind": "github",
        "actorId": "act_github",
        "login": "alice",
        "avatarUrl": null,
        "linkedProfile": { "handle": "alice", "actorId": "act_one" },
    });
    for author in [actor(), synced] {
        let server = detail_server(
            json!({ "author": author, "viewerActorId": "act_one" }),
            &[],
            Vec::new(),
        );
        let detail = provider(&server)
            .get_change_request(&target(), 7)
            .await
            .unwrap();
        assert_eq!(detail.viewer_permissions.verdicts, ["comment"], "{author}");
    }
}

#[tokio::test]
async fn requests_and_withdraws_reviewers_by_rewriting_the_whole_list() {
    let bob = with(actor(), json!({ "actorId": "act_two", "handle": "bob" }));
    let bot = with(
        actor(),
        json!({ "actorId": "act_bot", "handle": "lint", "bot": true }),
    );
    let requested = Arc::new(Mutex::new(json!([{ "id": "act_two", "actor": bob }])));
    let served = Arc::clone(&requested);
    let server = FakeGitCafe::new(vec![
        fixed(PULL, pull()),
        fixed(
            CANDIDATES,
            page(json!([
                { "id": "act_one", "actor": actor() },
                { "id": "act_two", "actor": bob },
                { "id": "act_bot", "actor": bot },
            ])),
        ),
        route(REVIEWERS, move |_| page(served.lock().unwrap().clone())),
        fixed(
            "PUT /repos/owner/repo/pulls/7/reviewers",
            json!({ "version": 5, "items": [] }),
        ),
    ]);
    let provider = provider(&server);
    let list = provider
        .list_reviewer_candidates(&target(), 7)
        .await
        .unwrap();
    // The author, alice, cannot review her own pull request.
    let candidates: Vec<_> = list
        .candidates
        .iter()
        .map(|candidate| {
            (
                candidate.id.as_str(),
                candidate.login.as_str(),
                candidate.is_requested,
                candidate.is_bot.unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        candidates,
        [
            ("act_two", "bob", true, false),
            ("act_bot", "lint", false, true),
        ]
    );

    let set = async |id: &str, on: bool| {
        provider
            .set_reviewer_request(&target(), 7, &[id.to_string()], on)
            .await
            .unwrap();
    };
    set("act_bot", true).await;
    assert_eq!(
        *server.last().body(),
        json!({ "expectedVersion": 4, "actorIds": ["act_two", "act_bot"] })
    );
    set("act_two", false).await;
    assert_eq!(
        *server.last().body(),
        json!({ "expectedVersion": 4, "actorIds": [] })
    );

    *requested.lock().unwrap() = json!([]);
    set("act_two", false).await;
    assert_eq!(server.writes().len(), 2);
}

#[tokio::test]
async fn names_the_missing_scopes_when_the_token_may_not_request_reviewers() {
    let server = FakeGitCafe::new(vec![
        fixed(PULL, pull()),
        refused(CANDIDATES, 403, ""),
        fixed(REVIEWERS, page(json!([]))),
    ]);
    let error = provider(&server)
        .list_reviewer_candidates(&target(), 7)
        .await
        .unwrap_err();
    assert!(error.detail.contains("pr:reviewers:write"));
}

#[tokio::test]
async fn applies_and_removes_labels_by_name_through_their_ids() {
    let server = FakeGitCafe::new(vec![
        fixed(PULL, pull()),
        fixed(LABELS, page(json!(labels()))),
        fixed(PULL_LABELS, page(json!([labels()[0]]))),
        fixed(
            "PUT /repos/owner/repo/pulls/7/labels",
            json!({ "version": 5, "items": [] }),
        ),
    ]);
    let provider = provider(&server);
    let list = provider.list_label_candidates(&target(), 7).await.unwrap();
    let candidates: Vec<_> = list
        .candidates
        .iter()
        .map(|label| (label.name.as_str(), label.is_applied))
        .collect();
    assert_eq!(candidates, [("bug", true), ("docs", false)]);

    let set = async |name: &str, applied: bool| {
        provider
            .set_labels(&target(), 7, &[name.to_string()], applied)
            .await
    };
    set("docs", true).await.unwrap();
    assert_eq!(
        *server.last().body(),
        json!({ "expectedVersion": 4, "labelIds": ["label_bug", "label_docs"] })
    );
    set("bug", false).await.unwrap();
    assert_eq!(
        *server.last().body(),
        json!({ "expectedVersion": 4, "labelIds": [] })
    );
    assert!(set("nope", true).await.is_err());
    assert_eq!(server.writes().len(), 2);
}

struct Compared {
    comparison_base_oid: &'static str,
    target_branch: &'static str,
    observed_base_oid: &'static str,
    pull_reads: i64,
    listing_cut: bool,
    hunks_down: bool,
}

impl Compared {
    fn snapshot(&self) -> Value {
        json!({
            "version": 4,
            "headOid": HEAD_OID,
            "comparisonBaseOid": self.comparison_base_oid,
        })
    }

    fn changes(&self, request: &SentRequest) -> Value {
        let fields = if !self.listing_cut {
            page(json!([{ "path": "a.ts" }, { "path": "b.ts" }]))
        } else if request.query("after").is_some() {
            json!({ "items": [], "next": "more" })
        } else {
            json!({ "items": [{ "path": "a.ts" }], "next": "more" })
        };
        with(self.snapshot(), fields)
    }

    fn hunks(&self, request: &SentRequest) -> Reply {
        if self.hunks_down {
            return Reply::Raw {
                status: 409,
                location: None,
                text: json!({ "type": "https://cafe.sh/errors/conflict" }).to_string(),
            };
        }
        let additions = if self.comparison_base_oid == BASE_OID {
            3
        } else {
            1
        };
        let paths = request.body()["paths"].as_array().unwrap();
        let items: Vec<Value> = paths
            .iter()
            .map(|path| json!({ "path": path, "additions": additions, "deletions": 1 }))
            .collect();
        Reply::Json(with(self.snapshot(), json!({ "items": items })))
    }
}

#[tokio::test]
async fn recounts_summary_lines_only_when_the_compared_commits_move() {
    let landed_base = "fedcba9876543210fedcba9876543210fedcba98";
    let main_tip = "0123012301230123012301230123012301230123";
    let state = Arc::new(Mutex::new(Compared {
        comparison_base_oid: BASE_OID,
        target_branch: "main",
        observed_base_oid: BASE_OID,
        pull_reads: 0,
        listing_cut: true,
        hunks_down: false,
    }));
    let (pulls, changes, hunks) = (Arc::clone(&state), Arc::clone(&state), Arc::clone(&state));
    let hunks: Route = Box::new(move |request| hunks.lock().unwrap().hunks(request));
    let server = FakeGitCafe::new(vec![
        // A comment moves the version without moving the compared commits.
        route(PULL, move |_| {
            let mut state = pulls.lock().unwrap();
            state.pull_reads += 1;
            with(
                pull(),
                json!({
                    "targetBranch": state.target_branch,
                    "observedBaseOid": state.observed_base_oid,
                    "version": 3 + state.pull_reads,
                }),
            )
        }),
        route(CHANGES, move |request| {
            changes.lock().unwrap().changes(request)
        }),
        (DIFF_FILES.to_string(), hunks),
    ]);
    let reads = || {
        let count = |suffix: &str| {
            server
                .sent()
                .iter()
                .filter(|request| request.path.ends_with(suffix))
                .count()
        };
        (count("/changes"), count("/diff-files"))
    };
    let provider = provider(&server);
    let summarize = async || {
        let summary = provider
            .get_change_request_summary(&target(), 7)
            .await
            .unwrap();
        (summary.additions, summary.deletions, summary.changed_files)
    };
    // A listing that stops before its last page holds nothing for its commits.
    summarize().await;
    {
        let mut state = state.lock().unwrap();
        state.listing_cut = false;
        state.hunks_down = true;
    }
    // Unread hunks leave the lines unknown, and are read again next time.
    assert_eq!(summarize().await.0, None);
    state.lock().unwrap().hunks_down = false;
    let counted = (Some(6), Some(2), Some(2));
    assert_eq!(summarize().await, counted);
    assert_eq!(summarize().await, counted);
    // Neither the head nor the target tip moved, so the file list is not read again.
    assert_eq!(reads(), (4, 3));
    // The target branch advancing keeps the merge base, so only the file list is read.
    state.lock().unwrap().observed_base_oid = main_tip;
    assert_eq!(summarize().await, counted);
    assert_eq!(reads(), (5, 3));
    // A landed parent layer retargets the pull and moves the comparison base under the same head.
    {
        let mut state = state.lock().unwrap();
        state.comparison_base_oid = landed_base;
        state.target_branch = "trunk";
    }
    assert_eq!(summarize().await, (Some(2), Some(2), Some(2)));
    assert_eq!(reads(), (6, 4));
}

#[tokio::test]
async fn fences_a_native_merge_on_the_target_branchs_current_commit() {
    let branch_oid = "fedcba9876543210fedcba9876543210fedcba98";
    let native = json!({ "mergeRoute": "native", "observedBaseOid": null });
    let server = FakeGitCafe::new(vec![
        fixed(PULL, with(pull(), native)),
        fixed("GET /repos/owner/repo/commit", json!({ "oid": branch_oid })),
        fixed(MERGE, json!({ "id": "merge-1", "state": "completed" })),
    ]);
    provider(&server)
        .run_action(&action(PullRequestAction::Merge))
        .await
        .unwrap();
    let sent = server.sent();
    let branch_read = sent
        .iter()
        .find(|request| request.path == "/repos/owner/repo/commit")
        .unwrap();
    assert_eq!(branch_read.query("ref"), Some("refs/heads/main"));
    assert_includes(
        server.last().body(),
        json!({ "baseOid": branch_oid, "headOid": HEAD_OID }),
    );
}

#[tokio::test]
async fn refuses_to_drop_a_reaction_whose_id_it_cannot_address() {
    let server = FakeGitCafe::new(vec![fixed(
        "GET /repos/owner/repo/pulls/7/reactions/",
        page(json!([{
            "subject": { "kind": "pull_request_comment", "id": "root" },
            "emoji": { "kind": "unicode", "value": "🚀" },
            "count": 1,
            "viewerReactionId": "../escape",
            "reactors": [actor()],
        }])),
    )]);
    let result = provider(&server)
        .set_reaction(
            &target(),
            7,
            Some("root"),
            PullRequestReactionContent::Rocket,
            false,
        )
        .await;
    assert_eq!(
        result.unwrap_err().detail,
        "GitCafe returned an unreadable reaction id."
    );
    assert!(server.writes().is_empty());
}
