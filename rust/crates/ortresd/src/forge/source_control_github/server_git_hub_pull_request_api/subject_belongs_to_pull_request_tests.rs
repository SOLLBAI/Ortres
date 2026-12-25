#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::test_support::{Answer, Harness, context, harness, ok, pull_request, text};
use super::super::*;

fn contents_of(
    commit: Option<&str>,
    change_type: DiffChangeType,
    path: &str,
) -> DiffFileContentsInput {
    DiffFileContentsInput {
        pull_request: pull_request(),
        commit: commit.map(str::to_string),
        change_type,
        old_path: path.to_string(),
        new_path: path.to_string(),
    }
}

fn pull_request_refs() -> Answer {
    ok(json!({ "base": { "sha": "a1b2c3d" }, "head": { "sha": "b1c2d3e" } }))
}

fn merge_base() -> Answer {
    ok(json!({ "merge_base_commit": { "sha": "c1d2e3f" } }))
}

// GitHubPullRequestApi.test.ts:3562
#[tokio::test]
async fn expands_a_new_file_from_a_root_commit_without_requiring_a_parent() {
    let github = harness(|call| {
        if call.path.contains("/contents/") {
            text("root contents\n")
        } else {
            ok(json!({ "sha": "a1b2c3d", "parents": [] }))
        }
    });
    let input = contents_of(Some("a1b2c3d"), DiffChangeType::New, "src/root.ts");
    let contents = github
        .api
        .get_pull_request_diff_file_contents(&context(), &input)
        .await
        .unwrap();
    assert_eq!(contents.old_contents, "");
    assert_eq!(contents.new_contents, "root contents\n");
    let paths: Vec<String> = github.calls().into_iter().map(|call| call.path).collect();
    assert_eq!(
        paths,
        vec![
            "repos/acme/web/commits/a1b2c3d",
            "repos/acme/web/contents/src/root.ts?ref=a1b2c3d"
        ]
    );
}

// GitHubPullRequestApi.test.ts:3589
#[tokio::test]
async fn expands_a_file_from_the_merge_base_not_the_moved_base_tip() {
    let github = harness(|call| match call.path.as_str() {
        "repos/acme/web/pulls/7" => pull_request_refs(),
        "repos/acme/web/compare/a1b2c3d...b1c2d3e?per_page=1&page=2" => merge_base(),
        "repos/acme/web/contents/src/a.ts?ref=a1b2c3d" => text("base tip\n"),
        "repos/acme/web/contents/src/a.ts?ref=c1d2e3f" => text("merge base\n"),
        "repos/acme/web/contents/src/a.ts?ref=b1c2d3e" => text("head\n"),
        _ => text(""),
    });
    let input = contents_of(None, DiffChangeType::Change, "src/a.ts");
    let contents = github
        .api
        .get_pull_request_diff_file_contents(&context(), &input)
        .await
        .unwrap();
    assert_eq!(contents.old_contents, "merge base\n");
    assert_eq!(contents.new_contents, "head\n");
}

// GitHubPullRequestApi.test.ts:3616
#[tokio::test]
async fn reports_unusable_diff_revisions_as_a_structured_error() {
    let github = harness(|_| text("not-a-sha\tstill-not-a-sha\n"));
    let input = contents_of(Some("a1b2c3d"), DiffChangeType::Change, "src/a.ts");
    let error = github
        .api
        .get_pull_request_diff_file_contents(&context(), &input)
        .await
        .unwrap_err();
    let GitHubPullRequestApiError::DiffRevisionsUnavailable(error) = error else {
        panic!("expected unavailable revisions, got {error:?}");
    };
    assert_eq!(error.number, 7);
    assert_eq!(error.commit.as_deref(), Some("a1b2c3d"));
}

// GitHubPullRequestApi.test.ts:3642, :3668
#[tokio::test]
async fn tells_binary_contents_from_text_holding_a_replacement_character() {
    for (body, binary) in [
        (&b"binary\xffcontents"[..], true),
        ("before\u{fffd}after".as_bytes(), false),
    ] {
        let github = harness(move |call| {
            if call.path.contains("/contents/") {
                text(body)
            } else if call.path.contains("/compare/") {
                merge_base()
            } else {
                pull_request_refs()
            }
        });
        let input = contents_of(None, DiffChangeType::Deleted, "assets/logo.png");
        let result = github
            .api
            .get_pull_request_diff_file_contents(&context(), &input)
            .await;
        if binary {
            let Err(GitHubPullRequestApiError::DiffFileContentsUnavailable(error)) = result else {
                panic!("expected unreadable contents, got {result:?}");
            };
            assert_eq!(error.path, "assets/logo.png");
            assert_eq!(error.reason, "binary");
        } else {
            assert_eq!(result.unwrap().old_contents, "before\u{fffd}after");
        }
    }
}

// GitHubPullRequestApi.test.ts:4086
#[tokio::test]
async fn decodes_reviewers_labels_and_workflow_checks_from_one_detail_read() {
    let check = |workflow: &str, conclusion: &str| {
        json!({
            "__typename": "CheckRun",
            "name": "build",
            "status": "COMPLETED",
            "conclusion": conclusion,
            "startedAt": null,
            "completedAt": null,
            "detailsUrl": null,
            "checkSuite": { "workflowRun": {
                "event": "push",
                "runNumber": 1,
                "workflow": { "id": format!("W_{workflow}"), "name": workflow },
            } },
        })
    };
    let contexts = json!({
        "nodes": [check("linux", "SUCCESS"), check("windows", "FAILURE")],
        "pageInfo": { "hasNextPage": false, "endCursor": null },
    });
    let team = json!({
        "__typename": "Team",
        "slug": "maintainers",
        "combinedSlug": "octo/maintainers",
        "teamName": "Maintainers",
        "teamAvatarUrl": "https://avatars.githubusercontent.com/t/1",
    });
    let requests = json!([
        { "requestedReviewer": { "__typename": "User", "login": "reviewer", "name": null } },
        { "requestedReviewer": team },
    ]);
    let answer = core_response(json!({
        "baseRef": null,
        "reviewRequests": { "nodes": requests },
        "labels": { "nodes": [{ "name": "bug", "color": "ff0000", "description": "Something is broken" }] },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": contexts } } }] },
    }));
    let github = harness(move |_| ok(answer.clone()));
    let core = github
        .api
        .get_pull_request_detail(&context(), &pull_request())
        .await
        .unwrap();
    assert_eq!(github.calls().len(), 1);
    let detail = serde_json::to_value(&core.detail).unwrap();
    assert_eq!(detail["comparison"], serde_json::Value::Null);
    assert_eq!(detail["reviewRequestLogins"], json!(["reviewer"]));
    assert_eq!(detail["hasTeamReviewRequest"], true);
    assert_eq!(
        serde_json::to_value(&core.review_request_teams).unwrap(),
        json!([{
            "login": "octo/maintainers",
            "name": "Maintainers",
            "avatarUrl": "https://avatars.githubusercontent.com/t/1",
        }])
    );
    assert_eq!(
        detail["labels"],
        json!([{ "name": "bug", "color": "ff0000", "description": "Something is broken" }])
    );
    assert_eq!(detail["checks"].as_array().map(Vec::len), Some(2));
    assert_eq!(detail["checksState"], "failing");
}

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
    for part in [branches, overrides] {
        if let (Some(fields), Value::Object(part)) = (pull_request.as_object_mut(), part) {
            fields.extend(part);
        }
    }
    json!({ "data": { "repository": {
        "mergeCommitAllowed": true,
        "squashMergeAllowed": false,
        "rebaseMergeAllowed": true,
        "autoMergeAllowed": true,
        "viewerPermission": "WRITE",
        "pullRequest": pull_request,
    } } })
}

fn missing_pull_ref() -> Value {
    json!({
        "type": "NOT_FOUND",
        "message": "Could not resolve head ref 'refs/pull/7/head'.",
        "path": ["repository", "pullRequest", "baseRef", "compare"],
    })
}

fn refused_reviewer() -> Value {
    json!({
        "type": "FORBIDDEN",
        "message": "Resource not accessible by integration",
        "path": ["repository", "pullRequest", "reviewRequests", "nodes", 0, "requestedReviewer"],
    })
}

fn with_errors(errors: Vec<Value>) -> Value {
    let mut answer = core_response(json!({ "baseRef": { "compare": null } }));
    answer["errors"] = Value::Array(errors);
    answer
}

fn requested_reviewers(github: &Harness) -> Vec<Value> {
    github
        .variables_of("PullRequestCore")
        .into_iter()
        .map(|variables| variables["requestedReviewers"].clone())
        .collect()
}

// GitHubPullRequestApi.test.ts:4174
#[tokio::test]
async fn reads_a_pull_request_without_a_pull_ref_its_comparison_unknown() {
    for (refused, requested) in [
        (false, vec![json!(100)]),
        (true, vec![json!(100), json!(0)]),
    ] {
        let reads = AtomicUsize::new(0);
        let github = harness(move |_| {
            let mut errors = vec![missing_pull_ref()];
            if refused && reads.fetch_add(1, Ordering::SeqCst) == 0 {
                errors.push(refused_reviewer());
            }
            ok(with_errors(errors))
        });
        let core = github
            .api
            .get_pull_request_detail(&context(), &pull_request())
            .await
            .unwrap();
        let detail = serde_json::to_value(&core.detail).unwrap();
        assert_eq!(detail["number"], 7);
        assert_eq!(detail["comparison"], Value::Null);
        assert_eq!(requested_reviewers(&github), requested);
    }
}

// GitHubPullRequestApi.test.ts:4211, :4236
#[tokio::test]
async fn fails_a_missing_pull_ref_beside_another_error_and_a_missing_pull_request() {
    let checks = json!({
        "type": "FORBIDDEN",
        "message": "Resource not accessible by integration",
        "path": ["repository", "pullRequest", "commits", "nodes", 0, "commit", "statusCheckRollup"],
    });
    let beside = with_errors(vec![missing_pull_ref(), checks]);
    let mut missing = core_response(json!({}));
    missing["data"]["repository"]["pullRequest"] = Value::Null;
    missing["errors"] = json!([{
        "type": "NOT_FOUND",
        "message": "Could not resolve to a PullRequest with the number of 7.",
        "path": ["repository", "pullRequest"],
    }]);
    for (answer, tag, words) in [
        (
            beside,
            "GitHubApiResponseError",
            "Resource not accessible by integration (at repository.pullRequest.commits.nodes.0.commit.statusCheckRollup)",
        ),
        (
            missing,
            "GitHubApiNotFoundError",
            "Could not resolve to a PullRequest with the number of 7. (at repository.pullRequest)",
        ),
    ] {
        let github = harness(move |_| ok(answer.clone()));
        let error = github
            .api
            .get_pull_request_detail(&context(), &pull_request())
            .await
            .unwrap_err();
        assert_eq!(error.tag(), tag);
        assert!(format!("{error:?}").contains(words), "{error:?}");
    }
}

fn check_run(name: &str, conclusion: &str) -> Value {
    json!({
        "__typename": "CheckRun",
        "name": name,
        "status": "COMPLETED",
        "conclusion": conclusion,
        "startedAt": null,
        "completedAt": null,
        "detailsUrl": null,
        "checkSuite": { "workflowRun": null },
    })
}

fn check_commits(nodes: Vec<Value>) -> Value {
    json!({ "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
        "nodes": nodes,
        "pageInfo": { "hasNextPage": true, "endCursor": "c1" },
    } } } }] })
}

fn check_page(nodes: Vec<Value>, head: &str) -> Value {
    json!({ "data": { "repository": { "pullRequest": {
        "headRefOid": head,
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
            "nodes": nodes,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
        } } } }] },
    } } } })
}

/// Refuses the first reviewer read when `refused`, then answers the core and check pages.
fn checks(refused: bool, first: Value, later: Value) -> Harness {
    let reads = AtomicUsize::new(0);
    harness(move |call| {
        if call.operation_name == "PullRequestCheckContexts" {
            return ok(later.clone());
        }
        let mut answer = first.clone();
        if reads.fetch_add(1, Ordering::SeqCst) == 0 && refused {
            answer["errors"] = json!([refused_reviewer()]);
        }
        ok(answer)
    })
}

// GitHubPullRequestApi.test.ts:4266
#[tokio::test]
async fn continues_after_the_core_check_page_without_reading_it_twice() {
    for refused in [false, true] {
        let first = core_response(json!({
            "commits": check_commits(vec![check_run("first", "SUCCESS")]),
        }));
        let later = check_page(vec![check_run("last", "FAILURE")], "abc123");
        let github = checks(refused, first, later);
        let input = PullRequestInput {
            repository: format!("acme/refused-checks-{refused}"),
            ..pull_request()
        };
        let core = github
            .api
            .get_pull_request_detail(&context(), &input)
            .await
            .unwrap();
        let detail = serde_json::to_value(&core.detail).unwrap();
        assert_eq!(detail["reviewRequestLogins"], json!([]));
        assert!(core.review_request_teams.is_empty());
        assert_eq!(detail["hasTeamReviewRequest"], false);
        let mut names: Vec<&str> = detail["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|check| check["name"].as_str())
            .collect();
        names.sort_unstable();
        assert_eq!(names, vec!["first", "last"]);
        assert_eq!(detail["checksState"], "failing");
        assert!(!core.checks_truncated);
        let pages = github.variables_of("PullRequestCheckContexts");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["after"], "c1");
        assert_eq!(github.calls().len(), if refused { 3 } else { 2 });
        if refused {
            assert_eq!(requested_reviewers(&github), vec![json!(100), json!(0)]);
            github
                .api
                .get_pull_request_detail(&context(), &input)
                .await
                .unwrap();
            assert_eq!(requested_reviewers(&github).last(), Some(&json!(0)));
        }
    }
}

// GitHubPullRequestApi.test.ts:4330
#[tokio::test]
async fn refuses_to_combine_checks_from_different_head_revisions() {
    for refused in [false, true] {
        let first = core_response(json!({ "commits": check_commits(Vec::new()) }));
        let github = checks(refused, first, check_page(Vec::new(), "new-head"));
        let input = PullRequestInput {
            repository: format!("acme/head-changed-{refused}"),
            ..pull_request()
        };
        let error = github
            .api
            .get_pull_request_detail(&context(), &input)
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "GitHubPullRequestReadError");
    }
}

// GitHubPullRequestApi.test.ts:2565
#[tokio::test]
async fn uses_source_branch_access_in_both_permission_reads() {
    let reference = json!({ "id": "REF" });
    for (description, base, source, head_ref, detail_allows, action_allows) in [
        (
            "base-only write",
            "WRITE",
            Some("READ"),
            reference.clone(),
            false,
            false,
        ),
        (
            "source-only write",
            "READ",
            Some("WRITE"),
            reference.clone(),
            true,
            true,
        ),
        (
            "a deleted branch",
            "READ",
            Some("WRITE"),
            Value::Null,
            false,
            true,
        ),
        (
            "an unavailable source repository",
            "WRITE",
            None,
            reference.clone(),
            false,
            false,
        ),
    ] {
        let head = source.map_or(
            Value::Null,
            |permission| json!({ "nameWithOwner": "acme/web", "viewerPermission": permission }),
        );
        let mut answer = core_response(json!({ "headRepository": head, "headRef": head_ref }));
        answer["data"]["repository"]["viewerPermission"] = json!(base);
        let github = harness(move |_| ok(answer.clone()));
        let permissions = github
            .api
            .get_viewer_access(&context(), &pull_request(), false)
            .await
            .unwrap();
        assert_eq!(
            permissions.viewer_access.can_delete_branch == Some(true),
            action_allows,
            "{description}"
        );
        let core = github
            .api
            .get_pull_request_detail(&context(), &pull_request())
            .await
            .unwrap();
        assert_eq!(
            core.viewer_access.can_delete_branch == Some(true),
            detail_allows,
            "{description}"
        );
        assert_eq!(github.calls().len(), 2, "{description}");
    }
}
