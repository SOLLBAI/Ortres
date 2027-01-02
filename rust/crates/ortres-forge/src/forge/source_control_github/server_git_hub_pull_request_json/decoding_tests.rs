//! Cases of `gitHubPullRequestJson.test.ts` that run a whole decoder.

use pretty_assertions::assert_eq;
use serde::Deserialize;
use serde_json::{Value, json};

use super::RepositoryResult;
use super::rollup_states::{
    GitHubPullRequestCore, LenientRows, PullRequestCoreResult, PullRequestRows,
    to_pull_request_core, to_pull_request_rows,
};
use super::to_pull_request_activity_page::{
    ActivityPullRequest, GitHubReviewThreadPage, ReviewThreadsResult, review_thread_conversation,
    to_pull_request_activity_page, to_review_thread_page,
};
use super::to_review_thread_comments_page::{
    GitHubViewerPermissions, LabelCandidatesResult, RepositoryReferencesResult,
    ReviewThreadCommentsResult, ViewerPermissionsResult, reference_search_query, to_can_write,
    to_label_candidates, to_repository_references, to_review_thread_comments_page,
    to_viewer_permissions,
};

/// `base` with `overrides` replacing its keys.
fn with(mut base: Value, overrides: Value) -> Value {
    if let (Some(base), Value::Object(overrides)) = (base.as_object_mut(), overrides) {
        base.extend(overrides);
    }
    base
}

fn last_page() -> Value {
    json!({ "hasNextPage": false, "endCursor": null })
}

fn user(login: &str) -> Value {
    json!({ "__typename": "User", "login": login })
}

fn list(entries: Vec<Value>) -> PullRequestRows {
    let nodes: Vec<Value> = entries
        .into_iter()
        .map(|entry| {
            let row = json!({
                "number": 1, "title": "Add the pull requests page",
                "url": "https://github.com/pingdotgg/t3code/pull/1", "author": null,
                "assignees": { "nodes": [] }, "headRefName": "feat/page", "baseRefName": "main",
                "state": "OPEN", "isDraft": false, "mergeable": "UNKNOWN", "reviewDecision": null,
                "latestReviews": { "nodes": [] }, "createdAt": "2026-07-01T00:00:00Z",
                "updatedAt": "2026-07-02T00:00:00Z", "mergedAt": null,
                "repository": { "nameWithOwner": "pingdotgg/t3code" },
                "reviewRequests": { "nodes": [] }, "labels": { "nodes": [] },
                "commits": { "nodes": [] },
            });
            with(row, entry)
        })
        .collect();
    let rows =
        LenientRows::deserialize(json!({ "pageInfo": last_page(), "nodes": nodes })).unwrap();
    to_pull_request_rows(Some(&rows))
}

fn latest(reviews: &[(&str, &str, bool)]) -> Value {
    let nodes: Vec<Value> = reviews
        .iter()
        .map(|(login, state, minimized)| {
            json!({ "author": user(login), "state": state, "isMinimized": minimized })
        })
        .collect();
    json!({ "nodes": nodes })
}

#[test]
fn treats_a_merge_timestamp_as_merged_even_when_the_state_says_closed() {
    let page = list(vec![
        json!({ "state": "CLOSED", "mergedAt": "2026-07-03T00:00:00Z" }),
    ]);
    assert_eq!(page.rows[0].item.state, "merged");
}

#[test]
fn takes_the_verdict_from_the_latest_reviews_when_github_summarizes_none() {
    let page = list(vec![
        json!({ "latestReviews": latest(&[("macroscopeapp", "APPROVED", false)]) }),
        json!({
            "reviewDecision": "REVIEW_REQUIRED",
            "latestReviews": latest(&[
                ("octocat", "APPROVED", false),
                ("hubot", "CHANGES_REQUESTED", false),
            ]),
        }),
        json!({
            "reviewDecision": "APPROVED",
            "latestReviews": latest(&[("hubot", "CHANGES_REQUESTED", false)]),
        }),
        json!({ "latestReviews": latest(&[("octocat", "COMMENTED", false)]) }),
        json!({
            "latestReviews": latest(&[
                ("octocat", "APPROVED", false),
                ("drive-by", "CHANGES_REQUESTED", true),
            ]),
        }),
        json!({
            "reviewDecision": "REVIEW_REQUIRED",
            "latestReviews": latest(&[("octocat", "APPROVED", false)]),
        }),
    ]);
    let decisions: Vec<Option<&str>> = page
        .rows
        .iter()
        .map(|row| row.item.review_decision.as_deref())
        .collect();
    assert_eq!(
        decisions,
        [
            Some("approved"),
            Some("changes-requested"),
            Some("approved"),
            None,
            Some("approved"),
            // An approval short of the branch's required count keeps review required.
            Some("review-required"),
        ]
    );
}

#[test]
fn skips_malformed_entries_but_still_counts_them() {
    let page = list(vec![json!({}), json!({ "number": "not-a-number" })]);
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.raw_count, 2);
}

fn check(fields: Value) -> Value {
    let base = if fields["__typename"] == "StatusContext" {
        json!({
            "context": "", "state": "PENDING", "targetUrl": null,
            "createdAt": "2026-07-01T00:00:00Z", "description": null,
        })
    } else {
        json!({
            "__typename": "CheckRun", "name": "", "status": "COMPLETED", "conclusion": null,
            "startedAt": null, "completedAt": null, "detailsUrl": null,
            "checkSuite": { "workflowRun": null },
        })
    };
    with(base, fields)
}

fn in_workflow(fields: Value) -> Value {
    let name = fields["workflowName"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let pick = |key: &str, default: Value| fields.get(key).cloned().unwrap_or(default);
    let run = json!({
        "event": pick("event", json!("pull_request")),
        "runNumber": pick("runNumber", json!(95380)),
        "workflow": { "id": pick("workflowId", json!(format!("W_kwDORLtfbc4{name}"))), "name": name },
    });
    check(with(
        fields.clone(),
        json!({ "checkSuite": { "workflowRun": run } }),
    ))
}

fn detail_of(rollup: Vec<Value>, overrides: Value) -> GitHubPullRequestCore {
    let pull_request = json!({
        "number": 7, "title": "Detail", "url": "https://github.com/pingdotgg/t3code/pull/7",
        "body": "Body", "state": "OPEN", "isDraft": false, "mergeable": "MERGEABLE",
        "mergeStateStatus": "BLOCKED", "reviewDecision": null, "additions": 0, "deletions": 0,
        "changedFiles": 0, "createdAt": "2026-07-01T00:00:00Z",
        "updatedAt": "2026-07-05T00:00:00Z", "mergedAt": null, "mergeCommit": null,
    });
    let branches = json!({
        "mergedBy": null, "closedAt": null, "headRefName": "feat/detail", "baseRefName": "main",
        "headRefOid": "abc123", "isCrossRepository": false, "maintainerCanModify": true,
        "headRepositoryOwner": null, "headRepository": null, "headRef": null, "author": null,
        "autoMergeRequest": null, "viewerCanUpdate": true, "viewerDidAuthor": false,
        "viewerCanUpdateBranch": false, "baseRef": null, "reviewRequests": { "nodes": [] },
        "labels": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
            "nodes": rollup, "pageInfo": last_page(),
        } } } }] },
    });
    let pull_request = with(pull_request, branches);
    let result = PullRequestCoreResult::deserialize(json!({ "repository": {
        "mergeCommitAllowed": true, "squashMergeAllowed": true, "rebaseMergeAllowed": true,
        "autoMergeAllowed": true, "viewerPermission": "WRITE",
        "pullRequest": with(pull_request, overrides),
    } }))
    .unwrap();
    to_pull_request_core(&result).unwrap()
}

fn checks_of(core: &GitHubPullRequestCore) -> Vec<(&str, &str)> {
    core.detail
        .checks
        .iter()
        .map(|check| (check.name.as_str(), check.status.as_str()))
        .collect()
}

fn checks_state(core: &GitHubPullRequestCore) -> Option<&str> {
    core.detail.list_item.checks_state.as_deref()
}

#[test]
fn lets_only_the_author_of_an_open_personal_fork_change_maintainer_edits() {
    for (overrides, allowed) in [
        (json!({}), true),
        (json!({ "viewerDidAuthor": false }), false),
        (json!({ "isCrossRepository": false }), false),
        (json!({ "state": "CLOSED" }), false),
        (
            json!({ "headRepositoryOwner": { "__typename": "Organization", "login": "team" } }),
            false,
        ),
        (json!({ "headRepository": null }), false),
    ] {
        let base = json!({
            "maintainerCanModify": false, "isCrossRepository": true, "viewerDidAuthor": true,
            "headRepositoryOwner": { "__typename": "User", "login": "octocat" },
            "headRepository": { "nameWithOwner": "octocat/t3code", "viewerPermission": "ADMIN" },
            "headRef": { "id": "REF_7" },
        });
        let core = detail_of(vec![], with(base, overrides.clone()));
        assert!(!core.maintainer_can_modify);
        assert_eq!(core.can_edit_maintainer_edits, allowed, "{overrides}");
    }
}

#[test]
fn keeps_a_workflow_waiting_for_approval_out_of_the_passing_state() {
    let core = detail_of(
        vec![
            check(json!({ "name": "build", "conclusion": "SUCCESS" })),
            check(json!({ "name": "contributor tests", "conclusion": "ACTION_REQUIRED" })),
        ],
        json!({}),
    );
    assert_eq!(
        checks_of(&core),
        [
            ("build", "success"),
            ("contributor tests", "action-required")
        ]
    );
    assert_eq!(checks_state(&core), Some("pending"));
}

#[test]
fn reads_the_merge_commit_auto_merge_and_queue_removal() {
    let merged = detail_of(
        vec![],
        json!({
            "state": "MERGED", "mergedAt": "2026-07-05T00:00:00Z",
            "mergeCommit": { "oid": "3b2f958603a51d8c42c4ede02eee7b8cb310b2d9" },
            "mergedBy": {
                "__typename": "User", "login": "octocat",
                "avatarUrl": "https://avatars.githubusercontent.com/u/1", "name": "Octo Cat",
            },
        }),
    );
    assert_eq!(merged.detail.list_item.state, "merged");
    assert_eq!(
        merged.merge_commit_sha.as_deref(),
        Some("3b2f958603a51d8c42c4ede02eee7b8cb310b2d9")
    );
    let by = merged.merged_by.unwrap();
    assert_eq!(
        (by.login.as_str(), by.name.as_deref()),
        ("octocat", Some("Octo Cat"))
    );

    let armed = detail_of(
        vec![],
        json!({ "autoMergeRequest": { "mergeMethod": "SQUASH" } }),
    );
    assert_eq!(armed.detail.auto_merge_enabled, Some(true));
    assert_eq!(armed.detail.auto_merge_method.as_deref(), Some("squash"));
    let off = detail_of(vec![], json!({ "autoMergeRequest": null }));
    assert_eq!(off.detail.auto_merge_enabled, Some(false));

    let queued = detail_of(
        vec![],
        json!({
            "autoMergeRequest": null,
            "isInMergeQueue": true,
            "mergeQueueEntry": { "state": "AWAITING_CHECKS", "position": 1 },
        }),
    );
    assert_eq!(queued.detail.auto_merge_enabled, Some(true));
    let entry = queued.detail.merge_queue.unwrap();
    assert_eq!(
        (entry.state.as_str(), entry.position),
        ("awaiting-checks", 1)
    );
    let stale = detail_of(
        vec![],
        json!({
            "isInMergeQueue": false,
            "mergeQueueEntry": { "state": "QUEUED", "position": 2 },
        }),
    );
    assert!(stale.detail.merge_queue.is_none());

    let removed = detail_of(
        vec![],
        json!({ "mergeQueueRemovals": { "nodes": [{
            "__typename": "RemovedFromMergeQueueEvent", "id": "RMQE_1",
            "createdAt": "2026-07-05T00:00:00Z", "reason": "Required status checks failed",
        }] } }),
    );
    let removal = removed.merge_queue_removal.unwrap();
    assert_eq!(removal.id, "RMQE_1");
    assert_eq!(removal.removed_at, "2026-07-05T00:00:00Z");
    assert_eq!(
        removal.reason.as_deref(),
        Some("Required status checks failed")
    );
    let empty = detail_of(vec![], json!({ "mergeQueueRemovals": { "nodes": [] } }));
    assert!(empty.merge_queue_removal.is_none());
    assert!(detail_of(vec![], json!({})).merge_queue_removal.is_none());
}

#[test]
fn shows_a_re_running_check_once() {
    let run = |status: &str, conclusion: Value, started: &str, completed: &str| {
        in_workflow(json!({
            "name": "Prepare PR size config", "workflowName": "PR Size", "status": status,
            "conclusion": conclusion, "startedAt": started, "completedAt": completed,
        }))
    };
    let core = detail_of(
        vec![
            run(
                "COMPLETED",
                json!("SUCCESS"),
                "2026-08-11T16:06:20Z",
                "2026-08-11T16:06:25Z",
            ),
            run(
                "IN_PROGRESS",
                Value::Null,
                "2026-08-11T17:01:04Z",
                "0001-01-01T00:00:00Z",
            ),
        ],
        json!({}),
    );
    assert_eq!(checks_of(&core), [("Prepare PR size config", "pending")]);
    assert_eq!(checks_state(&core), Some("pending"));
}

#[test]
fn keeps_a_check_pending_while_another_run_of_it_is_still_going() {
    let finished = json!({
        "name": "check", "workflowName": "Checks", "status": "COMPLETED", "conclusion": "SUCCESS",
        "startedAt": "2026-10-08T04:06:10Z", "completedAt": "2026-10-08T04:18:58Z",
    });
    let running = with(
        finished.clone(),
        json!({
            "status": "IN_PROGRESS", "conclusion": null, "startedAt": "2026-10-08T04:06:13Z",
            "completedAt": "0001-01-01T00:00:00Z",
        }),
    );
    let queued = with(
        running.clone(),
        json!({ "status": "QUEUED", "startedAt": "0001-01-01T00:00:00Z" }),
    );
    for rollup in [
        [&finished, &running],
        [&running, &finished],
        [&finished, &queued],
        [&queued, &finished],
    ] {
        let core = detail_of(
            rollup
                .iter()
                .map(|run| in_workflow((*run).clone()))
                .collect(),
            json!({}),
        );
        assert_eq!(checks_of(&core), [("check", "pending")]);
        assert_eq!(checks_state(&core), Some("pending"));
    }
}

#[test]
fn drops_a_cancelled_check_superseded_by_a_newer_run() {
    let superseded = json!({
        "workflowName": "CI", "workflowId": "W_kwDORLtfbc4N00ni", "runNumber": 95379,
        "status": "COMPLETED", "startedAt": "2026-10-30T10:00:00Z",
        "completedAt": "2026-10-30T10:00:05Z", "conclusion": "CANCELLED",
    });
    let replacement = json!({
        "workflowName": "CI", "workflowId": "W_kwDORLtfbc4N00ni", "runNumber": 95380,
        "status": "COMPLETED", "conclusion": "SUCCESS", "startedAt": "2026-10-30T10:00:10Z",
        "completedAt": "2026-10-30T10:05:00Z",
    });
    let named = |base: &Value, name: &str| in_workflow(with(base.clone(), json!({ "name": name })));
    let core = detail_of(
        vec![
            named(&superseded, "check"),
            named(
                &superseded,
                "web browser tests (runner ${{ matrix.slice }} of 6)",
            ),
            named(&replacement, "check"),
            named(&replacement, "web browser tests (runner 1 of 6)"),
            named(&replacement, "web browser tests (runner 2 of 6)"),
        ],
        json!({}),
    );
    assert_eq!(
        checks_of(&core),
        [
            ("check", "success"),
            ("web browser tests (runner 1 of 6)", "success"),
            ("web browser tests (runner 2 of 6)", "success"),
        ]
    );
    assert_eq!(checks_state(&core), Some("passing"));
}

#[test]
fn keeps_a_cancelled_check_when_the_newer_run_is_another_workflow() {
    let core = detail_of(
        vec![
            in_workflow(json!({
                "name": "test", "workflowName": "CI", "workflowId": "W_kwDORLtfbc4N00ni",
                "runNumber": 95379, "conclusion": "CANCELLED",
            })),
            in_workflow(json!({
                "name": "lint", "workflowName": "CI", "workflowId": "W_kwDORLtfbc4ToKTh",
                "runNumber": 95380, "conclusion": "SUCCESS",
            })),
        ],
        json!({}),
    );
    assert!(checks_of(&core).contains(&("test", "cancelled")));
    assert_eq!(checks_state(&core), Some("failing"));
}

#[test]
fn drops_a_required_cancelled_check_once_a_newer_run_reports_it() {
    let run = |number: u64, conclusion: &str, started: &str, completed: &str| {
        in_workflow(json!({
            "name": "test", "workflowName": "CI", "runNumber": number, "conclusion": conclusion,
            "isRequired": true, "startedAt": started, "completedAt": completed,
        }))
    };
    let core = detail_of(
        vec![
            run(
                41,
                "CANCELLED",
                "2026-10-30T10:00:00Z",
                "2026-10-30T10:09:00Z",
            ),
            run(
                42,
                "SUCCESS",
                "2026-10-30T10:01:00Z",
                "2026-10-30T10:05:00Z",
            ),
        ],
        json!({}),
    );
    assert_eq!(checks_of(&core), [("test", "success")]);
    assert_eq!(checks_state(&core), Some("passing"));
}

#[test]
fn keeps_an_older_runs_check_when_the_newer_run_cannot_replace_it() {
    for (older, newer, conclusion, required, status) in [
        ("push", "push", "CANCELLED", false, "cancelled"),
        (
            "pull_request",
            "pull_request_target",
            "CANCELLED",
            false,
            "cancelled",
        ),
        ("pull_request", "pull_request", "FAILURE", false, "failure"),
        (
            "pull_request",
            "pull_request",
            "CANCELLED",
            true,
            "cancelled",
        ),
    ] {
        let core = detail_of(
            vec![
                in_workflow(json!({
                    "name": "test (packages/shared)", "workflowName": "CI", "event": older,
                    "runNumber": 41, "conclusion": conclusion, "isRequired": required,
                })),
                in_workflow(json!({
                    "name": "test (apps/server)", "workflowName": "CI", "event": newer,
                    "runNumber": 42, "conclusion": "SUCCESS",
                })),
            ],
            json!({}),
        );
        assert!(checks_of(&core).contains(&("test (packages/shared)", status)));
        assert_eq!(checks_state(&core), Some("failing"));
    }
}

fn activity(comments: Vec<Value>, reviews: Vec<Value>) -> Vec<(String, String)> {
    let remark = |url: &str, raw: Value| {
        with(
            json!({
                "lastEditedAt": null, "url": url, "isMinimized": false, "author": null,
                "submittedAt": null,
            }),
            raw,
        )
    };
    let result = RepositoryResult::<ActivityPullRequest>::deserialize(json!({ "repository": {
        "pullRequest": {
            "author": null,
            "comments": { "pageInfo": last_page(), "nodes": comments
                .into_iter().map(|c| remark("https://github.com/c", c)).collect::<Vec<_>>() },
            "reviews": { "pageInfo": last_page(), "nodes": reviews
                .into_iter().map(|r| remark("https://github.com/r", r)).collect::<Vec<_>>() },
            "commits": { "nodes": [] },
        },
    } }))
    .unwrap();
    let mut remarks = to_pull_request_activity_page(&result).unwrap().remarks;
    remarks.sort_by(|left, right| left.created_at.cmp(&right.created_at));
    remarks
        .into_iter()
        .map(|remark| (remark.id, remark.review_state.unwrap_or_default()))
        .collect()
}

fn ids(remarks: &[(String, String)]) -> Vec<&str> {
    remarks.iter().map(|(id, _)| id.as_str()).collect()
}

fn comment_c1() -> Value {
    json!({ "id": "c1", "body": "second", "createdAt": "2026-07-04T00:00:00Z" })
}

fn review(id: &str, body: &str, state: &str, at: &str) -> Value {
    json!({ "id": id, "body": body, "state": state, "submittedAt": at })
}

#[test]
fn merges_reviews_with_comments_in_time_order_and_keeps_a_bodyless_approval() {
    let remarks = activity(
        vec![comment_c1()],
        vec![
            review("r1", "first", "CHANGES_REQUESTED", "2026-07-03T00:00:00Z"),
            review("r2", "   ", "APPROVED", "2026-07-06T00:00:00Z"),
        ],
    );
    assert_eq!(ids(&remarks), ["r1", "c1", "r2"]);
    assert_eq!(remarks[2].1, "APPROVED");
}

#[test]
fn drops_the_bodyless_review_github_opens_to_hold_line_comments() {
    let remarks = activity(
        vec![comment_c1()],
        vec![
            review("r4", "", "COMMENTED", "2026-07-07T00:00:00Z"),
            review("r5", "Looks good.", "COMMENTED", "2026-07-08T00:00:00Z"),
        ],
    );
    assert_eq!(ids(&remarks), ["c1", "r5"]);
}

#[test]
fn leaves_out_the_comments_and_reviews_a_maintainer_hid() {
    let hidden = |value: Value| with(value, json!({ "isMinimized": true }));
    let remarks = activity(
        vec![
            json!({ "id": "c1", "body": "kept", "createdAt": "2026-07-04T00:00:00Z" }),
            hidden(json!({ "id": "c2", "body": "spam", "createdAt": "2026-07-05T00:00:00Z" })),
        ],
        vec![
            hidden(review(
                "r1",
                "spam",
                "CHANGES_REQUESTED",
                "2026-07-03T00:00:00Z",
            )),
            review("r2", "", "APPROVED", "2026-07-06T00:00:00Z"),
        ],
    );
    assert_eq!(ids(&remarks), ["c1", "r2"]);
}

#[test]
fn keeps_a_bodyless_verdict_review_which_is_the_event_itself() {
    for state in ["APPROVED", "CHANGES_REQUESTED", "DISMISSED"] {
        let remarks = activity(
            vec![comment_c1()],
            vec![review("r6", "", state, "2026-07-07T00:00:00Z")],
        );
        assert!(ids(&remarks).contains(&"r6"), "{state}");
    }
}

fn remark(raw: Value) -> Value {
    let base = json!({
        "body": "", "lastEditedAt": null, "isMinimized": false,
        "url": "https://github.com/acme/web/pull/1#discussion", "pullRequestReview": null,
        "author": null, "reactionGroups": [],
    });
    with(base, raw)
}

fn thread(raw: Value, comments: Vec<Value>) -> Value {
    let comments: Vec<Value> = comments.into_iter().map(remark).collect();
    let base = json!({
        "isResolved": false, "isOutdated": false, "line": null, "diffSide": "RIGHT",
        "comments": { "totalCount": comments.len(), "pageInfo": last_page(), "nodes": comments },
    });
    with(base, raw)
}

fn threads_page(viewer: &str, threads: Vec<Value>, pull_request: Value) -> GitHubReviewThreadPage {
    let base = json!({
        "viewerCanUpdate": true, "viewerDidAuthor": false,
        "reviewThreads": { "totalCount": threads.len(), "pageInfo": last_page(), "nodes": threads },
    });
    let result = ReviewThreadsResult::deserialize(json!({
        "viewer": { "login": viewer },
        "repository": { "pullRequest": with(base, pull_request) },
    }))
    .unwrap();
    to_review_thread_page(&result).unwrap()
}

fn said(id: &str, body: &str) -> Value {
    json!({ "id": id, "body": body, "createdAt": "2026-07-01T00:00:00Z" })
}

#[test]
fn lists_a_requested_team_apart_from_a_user_who_shares_its_slug() {
    let avatar = "https://avatars.githubusercontent.com/t/6692390?s=400&v=4";
    let page = threads_page(
        "viewer",
        vec![],
        json!({
            "reviewRequests": { "nodes": [{ "requestedReviewer": {
                "__typename": "Team", "combinedSlug": "pingdotgg/ping-devs",
                "teamName": "Ping Devs", "teamAvatarUrl": avatar,
            } }] },
            "latestReviews": { "nodes": [{ "author": {
                "__typename": "User", "login": "ping-devs", "avatarUrl": "https://avatars/u.png",
            } }] },
        }),
    );
    let reviewers: Vec<_> = page
        .reviewers
        .iter()
        .map(|r| (r.login.as_str(), r.name.as_deref(), r.avatar_url.as_deref()))
        .collect();
    assert_eq!(
        reviewers,
        [
            ("pingdotgg/ping-devs", Some("Ping Devs"), Some(avatar)),
            ("ping-devs", None, Some("https://avatars/u.png")),
        ]
    );
}

#[test]
fn keeps_the_conversation_when_a_reviewer_has_neither_a_login_nor_a_team_slug() {
    let page = threads_page(
        "viewer",
        vec![],
        json!({ "reviewRequests": { "nodes": [
            { "requestedReviewer": { "__typename": "Mannequin" } },
            { "requestedReviewer": {
                "__typename": "User", "login": "julius", "avatarUrl": "https://avatars/j.png",
            } },
        ] } }),
    );
    assert_eq!(page.reviewers.len(), 1);
    assert_eq!(page.reviewers[0].login, "julius");
    assert_eq!(page.reviewers[0].name, None);
}

#[test]
fn carries_resolved_threads_and_every_reply_into_the_conversation() {
    let review_url = "https://github.com/acme/web/pull/1#pullrequestreview-9";
    let page = threads_page(
        "viewer",
        vec![
            thread(
                json!({ "id": "PRRT_a", "path": "apps/server/src/ws.ts" }),
                vec![
                    said("t1", "fix this"),
                    with(
                        said("t2", "fixed"),
                        json!({ "pullRequestReview": { "url": review_url } }),
                    ),
                ],
            ),
            thread(
                json!({ "id": "PRRT_b", "path": "apps/web/src/main.tsx", "isResolved": true }),
                vec![said("t3", "done")],
            ),
        ],
        json!({}),
    );
    let threads: Vec<_> = page.threads.iter().map(|e| e.thread.clone()).collect();
    let conversation = review_thread_conversation(&threads);
    let ids: Vec<_> = conversation.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["t1", "t2", "t3"]);
    assert_eq!(conversation[0].kind, "review-comment");
    assert_eq!(
        conversation[0].path.as_deref(),
        Some("apps/server/src/ws.ts")
    );
    let urls: Vec<_> = page.threads[0]
        .thread
        .comments
        .iter()
        .map(|c| c.review_url.as_deref())
        .collect();
    assert_eq!(urls, [None, Some(review_url)]);
}

#[test]
fn leaves_out_hidden_thread_comments_and_a_thread_with_none_left() {
    let hidden = |id: &str| with(said(id, ""), json!({ "isMinimized": true }));
    let page = threads_page(
        "viewer",
        vec![
            thread(
                json!({ "id": "PRRT_hidden_root", "path": "apps/server/src/ws.ts" }),
                vec![hidden("t1"), said("t2", "")],
            ),
            thread(
                json!({ "id": "PRRT_all_hidden", "path": "apps/web/src/main.tsx" }),
                vec![hidden("t3")],
            ),
        ],
        json!({}),
    );
    assert_eq!(page.threads.len(), 1);
    assert_eq!(page.threads[0].thread.id, "PRRT_hidden_root");
    assert_eq!(page.threads[0].comment_count, 1);
    assert_eq!(page.threads[0].thread.comments[0].id, "t2");
}

#[test]
fn reads_what_the_viewer_may_do_off_the_conversation_read() {
    let denied = threads_page(
        "viewer",
        vec![],
        json!({ "viewerCanUpdate": false, "viewerDidAuthor": false }),
    );
    assert_eq!(
        (denied.viewer.can_update, denied.viewer.did_author),
        (false, false)
    );
    let allowed = threads_page("viewer", vec![], json!({}));
    assert_eq!(
        (allowed.viewer.can_update, allowed.viewer.did_author),
        (true, false)
    );
}

#[test]
fn anchors_a_thread_to_its_line_and_side_keeping_the_whole_conversation() {
    let comment = |id: &str, body: &str| {
        with(
            said(id, body),
            json!({
                "author": {
                    "__typename": "User", "login": "bilal", "avatarUrl": "https://avatars/b.png",
                },
                "url": format!("https://github.com/acme/web/pull/1#discussion_r{id}"),
            }),
        )
    };
    let page = threads_page(
        "viewer",
        vec![
            thread(
                json!({ "id": "PRRT_1", "path": "src/a.ts", "line": 42, "diffSide": "LEFT" }),
                vec![
                    with(
                        comment("c1", "first"),
                        json!({ "lastEditedAt": "2026-07-02T00:00:00Z" }),
                    ),
                    comment("c2", "second"),
                ],
            ),
            thread(
                json!({ "id": "PRRT_2", "path": "src/a.ts", "isResolved": true, "isOutdated": true }),
                vec![comment("c3", "stale")],
            ),
        ],
        json!({}),
    );
    let first = &page.threads[0].thread;
    assert_eq!((first.line, first.side.as_str()), (Some(42), "left"));
    assert!(!first.is_resolved && !first.is_outdated);
    let comments: Vec<_> = first
        .comments
        .iter()
        .map(|c| (c.id.as_str(), c.body.as_str(), c.edited_at.as_deref()))
        .collect();
    assert_eq!(
        comments,
        [
            ("c1", "first", Some("2026-07-02T00:00:00Z")),
            ("c2", "second", None)
        ]
    );
    assert_eq!(
        first.comments[0].url.as_deref(),
        Some("https://github.com/acme/web/pull/1#discussion_rc1")
    );
    assert_eq!(first.comments[0].reactions, Some(vec![]));
    let second = &page.threads[1].thread;
    assert_eq!(second.line, None);
    assert!(second.is_outdated && second.is_resolved);
}

#[test]
fn reads_edit_times_without_using_reaction_updates() {
    let at = "2026-10-02T12:06:00Z";
    let page = threads_page(
        "viewer",
        vec![],
        json!({
            "comments": { "nodes": [
                { "id": "edited", "lastEditedAt": at },
                { "id": "reaction-only", "lastEditedAt": null, "updatedAt": at },
            ] },
            "reviews": { "nodes": [{ "id": "review", "lastEditedAt": at }] },
        }),
    );
    let mut edited: Vec<_> = page.edited_at_by_id.iter().collect();
    edited.sort();
    assert_eq!(
        edited,
        [
            (&"edited".to_owned(), &at.to_owned()),
            (&"review".to_owned(), &at.to_owned())
        ]
    );
}

#[test]
fn leaves_the_viewer_out_of_the_reaction_actors_but_still_counts_them() {
    let page = threads_page(
        "Bilal",
        vec![],
        json!({ "reactionGroups": [{
            "content": "HEART", "viewerHasReacted": true,
            "reactors": { "totalCount": 2, "nodes": [{ "login": "bilal" }, { "login": "julius" }] },
        }] }),
    );
    let reaction = &page.reactions[0];
    assert_eq!((reaction.content.as_str(), reaction.count), ("heart", 2));
    assert_eq!(reaction.actors, ["julius"]);
    assert!(reaction.viewer_has_reacted);
}

#[test]
fn ends_a_thread_walk_on_the_last_page() {
    let result = ReviewThreadCommentsResult::deserialize(json!({
        "viewer": { "login": "viewer" },
        "repository": { "pullRequest": { "id": "PR_1" } },
        "node": {
            "__typename": "PullRequestReviewThread",
            "pullRequest": { "id": "PR_1" },
            "comments": {
                "pageInfo": { "hasNextPage": false, "endCursor": "Y3Vyc29yOjk" },
                "nodes": [
                    remark(with(said("t8", "spam"), json!({ "isMinimized": true }))),
                    remark(said("t9", "last")),
                ],
            },
        },
    }))
    .unwrap();
    let page = to_review_thread_comments_page(&result);
    assert_eq!(page.comments.len(), 1);
    assert_eq!(page.comments[0].id, "t9");
    assert_eq!(page.hidden_count, 1);
    assert_eq!(page.next_cursor, None);
}

fn permissions(repository: Value) -> Result<GitHubViewerPermissions, serde_json::Error> {
    let result = ViewerPermissionsResult::deserialize(json!({ "repository": repository }))?;
    Ok(to_viewer_permissions(&result).unwrap())
}

fn repository(extra: Value) -> Value {
    with(
        json!({
            "mergeCommitAllowed": true, "squashMergeAllowed": false, "rebaseMergeAllowed": true,
            "autoMergeAllowed": true, "viewerPermission": null, "pullRequest": null,
        }),
        extra,
    )
}

#[test]
fn fails_rather_than_defaulting_open_when_a_setting_is_missing() {
    assert!(permissions(json!({ "pullRequest": null, "mergeCommitAllowed": true })).is_err());
}

#[test]
fn counts_the_roles_that_can_push_as_write_and_a_github_app_as_both() {
    for permission in ["ADMIN", "MAINTAIN", "WRITE", "TRIAGE", "READ", "NONE"] {
        let access = permissions(repository(json!({ "viewerPermission": permission }))).unwrap();
        assert_eq!(
            access.viewer_access.can_write,
            matches!(permission, "ADMIN" | "MAINTAIN" | "WRITE"),
            "{permission}"
        );
    }
    assert!(!to_can_write(None));
    let app = permissions(repository(json!({}))).unwrap();
    assert!(app.viewer_access.can_write && app.viewer_access.can_triage);
}

#[test]
fn reads_viewer_permissions_and_silence_as_permission_but_not_authorship() {
    let passer_by = permissions(repository(json!({
        "viewerPermission": "READ",
        "pullRequest": { "viewerCanUpdate": false, "viewerDidAuthor": false, "headRepository": null },
    })))
    .unwrap();
    let merge = passer_by.repository_access.merge_capabilities;
    assert_eq!(
        (merge.merge, merge.squash, merge.rebase),
        (true, false, true)
    );
    assert!(passer_by.repository_access.auto_merge_allowed);
    let access = passer_by.viewer_access;
    assert_eq!(
        (access.can_write, access.can_triage, access.can_update),
        (false, false, false)
    );
    assert_eq!(
        (access.did_author, access.can_delete_branch),
        (false, Some(false))
    );

    let silent = permissions(repository(json!({ "viewerPermission": "READ" }))).unwrap();
    let access = silent.viewer_access;
    assert_eq!(
        (access.can_write, access.can_update, access.did_author),
        (false, true, false)
    );
    assert_eq!(access.can_delete_branch, Some(false));
}

#[test]
fn keeps_a_worn_label_the_repository_no_longer_defines_in_front() {
    let result = LabelCandidatesResult::deserialize(json!({ "repository": {
        "labels": { "pageInfo": { "hasNextPage": false }, "nodes": [
            { "name": "bug", "color": "d73a4a", "description": null },
        ] },
        "pullRequest": { "labels": { "nodes": [{ "name": "legacy" }] } },
    } }))
    .unwrap();
    let list = to_label_candidates(&result).unwrap();
    let labels: Vec<_> = list
        .candidates
        .iter()
        .map(|label| (label.name.as_str(), label.is_applied))
        .collect();
    assert_eq!(labels, [("legacy", true), ("bug", false)]);
}

#[test]
fn searches_repository_references_as_github_reads_them() {
    for (query, expected) in [
        (None, "repo:o/r sort:updated-desc"),
        (Some("12"), "repo:o/r sort:updated-desc"),
        (
            Some("say \"hi\""),
            "repo:o/r in:title \"say \\\"hi\\\"\" sort:updated-desc",
        ),
    ] {
        assert_eq!(reference_search_query("o/r", query), expected);
    }
}

#[test]
fn puts_the_exact_reference_first_and_maps_states() {
    let result = RepositoryReferencesResult::deserialize(json!({
        "search": { "pageInfo": { "hasNextPage": true }, "nodes": [
            { "__typename": "PullRequest", "number": 3, "title": "Merged", "pullRequestState": "MERGED" },
            { "__typename": "Issue", "number": 2, "title": "Closed", "issueState": "CLOSED" },
            null,
        ] },
        "repository": { "issueOrPullRequest": {
            "__typename": "Issue", "number": 1, "title": "Exact", "issueState": "OPEN",
        } },
    }))
    .unwrap();
    let references = to_repository_references(&result);
    let items: Vec<_> = references
        .items
        .iter()
        .map(|i| (i.reference.as_str(), i.kind.as_str(), i.state.as_str()))
        .collect();
    assert_eq!(
        items,
        [
            ("#1", "issue", "open"),
            ("#3", "change-request", "merged"),
            ("#2", "issue", "closed"),
        ]
    );
    assert!(references.truncated);
}
