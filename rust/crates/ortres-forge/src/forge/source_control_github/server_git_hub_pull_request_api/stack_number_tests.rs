#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::Barrier;

use super::super::check_log_max_bytes::CHECK_LOG_MAX_BYTES;
use super::super::test_support::{
    Answer, Call, Harness, context, harness, harness_held, harness_with_stack_actions, last_page,
    list_page, ok, pull_request, route, search_page, status, text,
};
use super::super::*;
use crate::forge::source_control_github::server_git_hub_conditional_checks::{
    KnownWorkflowRun, KnownWorkflowRuns,
};
use crate::server_pull_request_provider::ProviderCheckReference;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestInvolvement, PullRequestMergeMethod, PullRequestStackHead,
};

fn action(action: PullRequestAction) -> RunPullRequestActionInput {
    RunPullRequestActionInput {
        pull_request: pull_request(),
        action,
        stack_number: None,
        expected_stack_heads: None,
        expected_head_sha: None,
        remove_agent_credits_on_merge: None,
        merge_method: None,
        update_method: None,
    }
}

/// `actionState`: `overrides` replaces fields of the pull request.
fn action_state(overrides: Value) -> Value {
    let mut pull_request = json!({
        "id": "PR_7",
        "headRefOid": "abc123",
        "isMergeQueueEnabled": false,
        "mergeStateStatus": "BLOCKED",
        "baseRef": { "compare": { "behindBy": 2 } },
    });
    merge_into(&mut pull_request, overrides);
    json!({ "data": { "repository": { "pullRequest": pull_request } } })
}

fn merge_into(target: &mut Value, overrides: Value) {
    if let (Some(target), Value::Object(overrides)) = (target.as_object_mut(), overrides) {
        target.extend(overrides);
    }
}

async fn run(
    github: &Harness,
    input: &RunPullRequestActionInput,
) -> Result<
    Option<crate::server_git_hub_pull_request_json_review_events::ProviderChangeRequestSummary>,
    GitHubPullRequestApiError,
> {
    github.api.run_pull_request_action(&context(), input).await
}

// GitHubPullRequestApi.test.ts:2486
#[tokio::test]
async fn returns_the_pull_request_from_the_mutation_reply() {
    for (queued, field, state) in [
        (false, "mergePullRequest", "MERGED"),
        (true, "enablePullRequestAutoMerge", "OPEN"),
    ] {
        let merged_at = (state == "MERGED").then_some("2026-10-27T11:59:00Z");
        let auto = queued.then(|| json!({ "mergeMethod": "MERGE" }));
        let reply = json!({ "data": { field: { "pullRequest": {
            "number": 7,
            "title": "Pull request 7",
            "url": "https://github.com/acme/web/pull/7",
            "headRefName": "feat/page",
            "baseRefName": "main",
            "state": state,
            "isDraft": false,
            "updatedAt": "2026-10-27T12:00:00Z",
            "mergedAt": merged_at,
            "closedAt": merged_at,
            "headRefOid": "response-head",
            "author": { "__typename": "User", "login": "alice", "avatarUrl": "", "name": null },
            "autoMergeRequest": auto,
        } } } });
        let needle = if queued {
            "enablePullRequestAutoMerge("
        } else {
            "mergePullRequest("
        };
        let github = harness(route(vec![
            (
                "query PullRequestActionState",
                action_state(json!({ "isMergeQueueEnabled": queued })),
            ),
            (needle, reply),
        ]));
        let summary = run(&github, &action(PullRequestAction::Merge))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(summary.number, 7);
        assert_eq!(summary.title, "Pull request 7");
        assert_eq!(summary.head_branch, "feat/page");
        assert_eq!(summary.base_branch, "main");
        assert_eq!(summary.state, state.to_lowercase());
        assert_eq!(summary.updated_at, "2026-10-27T12:00:00Z");
        assert_eq!(summary.merged_at.as_deref(), merged_at);
        assert_eq!(summary.closed_at.as_deref(), merged_at);
        let shown = serde_json::to_value(&summary).unwrap();
        assert_eq!(shown["author"]["login"], "alice");
        assert_eq!(shown["headSha"], "response-head");
        assert_eq!(shown["autoMergeEnabled"], queued);
        assert_eq!(shown["autoMergeMethod"] == "merge", queued);
        // The action-state read and the mutation; no re-read of the pull request.
        assert_eq!(github.calls().len(), 2);
    }
}

// GitHubPullRequestApi.test.ts:2549
#[tokio::test]
async fn succeeds_without_a_summary_when_the_merge_reply_does_not_decode() {
    let github = harness(route(vec![
        ("query PullRequestActionState", action_state(json!({}))),
        (
            "mergePullRequest(",
            json!({ "data": { "mergePullRequest": { "pullRequest": { "state": "MERGING" } } } }),
        ),
    ]));
    let summary = run(&github, &action(PullRequestAction::Merge)).await;
    assert_eq!(summary.unwrap(), None);
}

fn branch_to_delete(overrides: Value) -> Value {
    let mut pull_request = json!({
        "state": "MERGED",
        "headRefName": "feat/delete",
        "baseRefName": "main",
        "headRefOid": "abc123",
        "headRepository": { "id": "FORK_REPO" },
    });
    merge_into(&mut pull_request, overrides);
    json!({ "data": { "repository": { "pullRequest": pull_request } } })
}

fn source_branch(overrides: Value) -> Value {
    let mut repository = json!({
        "__typename": "Repository",
        "defaultBranchRef": { "name": "main" },
        "ref": { "target": { "__typename": "Commit", "oid": "abc123" } },
    });
    merge_into(&mut repository, overrides);
    json!({ "data": { "node": repository } })
}

fn deleting(head: Value, source: Value) -> Harness {
    harness(route(vec![
        ("PullRequestBranchToDelete", branch_to_delete(head)),
        ("PullRequestSourceBranch", source_branch(source)),
    ]))
}

// GitHubPullRequestApi.test.ts:2635
#[tokio::test]
async fn deletes_the_exact_remote_fork_branch() {
    for state in ["MERGED", "CLOSED"] {
        let github = deleting(json!({ "state": state }), json!({}));
        let input = RunPullRequestActionInput {
            pull_request: PullRequestInput {
                host: "github.enterprise.test".to_string(),
                ..pull_request()
            },
            ..action(PullRequestAction::DeleteBranch)
        };
        run(&github, &input).await.unwrap();
        assert_eq!(
            github.variables_of("PullRequestBranchToDelete"),
            vec![json!({ "owner": "acme", "name": "web", "number": 7 })]
        );
        assert_eq!(
            github.variables_of("PullRequestSourceBranch"),
            vec![json!({ "repositoryId": "FORK_REPO", "ref": "refs/heads/feat/delete" })]
        );
        assert_eq!(
            github.variables_of("updateRefs("),
            vec![json!({ "input": {
                "repositoryId": "FORK_REPO",
                "refUpdates": [{
                    "name": "refs/heads/feat/delete",
                    "beforeOid": "abc123",
                    "afterOid": "0000000000000000000000000000000000000000",
                }],
            } })]
        );
        assert_eq!(
            github.calls().last().unwrap().host,
            "github.enterprise.test"
        );
        assert!(github.variables_of("mergePullRequest(").is_empty());
        assert!(github.variables_of("closePullRequest(").is_empty());
    }
}

// GitHubPullRequestApi.test.ts:2680
#[tokio::test]
async fn refuses_to_delete_a_branch_that_is_not_safe_to_delete() {
    let cases = [
        (json!({ "state": "OPEN" }), json!({})),
        (json!({ "headRefName": "main" }), json!({})),
        (
            json!({}),
            json!({ "defaultBranchRef": { "name": "feat/delete" } }),
        ),
        (
            json!({}),
            json!({ "ref": { "target": { "__typename": "Commit", "oid": "new-commit" } } }),
        ),
    ];
    for (head, source) in cases {
        let github = deleting(head, source);
        let error = run(&github, &action(PullRequestAction::DeleteBranch))
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "GitHubBranchDeletionRefusedError");
        assert!(github.variables_of("updateRefs(").is_empty());
    }
}

// GitHubPullRequestApi.test.ts:2718
#[tokio::test]
async fn accepts_an_already_deleted_source_branch() {
    let github = deleting(json!({}), json!({ "ref": null }));
    run(&github, &action(PullRequestAction::DeleteBranch))
        .await
        .unwrap();
    assert!(github.variables_of("updateRefs(").is_empty());
}

// GitHubPullRequestApi.test.ts:2736
#[tokio::test]
async fn keeps_the_source_branch_when_github_refuses_deletion() {
    let answers = route(vec![
        ("PullRequestBranchToDelete", branch_to_delete(json!({}))),
        ("PullRequestSourceBranch", source_branch(json!({}))),
    ]);
    let github = harness(move |call| {
        if call.query.contains("updateRefs(") {
            status(422, "Refused")
        } else {
            answers(call)
        }
    });
    let error = run(&github, &action(PullRequestAction::DeleteBranch))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "GitHubApiResponseError");
    assert!(github.variables_of("mergePullRequest(").is_empty());
    assert!(github.variables_of("closePullRequest(").is_empty());
}

fn merge_message(body: &str, queued: bool) -> Value {
    json!({ "data": { "repository": { "pullRequest": {
        "isMergeQueueEnabled": queued,
        "headRefOid": "abc123",
        "viewerMergeBodyText": body,
    } } } })
}

fn merging(body: &str, queued: bool) -> Harness {
    harness(route(vec![
        ("query PullRequestMergeMessage", merge_message(body, queued)),
        (
            "query PullRequestActionState",
            action_state(json!({ "isMergeQueueEnabled": queued })),
        ),
    ]))
}

fn without_credits(wanted: PullRequestAction) -> RunPullRequestActionInput {
    RunPullRequestActionInput {
        remove_agent_credits_on_merge: Some(true),
        ..action(wanted)
    }
}

// GitHubPullRequestApi.test.ts:2895
#[tokio::test]
async fn removes_agent_credits_from_the_proposed_message() {
    for (wanted, mutation) in [
        (PullRequestAction::Merge, "mergePullRequest("),
        (
            PullRequestAction::EnableAutoMerge,
            "enablePullRequestAutoMerge(",
        ),
    ] {
        let github = merging(
            "Details\n\nCo-authored-by: Alice <alice@example.com>\nCo-authored-by: Claude <noreply@anthropic.com>",
            false,
        );
        let input = RunPullRequestActionInput {
            merge_method: Some(PullRequestMergeMethod::Squash),
            ..without_credits(wanted)
        };
        run(&github, &input).await.unwrap();
        assert_eq!(
            github.variables_of("query PullRequestMergeMessage")[0]["method"],
            "SQUASH"
        );
        assert_eq!(
            github.variables_of(mutation),
            vec![json!({ "input": {
                "pullRequestId": "PR_7",
                "mergeMethod": "SQUASH",
                "expectedHeadOid": "abc123",
                "commitBody": "Details\n\nCo-authored-by: Alice <alice@example.com>",
            } })]
        );
    }
}

// GitHubPullRequestApi.test.ts:2943
#[tokio::test]
async fn keeps_githubs_default_message_when_nothing_changes_or_a_queue_merges() {
    for (body, queued, mutation) in [
        (
            "Details\n\nCo-authored-by: Alice <alice@example.com>",
            false,
            "mergePullRequest(",
        ),
        (
            "Co-authored-by: Claude <noreply@anthropic.com>",
            true,
            "enablePullRequestAutoMerge(",
        ),
    ] {
        let github = merging(body, queued);
        run(&github, &without_credits(PullRequestAction::Merge))
            .await
            .unwrap();
        assert_eq!(
            github.variables_of("query PullRequestMergeMessage")[0]["method"],
            "MERGE"
        );
        assert_eq!(
            github.variables_of(mutation),
            vec![json!({ "input": { "pullRequestId": "PR_7", "mergeMethod": "MERGE" } })]
        );
    }
}

// GitHubPullRequestApi.test.ts:2977
#[tokio::test]
async fn passes_an_empty_body_when_the_message_only_credits_an_agent() {
    let github = merging("Co-authored-by: Claude <noreply@anthropic.com>", false);
    run(&github, &without_credits(PullRequestAction::Merge))
        .await
        .unwrap();
    assert_eq!(
        github.variables_of("mergePullRequest("),
        vec![json!({ "input": {
            "pullRequestId": "PR_7",
            "mergeMethod": "MERGE",
            "expectedHeadOid": "abc123",
            "commitBody": "",
        } })]
    );
}

// GitHubPullRequestApi.test.ts:3005
#[tokio::test]
async fn refuses_to_merge_when_the_proposed_message_cannot_be_read() {
    let github = harness(route(vec![
        (
            "query PullRequestMergeMessage",
            json!({ "data": { "repository": { "pullRequest": null } } }),
        ),
        ("query PullRequestActionState", action_state(json!({}))),
    ]));
    let result = run(&github, &without_credits(PullRequestAction::Merge)).await;
    assert!(result.is_err());
    assert!(github.variables_of("mergePullRequest(").is_empty());
}

// GitHubPullRequestApi.test.ts:3028
#[tokio::test]
async fn runs_an_action_on_a_pull_request_github_has_no_pull_ref_for() {
    for (wanted, mutation) in [
        (PullRequestAction::Merge, "mergePullRequest("),
        (PullRequestAction::UpdateBranch, "updatePullRequestBranch("),
    ] {
        let mut answer = action_state(json!({ "baseRef": { "compare": null } }));
        answer["errors"] = json!([{
            "type": "NOT_FOUND",
            "message": "Could not resolve head ref 'refs/pull/7/head'.",
            "path": ["repository", "pullRequest", "baseRef", "compare"],
        }]);
        let github = harness(route(vec![("query PullRequestActionState", answer)]));
        run(&github, &action(wanted)).await.unwrap();
        assert_eq!(github.variables_of(mutation).len(), 1, "{mutation}");
    }
}

// GitHubPullRequestApi.test.ts:3047
#[tokio::test]
async fn merges_at_once_when_auto_merge_is_asked_of_a_ready_pull_request() {
    let github = harness(route(vec![(
        "query PullRequestActionState",
        action_state(json!({ "mergeStateStatus": "CLEAN" })),
    )]));
    let input = RunPullRequestActionInput {
        merge_method: Some(PullRequestMergeMethod::Squash),
        ..action(PullRequestAction::EnableAutoMerge)
    };
    run(&github, &input).await.unwrap();
    assert_eq!(
        github.variables_of("mergePullRequest("),
        vec![json!({ "input": { "pullRequestId": "PR_7", "mergeMethod": "SQUASH" } })]
    );
    assert!(
        github
            .variables_of("enablePullRequestAutoMerge(")
            .is_empty()
    );
}

/// `coreResponse`.
fn core_response(overrides: Value) -> Value {
    let mut pull_request = json!({
        "number": 7,
        "title": "Pull request 7",
        "url": "https://github.com/acme/web/pull/7",
        "body": "",
        "isDraft": false,
        "mergeable": "MERGEABLE",
        "mergeStateStatus": "BLOCKED",
        "reviewDecision": null,
        "additions": 0,
        "deletions": 0,
        "changedFiles": 0,
        "mergedAt": null,
        "mergeCommit": null,
        "mergedBy": null,
        "closedAt": null,
    });
    let branches = json!({
        "isCrossRepository": false,
        "maintainerCanModify": true,
        "headRepositoryOwner": null,
        "headRepository": null,
        "headRef": null,
        "author": null,
        "autoMergeRequest": null,
        "headRefName": "feature",
        "baseRefName": "main",
        "headRefOid": "abc123",
        "state": "OPEN",
        "createdAt": "2026-07-01T00:00:00Z",
        "updatedAt": "2026-07-02T00:00:00Z",
        "viewerCanUpdate": true,
        "viewerDidAuthor": false,
        "viewerCanUpdateBranch": true,
        "baseRef": { "compare": { "behindBy": 2 } },
        "reviewRequests": { "nodes": [] },
        "labels": { "nodes": [] },
        "commits": { "nodes": [] },
    });
    merge_into(&mut pull_request, branches);
    merge_into(&mut pull_request, overrides);
    json!({ "data": { "repository": {
        "mergeCommitAllowed": true,
        "squashMergeAllowed": false,
        "rebaseMergeAllowed": true,
        "autoMergeAllowed": true,
        "viewerPermission": "WRITE",
        "pullRequest": pull_request,
    } } })
}

fn cross_repository_detail(head: &str) -> Value {
    core_response(json!({
        "headRefName": "feat/page",
        "headRefOid": head,
        "isCrossRepository": true,
        "headRepositoryOwner": { "__typename": "User", "login": "octocat" },
    }))
}

fn heads(numbers: &[u64], has_next: bool) -> Value {
    let nodes: Vec<Value> = numbers
        .iter()
        .map(|number| {
            json!({
                "number": number,
                "headRefOid": "abc123",
                "isCrossRepository": true,
                "headRepositoryOwner": { "__typename": "User", "login": "octocat" },
            })
        })
        .collect();
    let page = if has_next {
        json!({ "hasNextPage": true, "endCursor": "same" })
    } else {
        last_page()
    };
    json!({ "data": { "repository": { "pullRequests": { "pageInfo": page, "nodes": nodes } } } })
}

fn workflow_runs(ids: impl IntoIterator<Item = u64>) -> Value {
    let runs: Vec<Value> = ids
        .into_iter()
        .map(|id| {
            let name = if id == 10 {
                "build".to_string()
            } else {
                format!("run {id}")
            };
            json!({ "id": id, "name": name, "html_url": format!("https://example.com/{id}") })
        })
        .collect();
    json!({ "workflow_runs": runs })
}

/// `workflowApprovalRoutes`.
fn approval(
    detail: impl Fn() -> Value + Send + Sync + 'static,
    heads: Value,
    runs: Value,
) -> Harness {
    harness(move |call: &Call| {
        if !call.is_graphql() {
            if call.path.ends_with("/approve") {
                text("")
            } else {
                ok(runs.clone())
            }
        } else if call.operation_name == "PullRequestHeads" {
            ok(heads.clone())
        } else {
            ok(detail())
        }
    })
}

fn runs_input() -> WorkflowRunsInput {
    WorkflowRunsInput {
        pull_request: pull_request(),
        head_sha: "abc123".to_string(),
        head_branch: "feat/page".to_string(),
        head_repository_owner: "octocat".to_string(),
    }
}

// GitHubPullRequestApi.test.ts:3057
#[tokio::test]
async fn does_not_approve_runs_for_a_same_repository_pull_request() {
    let github = harness(|_| {
        ok(core_response(json!({
            "headRefName": "feat/page",
            "headRepositoryOwner": { "__typename": "Organization", "login": "acme" },
        })))
    });
    run(&github, &action(PullRequestAction::ApproveWorkflows))
        .await
        .unwrap();
    assert!(github.paths_to("actions/runs").is_empty());
}

// GitHubPullRequestApi.test.ts:3093
#[tokio::test]
async fn finds_and_approves_every_workflow_waiting_on_a_maintainer() {
    let github = approval(
        || cross_repository_detail("abc123"),
        heads(&[7], false),
        workflow_runs([10, 11]),
    );
    run(&github, &action(PullRequestAction::ApproveWorkflows))
        .await
        .unwrap();
    assert_eq!(
        github.variables_of("PullRequestHeads")[0],
        json!({ "owner": "acme", "name": "web", "head": "feat/page" })
    );
    assert_eq!(
        github.paths_to("actions/runs?")[0],
        "repos/acme/web/actions/runs?head_sha=abc123&branch=feat%2Fpage&event=pull_request&status=action_required&per_page=100&page=1"
    );
    let approvals: Vec<(String, String)> = github
        .calls()
        .into_iter()
        .filter(|call| call.path.ends_with("/approve"))
        .map(|call| (call.method, call.path))
        .collect();
    assert_eq!(
        approvals,
        [10, 11].map(|id| (
            "POST".to_string(),
            format!("repos/acme/web/actions/runs/{id}/approve")
        ))
    );
    assert_eq!(github.paths_to("actions/runs?").len(), 3);
}

// GitHubPullRequestApi.test.ts:3124
#[tokio::test]
async fn counts_revalidated_runs_that_wait_on_a_maintainer() {
    let github = approval(
        || cross_repository_detail("abc123"),
        heads(&[7], false),
        workflow_runs([]),
    );
    let known_run = |id: i64, conclusion: &str| KnownWorkflowRun {
        id,
        name: None,
        html_url: None,
        status: Some("completed".to_string()),
        conclusion: Some(conclusion.to_string()),
        head_branch: Some("feat/page".to_string()),
    };
    let known = KnownWorkflowRuns {
        head_sha: "abc123".to_string(),
        runs: vec![known_run(10, "action_required"), known_run(11, "success")],
    };
    let runs = github
        .api
        .list_workflow_runs_requiring_approval(&context(), &runs_input(), Some(&known))
        .await
        .unwrap();
    assert_eq!(runs.iter().map(|run| run.id).collect::<Vec<_>>(), vec![10]);
    assert!(github.paths_to("actions/runs?").is_empty());
}

// GitHubPullRequestApi.test.ts:3163
#[tokio::test]
async fn refuses_a_stale_workflow_approval_after_the_head_changes() {
    let reads = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&reads);
    let github = approval(
        move || {
            let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
            cross_repository_detail(if first { "abc123" } else { "def456" })
        },
        heads(&[7], false),
        workflow_runs([10]),
    );
    let error = run(&github, &action(PullRequestAction::ApproveWorkflows))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "GitHubWorkflowApprovalHeadChangedError");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert!(github.paths_to("/approve").is_empty());
}

// GitHubPullRequestApi.test.ts:3228
#[tokio::test]
async fn lists_only_the_workflow_runs_that_have_not_finished() {
    let statuses = [
        json!("queued"),
        json!("in_progress"),
        json!("completed"),
        json!("action_required"),
        Value::Null,
    ];
    let runs: Vec<Value> = statuses
        .iter()
        .enumerate()
        .map(|(id, status)| {
            let name = status.as_str().unwrap_or("null");
            json!({ "id": id, "name": name, "html_url": null, "status": status })
        })
        .collect();
    let github = harness(move |_| ok(json!({ "workflow_runs": runs })));
    let runs = github
        .api
        .list_unfinished_workflow_runs(&context(), &pull_request(), "abc123")
        .await
        .unwrap();
    assert_eq!(
        github.paths_to("actions/runs?")[0],
        "repos/acme/web/actions/runs?head_sha=abc123&per_page=100"
    );
    let read: Vec<(u64, &str)> = runs.iter().map(|run| (run.id, run.name.as_str())).collect();
    assert_eq!(read, vec![(0, "queued"), (1, "in_progress")]);
}

// GitHubPullRequestApi.test.ts:3259, :3291
#[tokio::test]
async fn refuses_workflow_approval_without_one_complete_head_match() {
    for (heads, reason) in [
        (heads(&[7, 8], false), "head-not-unique"),
        (heads(&[7], true), "head-list-truncated"),
    ] {
        let github = approval(
            || cross_repository_detail("abc123"),
            heads,
            workflow_runs([]),
        );
        let error = github
            .api
            .list_workflow_runs_requiring_approval(&context(), &runs_input(), None)
            .await
            .unwrap_err();
        let GitHubPullRequestApiError::WorkflowApprovalRefused(refused) = error else {
            panic!("expected a refusal, got {error:?}");
        };
        assert_eq!(refused.reason, reason);
        if reason == "head-not-unique" {
            // GitHubPullRequestApi.test.ts:3251
            assert_eq!(
                (refused.number, refused.observed_count, refused.limit),
                (7, 2, 1_000)
            );
            assert!(
                refused
                    .message()
                    .contains("instead of uniquely matching #7")
            );
        }
    }
}

// GitHubPullRequestApi.test.ts:3321
#[tokio::test]
async fn refuses_workflow_approval_when_github_omits_the_head_repository() {
    let github = harness(|_| {
        ok(core_response(json!({
            "headRefName": "feat/page",
            "isCrossRepository": true,
        })))
    });
    let error = run(&github, &action(PullRequestAction::ApproveWorkflows))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "GitHubWorkflowApprovalHeadUnavailableError");
    assert!(github.paths_to("actions/runs").is_empty());
}

// GitHubPullRequestApi.test.ts:3352
#[tokio::test]
async fn surfaces_a_workflow_run_list_beyond_the_safe_approval_bound() {
    let pages = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&pages);
    let github = harness(move |call| {
        if call.is_graphql() {
            return ok(heads(&[7], false));
        }
        let page = counted.fetch_add(1, Ordering::SeqCst) as u64;
        ok(workflow_runs(page * 100 + 1..=page * 100 + 100))
    });
    let error = github
        .api
        .list_workflow_runs_requiring_approval(&context(), &runs_input(), None)
        .await
        .unwrap_err();
    let GitHubPullRequestApiError::WorkflowApprovalRefused(refused) = &error else {
        panic!("expected a refusal, got {error:?}");
    };
    assert_eq!(refused.reason, "run-list-truncated");
    assert_eq!((refused.observed_count, refused.limit), (1_100, 1_000));
    assert!(refused.message().contains("more than 1000 workflow runs"));
    assert_eq!(pages.load(Ordering::SeqCst), 11);
}

// GitHubPullRequestApi.test.ts:3393
#[tokio::test]
async fn sends_a_comment_body_as_a_variable_never_inside_the_document() {
    let github = harness(route(vec![(
        "PullRequestNodeId",
        json!({ "data": { "repository": { "pullRequest": { "id": "PR_7" } } } }),
    )]));
    github
        .api
        .comment_on_pull_request(&context(), &pull_request(), "Looks good.")
        .await
        .unwrap();
    assert_eq!(
        github.variables_of("addComment("),
        vec![json!({ "subjectId": "PR_7", "body": "Looks good." })]
    );
    assert!(!github.calls().last().unwrap().query.contains("Looks good."));
}

// GitHubPullRequestApi.test.ts:3411
#[tokio::test]
async fn names_the_host_on_every_repository_it_addresses() {
    let github = harness(|call| -> Answer {
        if call.operation_name == "PullRequestList" {
            ok(list_page(Vec::new()))
        } else {
            ok(search_page(Vec::new(), false))
        }
    });
    let input = ListPullRequestsInput {
        cwd: "/w".to_string(),
        repository: "acme/web".to_string(),
        host: "github.acme.dev".to_string(),
        state: "open".to_string(),
        involvement: PullRequestInvolvement::All,
        viewer: "bilal".to_string(),
        limit: 10,
        query: None,
        cursor: None,
        filters: None,
    };
    github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    let calls = github.calls();
    assert!(!calls.is_empty());
    assert!(calls.iter().all(|call| call.host == "github.acme.dev"));
    let searched = calls[0].variables["q"].as_str().unwrap_or_default();
    assert!(searched.contains("repo:acme/web"));
}

fn job(id: u64, run: u64) -> ProviderCheckReference {
    ProviderCheckReference {
        name: format!("job {id}"),
        url: Some(format!(
            "https://github.com/octo/repo/actions/runs/{run}/job/{id}"
        )),
        native_id: None,
    }
}

fn check(name: &str, url: &str) -> ProviderCheckReference {
    ProviderCheckReference {
        name: name.to_string(),
        url: Some(url.to_string()),
        native_id: None,
    }
}

/// The jobs, logs and annotations of the Actions runs the test asks about.
fn actions_api(call: &Call) -> Answer {
    let path = call.path.as_str();
    if path.contains("check-runs/16/annotations") {
        return ok(json!([{
            "annotation_level": "failure",
            "message": "The job was not started because of a billing problem.",
        }]));
    }
    let id_after = |marker: &str| {
        path.split_once(marker)
            .map(|(_, rest)| rest)
            .and_then(|rest| rest.split(['/', '?']).next())
            .and_then(|id| id.parse::<u64>().ok())
    };
    if path.ends_with("/logs") {
        return match id_after("actions/jobs/") {
            // More than a request reads, so it arrives cut.
            Some(13) => {
                let filler = "x".repeat(CHECK_LOG_MAX_BYTES - 14);
                text(format!("{filler}\none long line\nunread"))
            }
            Some(14) => status(401, "Bad credentials"),
            // Job 16 never started, so GitHub holds no log; its check run explains why.
            Some(16) => status(404, "Not Found"),
            Some(15) => text("x".repeat(100_000)),
            _ => text("setup\nbuild\nError: boom\n"),
        };
    }
    if call.method == "POST" {
        return text("{}");
    }
    if path.contains("/jobs?") {
        let jobs = |list: &[(u64, &str)]| {
            list.iter()
                .map(|(id, conclusion)| json!({ "id": id, "conclusion": conclusion }))
                .collect::<Vec<_>>()
        };
        let run = id_after("actions/runs/").unwrap_or_default();
        let listed = match run {
            10 => jobs(&[(11, "failure"), (12, "cancelled")]),
            // 41 passed and is asked for by name; 43 failed but was not selected.
            40 => jobs(&[(41, "success"), (42, "failure"), (43, "failure")]),
            50 => jobs(&[(51, "failure"), (52, "failure")]),
            _ => Vec::new(),
        };
        // Run 50 has more jobs than one page shows.
        let total = if run == 50 { 150 } else { listed.len() };
        return ok(json!({ "total_count": total, "jobs": listed }));
    }
    let run = match id_after("actions/jobs/") {
        Some(11 | 12) => 10,
        Some(21) => 20,
        Some(41 | 42) => 40,
        Some(51 | 52) => 50,
        _ => 0,
    };
    ok(json!({ "run_id": run }))
}

// GitHubPullRequestApi.test.ts:802
#[tokio::test]
async fn tails_actions_job_logs_and_reruns_a_runs_failed_jobs_together() {
    let github = harness(actions_api);
    let context = context();
    let input = PullRequestInput {
        repository: "octo/repo".to_string(),
        ..pull_request()
    };
    let external = check("Vercel", "https://vercel.com/octo/repo/deployments/1");
    let logs = github
        .api
        .read_check_logs(&context, &input, &[job(11, 10), external.clone()], 2)
        .await
        .unwrap();
    assert_eq!(logs[0].name, "job 11");
    assert_eq!(logs[0].log.as_deref(), Some("build\nError: boom"));
    assert!(logs[0].truncated);
    assert_eq!(logs[0].detail, None);
    assert_eq!(logs[1].name, "Vercel");
    assert_eq!(logs[1].log, None);

    let read = |id: u64| {
        let (github, context, input) = (&github, &context, &input);
        async move {
            github
                .api
                .read_check_logs(context, input, &[job(id, 30)], 5)
                .await
        }
    };
    let cut = read(13).await.unwrap();
    assert!(cut[0].truncated);
    assert!(
        cut[0]
            .log
            .as_deref()
            .is_some_and(|log| log.ends_with("one long line"))
    );
    let refused = read(14).await.unwrap_err();
    assert_eq!(refused.tag(), "GitHubApiAuthenticationError");
    let unstarted = read(16).await.unwrap();
    assert!(unstarted[0].detail.as_deref().is_some_and(|detail| {
        detail.contains("The job was not started because of a billing problem.")
    }));
    let huge = read(15).await.unwrap();
    assert_eq!(huge[0].log.as_ref().map(String::len), Some(32_000));
    assert!(huge[0].truncated);

    let checks = [
        job(11, 10),
        job(12, 10),
        check("solo", "https://github.com/octo/repo/runs/21"),
        external,
        job(41, 40),
        check(
            "job 42",
            "https://github.com/octo/repo/actions/runs/40/jobs/42",
        ),
        job(51, 50),
        job(52, 50),
    ];
    let reruns = github
        .api
        .rerun_checks(&context, &input, &checks)
        .await
        .unwrap();
    let answered: Vec<(&str, bool)> = reruns
        .iter()
        .map(|rerun| (rerun.name.as_str(), rerun.rerun))
        .collect();
    assert_eq!(
        answered,
        vec![
            ("job 11", true),
            ("job 12", true),
            ("solo", true),
            ("Vercel", false),
            ("job 41", true),
            ("job 42", false),
            ("job 51", true),
            ("job 52", false),
        ]
    );
    let mut posted: Vec<String> = github
        .calls()
        .into_iter()
        .filter(|call| call.method == "POST")
        .map(|call| call.path)
        .collect();
    // Two runs re-run at once, so which post arrives first is not fixed.
    posted.sort_unstable();
    let mut expected = [
        "runs/10/rerun-failed-jobs",
        "jobs/21/rerun",
        "jobs/41/rerun",
        "jobs/51/rerun",
    ]
    .map(|path| format!("repos/octo/repo/actions/{path}"));
    expected.sort_unstable();
    assert_eq!(posted, expected);
}

/// A stack of these open layers, `(number, branch, sha)`, over `main`.
fn stacked(layers: &[(u64, &str, &str)]) -> Value {
    let layers: Vec<Value> = layers
        .iter()
        .map(|(number, branch, sha)| {
            json!({
                "number": number,
                "head": { "ref": branch, "sha": sha },
                "state": "open",
                "draft": false,
            })
        })
        .collect();
    json!([{
        "number": 3,
        "url": "https://api.github.com/repos/acme/web/stacks/3",
        "base": { "ref": "main" },
        "pull_requests": layers,
    }])
}

fn stack_head(number: i64, head_sha: &str) -> PullRequestStackHead {
    PullRequestStackHead {
        number,
        head_sha: head_sha.to_string(),
    }
}

// GitHubPullRequestApi.test.ts:2798
#[tokio::test]
async fn arms_and_cancels_auto_merge_for_a_stack_through_the_pinned_layer() {
    let github = harness_with_stack_actions(route(vec![
        (
            "stacks?pull_request=7",
            stacked(&[(6, "one", "aaa"), (7, "two", "bbb")]),
        ),
        (
            "PullRequestNodeId",
            json!({ "data": { "repository": { "pullRequest": { "id": "PR_7" } } } }),
        ),
    ]));
    let arm = RunPullRequestActionInput {
        merge_method: Some(PullRequestMergeMethod::Squash),
        stack_number: Some(3),
        expected_stack_heads: Some(vec![stack_head(6, "aaa"), stack_head(7, "bbb")]),
        ..action(PullRequestAction::EnableAutoMerge)
    };
    run(&github, &arm).await.unwrap();
    let cancel = RunPullRequestActionInput {
        stack_number: Some(3),
        ..action(PullRequestAction::DisableAutoMerge)
    };
    run(&github, &cancel).await.unwrap();
    assert_eq!(
        github.variables_of("enablePullRequestAutoMerge("),
        vec![json!({ "input": {
            "pullRequestId": "PR_7",
            "mergeMethod": "SQUASH",
            "expectedHeadOid": "bbb",
            "includeStack": true,
        } })]
    );
    assert_eq!(
        github.variables_of("DisableStackAutoMerge"),
        vec![json!({ "pullRequestId": "PR_7" })]
    );
    assert!(github.paths_to("merge-async").is_empty());
}

// GitHubPullRequestApi.test.ts:2845
#[tokio::test]
async fn merges_a_stack_that_is_already_mergeable_instead_of_arming_auto_merge() {
    let github = harness_with_stack_actions(route(vec![
        ("stacks?pull_request=7", stacked(&[(7, "two", "bbb")])),
        (
            "PullRequestNodeId",
            json!({ "data": { "repository": { "pullRequest": { "id": "PR_7" } } } }),
        ),
        (
            "enablePullRequestAutoMerge(",
            json!({
                "data": { "enablePullRequestAutoMerge": null },
                "errors": [{
                    "type": "UNPROCESSABLE",
                    "message": "Auto-merge is not needed because all requested pull requests \
                                are already mergeable",
                }],
            }),
        ),
        ("merge-async", json!({ "status": "merged", "details": {} })),
    ]));
    let arm = RunPullRequestActionInput {
        merge_method: Some(PullRequestMergeMethod::Squash),
        stack_number: Some(3),
        expected_stack_heads: Some(vec![stack_head(7, "bbb")]),
        ..action(PullRequestAction::EnableAutoMerge)
    };
    run(&github, &arm).await.unwrap();
    let merges: Vec<Call> = github
        .calls()
        .into_iter()
        .filter(|call| !call.is_graphql() && call.path.contains("merge-async"))
        .collect();
    assert_eq!(merges.len(), 1);
    assert_eq!(merges[0].method, "PUT");
    assert_eq!(merges[0].body["merge_method"], "squash");
    assert_eq!(merges[0].body["sha"], "bbb");
}

// GitHubPullRequestApi.test.ts:3187
#[tokio::test]
async fn reads_workflow_runs_and_their_pull_request_scope_concurrently() {
    let both_asked = Arc::new(Barrier::new(2));
    let github = harness_held(
        |call: &Call| {
            if call.is_graphql() {
                ok(heads(&[7], false))
            } else {
                ok(workflow_runs([10]))
            }
        },
        move |call| {
            let waits =
                call.operation_name == "PullRequestHeads" || call.path.contains("actions/runs");
            let both_asked = Arc::clone(&both_asked);
            Box::pin(async move {
                if waits {
                    both_asked.wait().await;
                }
            })
        },
    );
    let input = runs_input();
    let context = context();
    let read = github
        .api
        .list_workflow_runs_requiring_approval(&context, &input, None);
    // Read one after the other, neither is ever answered.
    let runs = tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("both reads are asked at once")
        .unwrap();
    let runs: Vec<(u64, &str, Option<&str>)> = runs
        .iter()
        .map(|run| (run.id, run.name.as_str(), run.url.as_deref()))
        .collect();
    assert_eq!(runs, vec![(10, "build", Some("https://example.com/10"))]);
}
