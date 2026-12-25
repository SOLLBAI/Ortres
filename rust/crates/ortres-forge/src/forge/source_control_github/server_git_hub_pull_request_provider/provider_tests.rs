//! `GitHubPullRequestProvider.test.ts` and `GitHubPullRequestProvider.credential.test.ts`, against
//! the fake GitHub of the API's tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::thread_read::RunActionInput;
use super::*;
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiRateLimitError, GitHubApiResponseError, PinnedGitHubCredential,
};
use crate::server_git_hub_pull_request_api::test_support::{
    Answer, Call, Harness, context, harness, last_page, ok, rows, search_page, status, text,
};
use crate::server_pull_request_provider::ProviderChangeRequestActivity;

fn provider(
    respond: impl Fn(&Call) -> Answer + Send + Sync + 'static,
) -> (GitHubPullRequestProvider, Harness) {
    provider_with_clock(respond, Arc::new(|| 0))
}

/// The provider and the harness share one fake GitHub.
fn provider_with_clock(
    respond: impl Fn(&Call) -> Answer + Send + Sync + 'static,
    now: Clock,
) -> (GitHubPullRequestProvider, Harness) {
    let github = harness(respond);
    let provider = GitHubPullRequestProvider::make_with_clock(Arc::clone(&github.api), now);
    (provider, github)
}

fn repository() -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: "/w".to_string(),
        repository: "acme/web".to_string(),
        host: "github.com".to_string(),
    }
}

/// The `PullRequestCore` answer; `pull_request` and `of_repository` replace fields.
fn core(pull_request: Value, of_repository: Value) -> Value {
    let mut fields = json!({
        "number": 7,
        "title": "Pull request 7",
        "url": "https://github.com/acme/web/pull/7",
        "body": "",
        "isDraft": false,
        "mergeable": "MERGEABLE",
        "mergeStateStatus": "BLOCKED",
        "reviewDecision": null,
        "additions": 1,
        "deletions": 1,
        "changedFiles": 1,
        "mergedAt": null,
        "mergeCommit": null,
        "mergedBy": null,
        "closedAt": null,
    });
    let branches = json!({
        "isCrossRepository": true,
        "maintainerCanModify": true,
        "headRepositoryOwner": { "__typename": "Organization", "login": "acme" },
        "headRepository": null,
        "headRef": null,
        "author": null,
        "autoMergeRequest": null,
        "headRefName": "feat/page",
        "baseRefName": "main",
        "headRefOid": "abc123",
        "state": "OPEN",
        "createdAt": "2026-07-01T00:00:00Z",
        "updatedAt": "2026-07-02T00:00:00Z",
        "viewerCanUpdate": true,
        "viewerDidAuthor": false,
        "viewerCanUpdateBranch": true,
        "baseRef": { "compare": { "behindBy": 0 } },
        "reviewRequests": { "nodes": [] },
        "labels": { "nodes": [] },
        "commits": { "nodes": [] },
    });
    for part in [branches, pull_request] {
        if let (Some(fields), Value::Object(part)) = (fields.as_object_mut(), part) {
            fields.extend(part);
        }
    }
    let mut answer = json!({
        "mergeCommitAllowed": true,
        "squashMergeAllowed": true,
        "rebaseMergeAllowed": true,
        "autoMergeAllowed": true,
        "viewerPermission": "WRITE",
        "pullRequest": fields,
    });
    if let (Some(answer), Value::Object(part)) = (answer.as_object_mut(), of_repository) {
        answer.extend(part);
    }
    json!({ "data": { "repository": answer } })
}

fn check_run(name: &str, check_status: &str, conclusion: Option<&str>, url: Option<&str>) -> Value {
    json!({
        "__typename": "CheckRun",
        "name": name,
        "status": check_status,
        "conclusion": conclusion,
        "startedAt": null,
        "completedAt": null,
        "detailsUrl": url,
        "checkSuite": { "workflowRun": null },
    })
}

fn check_commits(nodes: Vec<Value>) -> Value {
    json!({ "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
        "nodes": nodes,
        "pageInfo": last_page(),
    } } } }] })
}

fn heads(numbers: &[u64]) -> Value {
    let nodes: Vec<Value> = numbers
        .iter()
        .map(|number| {
            json!({
                "number": number,
                "headRefOid": "abc123",
                "isCrossRepository": true,
                "headRepositoryOwner": {
                    "__typename": "User",
                    "login": if numbers.len() == 1 { "octocat" } else { "acme" },
                },
            })
        })
        .collect();
    json!({ "data": { "repository": { "pullRequests": {
        "pageInfo": last_page(), "nodes": nodes,
    } } } })
}

fn workflow_run(id: u64, name: &str, run_status: &str) -> Value {
    json!({
        "id": id,
        "name": name,
        "status": run_status,
        "html_url": format!("https://github.com/acme/web/actions/runs/{id}"),
    })
}

/// The detail read, the heads of its branch, the runs waiting on approval and the unfinished ones.
fn checks_github(
    detail: Value,
    heads: Value,
    waiting: Vec<Value>,
    unfinished: Vec<Value>,
) -> impl Fn(&Call) -> Answer + Send + Sync + 'static {
    move |call| {
        if call.operation_name == "PullRequestHeads" {
            ok(heads.clone())
        } else if call.is_graphql() {
            ok(detail.clone())
        } else if call.path.contains("status=action_required") {
            ok(json!({ "workflow_runs": waiting }))
        } else {
            ok(json!({ "workflow_runs": unfinished }))
        }
    }
}

fn checks_json(checks: &[PullRequestCheck]) -> Value {
    serde_json::to_value(checks).unwrap()
}

#[derive(Debug)]
enum Verified {
    Provider(PullRequestProviderError),
    Operation(&'static str),
}

impl From<PullRequestProviderError> for Verified {
    fn from(error: PullRequestProviderError) -> Self {
        Self::Provider(error)
    }
}

// GitHubPullRequestProvider.test.ts:34
#[tokio::test]
async fn maps_credential_verification_failures_without_relabeling_operation_failures() {
    let fails = Arc::new(AtomicBool::new(true));
    let failing = Arc::clone(&fails);
    let (provider, _github) = provider(move |_| {
        if failing.load(Ordering::SeqCst) {
            ok(json!({}))
        } else {
            ok(json!({ "id": 123, "login": "viewer" }))
        }
    });
    let operations = AtomicUsize::new(0);
    let verify = || {
        let context = context();
        let (provider, operations) = (&provider, &operations);
        async move {
            provider
                .with_verified_credential(&context, "/w", "github.com", None, |_, _| async {
                    operations.fetch_add(1, Ordering::SeqCst);
                    Err::<(), _>(Verified::Operation("operation-failed"))
                })
                .await
                .unwrap_err()
        }
    };
    let Verified::Provider(error) = verify().await else {
        panic!("expected the verification to fail");
    };
    assert_eq!(error.operation, "routeIdentity");
    assert_eq!(operations.load(Ordering::SeqCst), 0);
    fails.store(false, Ordering::SeqCst);
    assert!(matches!(
        verify().await,
        Verified::Operation("operation-failed")
    ));
    assert_eq!(operations.load(Ordering::SeqCst), 1);
}

// GitHubPullRequestProvider.test.ts:72
#[test]
fn classifies_a_github_response() {
    for (status, types, reason) in [
        (403, vec![], "forbidden"),
        (503, vec![], "failed"),
        (200, vec![Some("FORBIDDEN")], "forbidden"),
        (200, vec![Some("INTERNAL")], "failed"),
        (200, vec![Some("FORBIDDEN"), Some("NOT_FOUND")], "forbidden"),
        (200, vec![Some("FORBIDDEN"), Some("INTERNAL")], "failed"),
        (200, vec![Some("FORBIDDEN"), None], "failed"),
    ] {
        let error =
            GitHubPullRequestApiError::Api(GitHubApiError::Response(GitHubApiResponseError {
                host: "github.com".to_string(),
                operation: "detail".to_string(),
                status,
                github_errors: None,
                github_error_types: Some(
                    types.iter().map(|kind| kind.map(str::to_string)).collect(),
                ),
            }));
        assert_eq!(
            fail("getChangeRequest")(error).reason,
            reason,
            "{status} {types:?}"
        );
    }
}

fn viewer_access(
    can_write: bool,
    can_triage: bool,
    can_update: bool,
    did_author: bool,
) -> GitHubViewerAccess {
    GitHubViewerAccess {
        can_write,
        can_delete_branch: None,
        can_triage,
        can_update,
        did_author,
        can_update_branch: None,
        can_merge_now: None,
    }
}

// GitHubPullRequestProvider.test.ts:110
#[tokio::test]
async fn advertises_standalone_branch_deletion_for_source_repository_writers() {
    let (provider, github) = provider(|_| ok(json!({})));
    assert_eq!(capabilities().delete_branch, Some(true));
    assert!(
        capabilities()
            .actions
            .contains(&PullRequestAction::DeleteBranch)
    );
    // The fake holds no such pull request; that the branch read was asked for is the action.
    let _ = provider
        .run_action(
            &context(),
            &repository(),
            7,
            RunActionInput {
                action: PullRequestAction::DeleteBranch,
                stack_number: None,
                expected_stack_heads: None,
                expected_head_sha: None,
                remove_agent_credits_on_merge: None,
                merge_method: None,
                update_method: None,
            },
        )
        .await;
    assert_eq!(github.variables_of("PullRequestBranchToDelete").len(), 1);
    let access = GitHubViewerAccess {
        can_delete_branch: Some(true),
        ..viewer_access(false, false, false, false)
    };
    let actions = git_hub_viewer_permissions(&access, true).actions;
    assert!(actions.contains(&"delete-branch".to_string()));
    let writer = GitHubViewerAccess {
        can_delete_branch: Some(false),
        ..viewer_access(true, false, false, true)
    };
    let actions = git_hub_viewer_permissions(&writer, true).actions;
    assert!(!actions.contains(&"delete-branch".to_string()));
}

// GitHubPullRequestProvider.test.ts:154
#[test]
fn offers_everything_to_a_viewer_who_can_write_to_the_repository() {
    let access = GitHubViewerAccess {
        can_delete_branch: Some(true),
        ..viewer_access(true, true, true, false)
    };
    assert_eq!(
        serde_json::to_value(git_hub_viewer_permissions(&access, true)).unwrap(),
        json!({
            "actions": [
                "delete-branch",
                "merge",
                "enable-auto-merge",
                "disable-auto-merge",
                "revert",
                "approve-workflows",
                "ready",
                "draft",
                "close",
                "reopen",
            ],
            "comment": true,
            "resolve": true,
            "stackRebase": true,
            "verdicts": ["comment", "approve", "request-changes"],
            "requestReviewers": true,
            "labels": true,
        })
    );
}

// GitHubPullRequestProvider.test.ts:186
#[test]
fn leaves_a_passer_by_nothing_but_the_review() {
    let access = viewer_access(false, false, false, false);
    assert_eq!(
        serde_json::to_value(git_hub_viewer_permissions(&access, true)).unwrap(),
        json!({
            "actions": [],
            "comment": true,
            "resolve": false,
            "verdicts": ["comment", "approve", "request-changes"],
            "requestReviewers": false,
            "labels": false,
        })
    );
}

// GitHubPullRequestProvider.test.ts:205
#[test]
fn lets_a_triager_label_without_merging_or_asking_for_a_review() {
    let permissions = git_hub_viewer_permissions(&viewer_access(false, true, false, false), true);
    assert_eq!(permissions.labels, Some(true));
    assert!(!permissions.request_reviewers);
    assert!(permissions.actions.is_empty());
}

// GitHubPullRequestProvider.test.ts:218
#[test]
fn keeps_an_authors_own_pull_request_theirs_to_close() {
    let access = viewer_access(false, false, true, true);
    assert_eq!(
        serde_json::to_value(git_hub_viewer_permissions(&access, true)).unwrap(),
        json!({
            "actions": ["ready", "draft", "close", "reopen"],
            "comment": true,
            "resolve": true,
            "verdicts": ["comment"],
            "requestReviewers": false,
            "labels": false,
        })
    );
}

// GitHubPullRequestProvider.test.ts:237
#[tokio::test]
async fn uses_the_permissions_carried_by_the_core_read_without_a_second_request() {
    let (provider, github) = provider(|call| {
        let squash = call.header("authorization") != Some("Bearer restricted");
        ok(core(
            json!({ "headRepositoryOwner": null, "baseRef": null }),
            json!({ "viewerPermission": "READ", "squashMergeAllowed": squash }),
        ))
    });
    let detail = provider
        .get_change_request(&context(), &repository(), 7)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&detail.viewer_permissions).unwrap(),
        json!({
            "maintainerEdits": false,
            "actions": ["ready", "draft", "close", "reopen"],
            "comment": true,
            "resolve": false,
            "verdicts": ["comment", "approve", "request-changes"],
            "requestReviewers": false,
            "labels": false,
        })
    );
    assert_eq!(detail.workflow_approvals_required, None);
    assert!(checks_json(&detail.checks).as_array().unwrap().contains(&json!({
        "name": "Workflow approval status",
        "status": "action-required",
        "description": "GitHub could not determine whether workflows are awaiting approval.",
        "url": null,
        "placeholder": true,
    })));
    assert!(
        github
            .calls()
            .iter()
            .all(|call| { call.operation_name != "ViewerPermissions" })
    );
    for fingerprint in ["broad", "restricted", "broad"] {
        let pinned = GitHubRequestContext {
            pinned: Some(PinnedGitHubCredential {
                host: "github.com".to_string(),
                token: Redacted::make(fingerprint.to_string()),
                credential_fingerprint: fingerprint.to_string(),
                source: None,
            }),
            ..context()
        };
        let scoped = provider
            .get_change_request(&pinned, &repository(), 7)
            .await
            .unwrap();
        assert_eq!(
            scoped.merge_capabilities.squash,
            fingerprint != "restricted"
        );
    }
}

// GitHubPullRequestProvider.test.ts:338
#[tokio::test]
async fn keeps_fork_workflows_awaiting_approval_out_of_the_passing_state() {
    let detail = core(
        json!({
            "headRepositoryOwner": { "__typename": "User", "login": "octocat" },
            "commits": check_commits(vec![
                check_run(
                    "manual gate",
                    "COMPLETED",
                    Some("ACTION_REQUIRED"),
                    Some("https://example.com/manual-gate"),
                ),
                check_run("build", "COMPLETED", Some("SUCCESS"), None),
            ]),
        }),
        json!({}),
    );
    let waiting = vec![workflow_run(123, "contributor tests", "action_required")];
    let (provider, _github) = provider(checks_github(detail, heads(&[7]), waiting, Vec::new()));
    let detail = provider
        .get_change_request(&context(), &repository(), 7)
        .await
        .unwrap();
    let checks = provider
        .get_change_request_checks(&context(), &repository(), 7)
        .await
        .unwrap();
    assert_eq!(checks.state, detail.state);
    assert_eq!(checks.checks, detail.checks);
    assert_eq!(detail.workflow_approvals_required, Some(1));
    assert_eq!(
        checks_json(&detail.checks),
        json!([
            {
                "name": "manual gate",
                "status": "action-required",
                "description": null,
                "url": "https://example.com/manual-gate",
            },
            { "name": "build", "status": "success", "description": null, "url": null },
            {
                "name": "contributor tests",
                "status": "action-required",
                "description": "A maintainer must approve this workflow before it can run.",
                "url": "https://github.com/acme/web/actions/runs/123",
            },
        ])
    );
}

// GitHubPullRequestProvider.test.ts:484
#[tokio::test]
async fn adds_unstarted_same_repository_workflow_runs_as_pending_not_as_approvals() {
    let detail = core(
        json!({
            "isCrossRepository": false,
            "commits": check_commits(vec![
                check_run("CodeRabbit", "COMPLETED", Some("SKIPPED"), None),
                check_run(
                    "lint",
                    "IN_PROGRESS",
                    None,
                    Some("https://github.com/acme/web/actions/runs/201/job/1"),
                ),
            ]),
        }),
        json!({}),
    );
    // Run 201 is represented by its running job; run 202 is queued before any job exists.
    let unfinished = vec![
        workflow_run(201, "Lint", "in_progress"),
        workflow_run(202, "CI", "queued"),
    ];
    let (provider, github) = provider(checks_github(detail, heads(&[7]), Vec::new(), unfinished));
    let detail = provider
        .get_change_request(&context(), &repository(), 7)
        .await
        .unwrap();
    assert_eq!(detail.workflow_approvals_required, Some(0));
    assert_eq!(
        checks_json(&detail.checks),
        json!([
            { "name": "CodeRabbit", "status": "skipped", "description": null, "url": null },
            {
                "name": "lint",
                "status": "pending",
                "description": null,
                "url": "https://github.com/acme/web/actions/runs/201/job/1",
            },
            {
                "name": "CI",
                "status": "pending",
                "description": "This workflow run has not finished.",
                "url": "https://github.com/acme/web/actions/runs/202",
            },
        ])
    );
    // Same-repository pull requests must not probe fork workflow approvals.
    assert!(github.paths_to("status=action_required").is_empty());
}

// GitHubPullRequestProvider.test.ts:532
#[tokio::test]
async fn keeps_an_unsafe_workflow_approval_scope_visible_as_unknown() {
    let detail = core(json!({}), json!({}));
    let (provider, _github) = provider(checks_github(
        detail,
        heads(&[7, 8]),
        Vec::new(),
        Vec::new(),
    ));
    let detail = provider
        .get_change_request(&context(), &repository(), 7)
        .await
        .unwrap();
    assert_eq!(detail.workflow_approvals_required, None);
    assert_eq!(
        checks_json(&detail.checks),
        json!([{
            "name": "Workflow approval status",
            "status": "action-required",
            "description": "GitHub could not determine whether workflows are awaiting approval.",
            "url": null,
            "placeholder": true,
        }])
    );
}

fn light_access() -> Value {
    json!({ "data": { "repository": {
        "mergeCommitAllowed": true,
        "squashMergeAllowed": true,
        "rebaseMergeAllowed": true,
        "autoMergeAllowed": true,
        "viewerPermission": "WRITE",
        "pullRequest": {
            "viewerCanUpdate": true,
            "viewerDidAuthor": false,
            "headRepository": null,
        },
    } } })
}

async fn permissions_of(
    respond: impl Fn(&Call) -> Answer + Send + Sync + 'static,
) -> PullRequestViewerPermissions {
    let (provider, _github) = provider(respond);
    provider
        .get_viewer_permissions(&context(), &repository(), 7, None)
        .await
        .unwrap()
}

// GitHubPullRequestProvider.test.ts:606
#[tokio::test]
async fn answers_access_and_update_branch_from_the_one_detail_read() {
    let permissions = permissions_of(|call| {
        assert_eq!(call.operation_name, "PullRequestCore");
        ok(core(
            json!({ "baseRef": { "compare": { "behindBy": 3 } } }),
            json!({}),
        ))
    })
    .await;
    assert!(permissions.actions.contains(&"merge".to_string()));
    assert!(permissions.actions.contains(&"update-branch".to_string()));
    assert_eq!(
        permissions.update_methods,
        Some(vec!["merge".to_string(), "rebase".to_string()])
    );
}

// GitHubPullRequestProvider.test.ts:628
#[tokio::test]
async fn still_answers_from_the_light_access_read_when_the_detail_read_fails() {
    let permissions = permissions_of(|call| {
        if call.operation_name == "PullRequestCore" {
            ok(json!({ "data": null, "errors": [{ "message": "head changed" }] }))
        } else {
            ok(light_access())
        }
    })
    .await;
    assert!(permissions.actions.contains(&"merge".to_string()));
    assert!(!permissions.actions.contains(&"update-branch".to_string()));
}

// GitHubPullRequestProvider.test.ts:657
#[tokio::test]
async fn withholds_update_branch_where_github_could_not_compare_the_branch() {
    let permissions = permissions_of(|_| ok(core(json!({ "baseRef": null }), json!({})))).await;
    assert!(!permissions.actions.contains(&"update-branch".to_string()));
    assert_eq!(permissions.update_methods, None);
    assert!(permissions.actions.contains(&"merge".to_string()));
}

fn activity_commit(oid: &str, headline: &str, date: &str) -> Value {
    json!({ "commit": {
        "id": format!("node-{oid}"),
        "oid": oid,
        "messageHeadline": headline,
        "committedDate": date,
        "parents": { "totalCount": 1 },
        "authors": { "nodes": [] },
    } })
}

fn activity_page(commits: Vec<Value>, reviews: Vec<Value>) -> Value {
    json!({ "data": { "repository": { "pullRequest": {
        "author": null,
        "comments": { "nodes": [], "pageInfo": last_page() },
        "reviews": { "nodes": reviews, "pageInfo": last_page() },
        "commits": { "nodes": commits },
    } } } })
}

fn threads_page(reviews: Vec<Value>, dismissals: Vec<Value>, commits: Vec<Value>) -> Value {
    json!({ "data": {
        "viewer": { "login": "viewer" },
        "repository": { "pullRequest": {
            "reviewThreads": { "totalCount": 0, "pageInfo": last_page(), "nodes": [] },
            "viewerCanUpdate": true,
            "viewerDidAuthor": false,
            "author": null,
            "reactionGroups": [],
            "comments": { "nodes": [] },
            "reviews": { "nodes": reviews },
            "reviewRequests": { "nodes": [] },
            "latestReviews": { "nodes": [] },
            "reviewDismissals": { "pageInfo": last_page(), "nodes": dismissals },
            "commits": { "nodes": commits },
        } },
    } })
}

async fn activity_with_thread_commits(commits: Vec<Value>) -> ProviderChangeRequestActivity {
    let (provider, _github) = provider(move |call| match call.operation_name.as_str() {
        "PullRequestActivity" => ok(activity_page(
            vec![
                activity_commit(
                    "graphql-newest",
                    "Activity metadata",
                    "2026-07-06T00:00:00Z",
                ),
                activity_commit(
                    "view-oldest",
                    "gh pr view's oldest commit",
                    "2026-01-01T00:00:00Z",
                ),
            ],
            Vec::new(),
        )),
        "PullRequestCommitStats" => ok(json!({ "data": { "nodes": [{
            "__typename": "Commit",
            "oid": "graphql-newest",
            "additions": 18,
            "deletions": 7,
        }] } })),
        _ => ok(threads_page(Vec::new(), Vec::new(), commits.clone())),
    });
    provider
        .get_change_request_activity(&context(), &repository(), 7)
        .await
        .unwrap()
}

// GitHubPullRequestProvider.test.ts:745
#[tokio::test]
async fn prefers_the_graphql_commits_which_are_the_newest() {
    let newest = activity_commit(
        "graphql-newest",
        "the newest commit gh pr view drops",
        "2026-07-06T00:00:00Z",
    );
    let detail = activity_with_thread_commits(vec![newest]).await;
    let oids: Vec<&str> = detail
        .commits
        .iter()
        .map(|commit| commit.oid.as_str())
        .collect();
    assert_eq!(oids, vec!["graphql-newest"]);
    let commit = &detail.commits[0];
    assert_eq!(
        commit.message_headline,
        "the newest commit gh pr view drops"
    );
    assert_eq!((commit.additions, commit.deletions), (Some(18), Some(7)));
}

// GitHubPullRequestProvider.test.ts:775
#[tokio::test]
async fn falls_back_to_the_listed_commits_when_the_thread_read_has_none() {
    let detail = activity_with_thread_commits(Vec::new()).await;
    let oids: Vec<&str> = detail
        .commits
        .iter()
        .map(|commit| commit.oid.as_str())
        .collect();
    assert_eq!(oids, vec!["graphql-newest", "view-oldest"]);
}

// GitHubPullRequestProvider.test.ts:839
#[tokio::test]
async fn fills_a_marker_only_dismissed_review_with_the_timelines_reason() {
    let author = json!({ "__typename": "Bot", "login": "macroscopeapp" });
    let (provider, _github) = provider(move |call| {
        if call.operation_name == "PullRequestActivity" {
            ok(activity_page(
                Vec::new(),
                vec![json!({
                    "id": "PRR_1",
                    "author": author,
                    "body": "<!-- Macroscope (Approvability) review body marker -->",
                    "state": "DISMISSED",
                    "submittedAt": "2026-07-03T00:00:00Z",
                    "url": null,
                })],
            ))
        } else {
            ok(threads_page(
                vec![json!({
                    "id": "PRR_1",
                    "lastEditedAt": "2026-07-04T00:00:00Z",
                    "author": author,
                })],
                vec![json!({
                    "dismissalMessage": "Dismissing prior approval to re-evaluate 9b66581",
                    "review": { "id": "PRR_1" },
                })],
                Vec::new(),
            ))
        }
    });
    let activity = provider
        .get_change_request_activity(&context(), &repository(), 7)
        .await
        .unwrap();
    let comment = &activity.comments[0];
    assert_eq!(
        comment.body,
        "Dismissing prior approval to re-evaluate 9b66581"
    );
    assert_eq!(comment.author.as_ref().unwrap().is_bot, Some(true));
    assert_eq!(comment.edited_at.as_deref(), Some("2026-07-04T00:00:00Z"));
}

fn failing_thread_read(
    refusal: fn() -> Answer,
) -> impl Fn(&Call) -> Answer + Send + Sync + 'static {
    move |call| {
        if call.operation_name == "PullRequestActivity" {
            ok(activity_page(Vec::new(), Vec::new()))
        } else {
            refusal()
        }
    }
}

const RETRY_AT: f64 = 1_900_000_000_000.0;

fn rate_limit() -> Answer {
    let mut answer = status(403, "API rate limit exceeded");
    answer.headers = vec![
        ("x-ratelimit-remaining".to_string(), "0".to_string()),
        ("x-ratelimit-reset".to_string(), "1900000000".to_string()),
    ];
    answer
}

// GitHubPullRequestProvider.test.ts:858
#[tokio::test]
async fn fails_rate_limited_when_the_review_thread_read_hits_a_limit_or_its_pause() {
    let (provider, github) = provider(failing_thread_read(rate_limit));
    // The first read meets the limit; the second meets the pause it left.
    let mut sent = 0;
    for name in ["rate limit", "rate-limit pause"] {
        let failure = provider
            .get_change_request_activity(&context(), &repository(), 7)
            .await
            .unwrap_err();
        assert_eq!(failure.reason, "rate-limited", "{name}");
        assert_eq!(failure.retry_at, Some(RETRY_AT), "{name}");
        if name == "rate-limit pause" {
            assert_eq!(github.calls().len(), sent, "{name}");
        }
        sent = github.calls().len();
    }
    let error =
        GitHubPullRequestApiError::Api(GitHubApiError::RateLimit(GitHubApiRateLimitError {
            host: "github.com".to_string(),
            operation: "listReviewThreadComments".to_string(),
            retry_at: Some(1_900_000_000_000),
        }));
    assert_eq!(
        fail("getChangeRequestActivity")(error).retry_at,
        Some(RETRY_AT)
    );
}

// GitHubPullRequestProvider.test.ts:883
#[tokio::test]
async fn keeps_activity_with_truncated_threads_when_the_review_thread_read_fails_otherwise() {
    let (provider, _github) = provider(failing_thread_read(|| status(500, "Server Error")));
    let activity = provider
        .get_change_request_activity(&context(), &repository(), 7)
        .await
        .unwrap();
    assert!(activity.review_threads.is_empty());
    assert_eq!(activity.review_threads_truncated, Some(true));
}

// GitHubPullRequestProvider.test.ts:905
#[test]
fn refuses_anything_that_is_not_a_login() {
    let long = "x".repeat(40);
    for login in ["../../etc", "a b", "-leading", long.as_str(), ""] {
        assert_eq!(login_avatar_url(login, "github.com"), None, "{login}");
    }
}

/// One change in `repository`, as search lists it.
fn searched(repository: &str) -> Value {
    let name = repository.to_string();
    rows(1, 1, move |_| {
        json!({
            "repository": { "nameWithOwner": name },
            "url": format!("https://github.com/{name}/pull/1"),
        })
    })
    .remove(0)
}

/// How a one-repository check for any pull request answers.
#[derive(Clone, Copy)]
enum Covered {
    Fails,
    Covers,
    Except(&'static str),
}

/// A search over both repositories answers with `page`; a check of one answers from `coverage`.
fn searching(
    page: (&'static [&'static str], bool),
    coverage: Arc<std::sync::Mutex<Covered>>,
    checks: Arc<std::sync::Mutex<Vec<String>>>,
) -> impl Fn(&Call) -> Answer + Send + Sync + 'static {
    move |call| {
        let query = call.variables["q"].as_str().unwrap_or_default();
        let asked: Vec<&str> = query
            .split_whitespace()
            .filter_map(|word| word.strip_prefix("repo:"))
            .collect();
        let [repository] = asked.as_slice() else {
            let nodes = page
                .0
                .iter()
                .map(|repository| searched(repository))
                .collect();
            return ok(search_page(nodes, page.1));
        };
        checks.lock().unwrap().push((*repository).to_string());
        let covered = match *coverage.lock().unwrap() {
            Covered::Fails => {
                return ok(json!({ "data": null, "errors": [{ "message": "nope" }] }));
            }
            Covered::Covers => true,
            Covered::Except(uncovered) => *repository != uncovered,
        };
        let nodes = if covered {
            vec![searched(repository)]
        } else {
            Vec::new()
        };
        ok(search_page(nodes, false))
    }
}

fn across(repositories: &[&str]) -> ListChangeRequestsAcrossInput {
    ListChangeRequestsAcrossInput {
        cwd: "/w".to_string(),
        host: "github.com".to_string(),
        repositories: repositories.iter().map(ToString::to_string).collect(),
        state: "open".to_string(),
        involvement: PullRequestInvolvement::All,
        viewer: "viewer".to_string(),
        limit: 50,
        query: None,
        cursor: None,
        filters: None,
    }
}

struct Searching {
    provider: GitHubPullRequestProvider,
    checks: Arc<std::sync::Mutex<Vec<String>>>,
    coverage: Arc<std::sync::Mutex<Covered>>,
    now: Arc<AtomicI64>,
}

impl Searching {
    fn new(page: (&'static [&'static str], bool), coverage: Covered) -> Self {
        let checks = Arc::default();
        let coverage = Arc::new(std::sync::Mutex::new(coverage));
        let now = Arc::new(AtomicI64::new(0));
        let clock = Arc::clone(&now);
        let (provider, _github) = provider_with_clock(
            searching(page, Arc::clone(&coverage), Arc::clone(&checks)),
            Arc::new(move || clock.load(Ordering::SeqCst)),
        );
        Self {
            provider,
            checks,
            coverage,
            now,
        }
    }

    async fn unresolved(&self, input: ListChangeRequestsAcrossInput) -> Vec<String> {
        self.provider
            .list_change_requests_across(&context(), input)
            .await
            .unwrap()
            .unresolved
            .unwrap()
    }

    fn checks(&self) -> Vec<String> {
        self.checks.lock().unwrap().clone()
    }
}

const BOTH: [&str; 2] = ["acme/web", "acme/docs"];

// GitHubPullRequestProvider.test.ts:973
#[tokio::test]
async fn believes_silence_about_a_repository_search_covers_and_checks_it_once() {
    let search = Searching::new((&["acme/web"], false), Covered::Covers);
    assert!(search.unresolved(across(&BOTH)).await.is_empty());
    assert!(search.unresolved(across(&BOTH)).await.is_empty());
    assert_eq!(search.checks(), vec!["acme/docs"]);
}

// GitHubPullRequestProvider.test.ts:990
#[tokio::test]
async fn leaves_a_repository_search_does_not_cover_to_be_read_on_its_own() {
    let search = Searching::new((&["acme/web"], false), Covered::Except("acme/docs"));
    assert_eq!(search.unresolved(across(&BOTH)).await, vec!["acme/docs"]);
}

// GitHubPullRequestProvider.test.ts:1000
#[tokio::test]
async fn does_not_check_a_repository_a_page_had_rows_for() {
    let search = Searching::new((&["acme/web", "acme/docs"], false), Covered::Covers);
    search.unresolved(across(&BOTH)).await;
    assert!(
        search
            .unresolved(across(&["acme/docs", "acme/web"]))
            .await
            .is_empty()
    );
    assert!(search.checks().is_empty());
}

// GitHubPullRequestProvider.test.ts:1017
#[tokio::test]
async fn vouches_for_no_silent_repository_in_a_truncated_first_slice() {
    let search = Searching::new((&["acme/web"], true), Covered::Covers);
    assert_eq!(search.unresolved(across(&BOTH)).await, vec!["acme/docs"]);
}

// GitHubPullRequestProvider.test.ts:1027
#[tokio::test]
async fn past_the_first_slice_believes_a_covered_repository_and_not_an_uncovered_one() {
    let search = Searching::new((&["acme/web"], true), Covered::Except("acme/renamed"));
    let later = |repositories: &[&str]| ListChangeRequestsAcrossInput {
        cursor: Some(ProviderAcrossListCursor {
            updated_before: "2026-07-02T00:00:00Z".to_string(),
            delivered: 1,
            seen_at: None,
            resume_after: None,
        }),
        ..across(repositories)
    };
    assert!(search.unresolved(later(&BOTH)).await.is_empty());
    assert_eq!(
        search
            .unresolved(later(&["acme/web", "acme/renamed"]))
            .await,
        vec!["acme/renamed"]
    );
}

// GitHubPullRequestProvider.test.ts:1044
#[tokio::test]
async fn asks_again_after_a_failed_check_and_after_coverage_has_had_time_to_change() {
    let search = Searching::new((&["acme/web"], false), Covered::Fails);
    assert_eq!(search.unresolved(across(&BOTH)).await, vec!["acme/docs"]);
    assert_eq!(search.unresolved(across(&BOTH)).await, vec!["acme/docs"]);
    assert_eq!(search.checks(), vec!["acme/docs", "acme/docs"]);

    search.checks.lock().unwrap().clear();
    *search.coverage.lock().unwrap() = Covered::Covers;
    search.unresolved(across(&BOTH)).await;
    search.now.fetch_add(61 * 60 * 1000, Ordering::SeqCst);
    search.unresolved(across(&BOTH)).await;
    assert_eq!(search.checks(), vec!["acme/docs", "acme/docs"]);
}

// GitHubPullRequestProvider.credential.test.ts:24
#[tokio::test]
async fn keeps_branch_deletion_on_the_credential_that_passed_source_repository_permissions() {
    let (provider, github) = provider(|call| {
        let body = if !call.is_graphql() {
            json!({ "id": 101, "login": "account-a" })
        } else if call.query.contains("query PullRequestBranchToDelete") {
            json!({ "data": { "repository": { "pullRequest": {
                "state": "MERGED",
                "headRefName": "feature",
                "baseRefName": "main",
                "headRefOid": "abc123",
                "headRepository": { "id": "FORK_REPO" },
            } } } })
        } else if call.query.contains("query PullRequestSourceBranch") {
            json!({ "data": { "node": {
                "__typename": "Repository",
                "defaultBranchRef": { "name": "main" },
                "ref": { "target": { "__typename": "Commit", "oid": "abc123" } },
            } } })
        } else if call.query.contains("updateRefs(") {
            json!({ "data": { "updateRefs": { "clientMutationId": null } } })
        } else {
            json!({ "data": { "repository": {
                "mergeCommitAllowed": true,
                "squashMergeAllowed": true,
                "rebaseMergeAllowed": true,
                "autoMergeAllowed": true,
                "viewerPermission": "READ",
                "pullRequest": {
                    "viewerCanUpdate": false,
                    "viewerDidAuthor": false,
                    "headRepository": { "viewerPermission": "WRITE" },
                },
            } } })
        };
        text(body.to_string())
    });
    github.sign_in_as("account-a").await;
    provider
        .with_verified_credential(&context(), "/a", "github.com", None, |_, pinned| {
            let (provider, github) = (&provider, &github);
            async move {
                let reference = ProviderRepositoryRef {
                    cwd: "/a".to_string(),
                    ..repository()
                };
                let permissions = provider
                    .get_viewer_permissions(&pinned, &reference, 1, Some(false))
                    .await?;
                assert!(permissions.actions.contains(&"delete-branch".to_string()));
                // The account `gh` answers with rotates once the permission read is answered.
                github.sign_in_as("account-b").await;
                provider
                    .run_action(
                        &pinned,
                        &reference,
                        1,
                        RunActionInput {
                            action: PullRequestAction::DeleteBranch,
                            stack_number: None,
                            expected_stack_heads: None,
                            expected_head_sha: None,
                            remove_agent_credits_on_merge: None,
                            merge_method: None,
                            update_method: None,
                        },
                    )
                    .await?;
                Ok::<_, PullRequestProviderError>(())
            }
        })
        .await
        .unwrap();
    let calls = github.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.query.contains("updateRefs("))
            .count(),
        1
    );
    let authorizations: Vec<Option<&str>> = calls
        .iter()
        .map(|call| call.header("authorization"))
        .collect();
    assert_eq!(authorizations, vec![Some("Bearer account-a"); 5]);
}

// GitHubPullRequestApi.test.ts:2622
#[tokio::test]
async fn preserves_the_actual_source_fork_name_in_provider_detail() {
    let (provider, github) = provider(|_| {
        ok(core(
            json!({
                "state": "MERGED",
                "isCrossRepository": true,
                "headRepository": {
                    "nameWithOwner": "contributor/web-fork",
                    "viewerPermission": "WRITE",
                },
                "headRef": { "id": "REF" },
            }),
            json!({}),
        ))
    });
    let detail = provider
        .get_change_request(&context(), &repository(), 7)
        .await
        .unwrap();
    assert_eq!(
        detail.head_repository_name_with_owner.as_deref(),
        Some("contributor/web-fork")
    );
    assert!(
        detail
            .viewer_permissions
            .actions
            .contains(&"delete-branch".to_string())
    );
    assert!(
        github.calls()[0]
            .query
            .contains("headRepository{nameWithOwner viewerPermission}")
    );
}
