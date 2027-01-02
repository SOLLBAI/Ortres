#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::test_support::{context, harness, ok, pull_request, route, text};
use super::super::*;
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestReactionContent;

// GitHubPullRequestApi.test.ts:3906
#[tokio::test]
async fn confirms_a_subject_belongs_to_the_pull_request_then_reacts_to_it() {
    let github = harness(route(vec![(
        "PullRequestSubject",
        json!({ "data": {
            "repository": { "pullRequest": { "id": "PR_kwDOA" } },
            "node": { "__typename": "IssueComment", "id": "IC_1", "pullRequest": { "id": "PR_kwDOA" } },
        } }),
    )]));
    github
        .api
        .set_reaction(
            &context(),
            &pull_request(),
            Some("IC_1"),
            PullRequestReactionContent::Heart,
            true,
        )
        .await
        .unwrap();
    assert_eq!(github.calls().len(), 2);
    assert_eq!(
        github.variables_of("PullRequestSubject"),
        vec![json!({ "owner": "acme", "name": "web", "number": 7, "subjectId": "IC_1" })]
    );
    assert_eq!(
        github.variables_of("addReaction("),
        vec![json!({ "subjectId": "IC_1", "content": "HEART" })]
    );
}

// GitHubPullRequestApi.test.ts:3930
#[tokio::test]
async fn refuses_a_subject_that_belongs_to_a_different_pull_request() {
    let github = harness(|_| {
        ok(json!({ "data": {
            "repository": { "pullRequest": { "id": "PR_thisOne" } },
            "node": {
                "__typename": "IssueComment",
                "id": "IC_99",
                "pullRequest": { "id": "PR_someOtherOne" },
            },
        } }))
    });
    let error = github
        .api
        .set_reaction(
            &context(),
            &pull_request(),
            Some("IC_99"),
            PullRequestReactionContent::Heart,
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "GitHubSubjectScopeError");
    assert_eq!(github.calls().len(), 1);
}

// GitHubPullRequestApi.test.ts:3971
#[tokio::test]
async fn refuses_to_write_to_a_review_thread_from_another_pull_request() {
    for (mutation, resolved) in [
        ("AddReviewThreadReply", None),
        ("ResolveReviewThread", Some(true)),
        ("UnresolveReviewThread", Some(false)),
    ] {
        let github = harness(route(vec![(
            "PullRequestSubject",
            json!({ "data": {
                "repository": { "pullRequest": { "id": "PR_thisOne" } },
                "node": {
                    "__typename": "PullRequestReviewThread",
                    "id": "PRRT_other",
                    "threadPullRequest": { "id": "PR_someOtherOne" },
                },
            } }),
        )]));
        let context = context();
        let input = pull_request();
        let api = &github.api;
        let result = match resolved {
            Some(resolved) => {
                api.set_review_thread_resolution(&context, &input, "PRRT_other", resolved)
                    .await
            }
            None => {
                api.reply_to_review_thread(&context, &input, "PRRT_other", "hello")
                    .await
            }
        };
        assert_eq!(result.unwrap_err().tag(), "GitHubSubjectScopeError");
        assert!(github.variables_of(mutation).is_empty(), "{mutation}");
    }
}

fn viewed_page(files: Value, has_next: bool, cursor: &str) -> Value {
    json!({ "data": { "repository": { "pullRequest": { "files": {
        "pageInfo": { "hasNextPage": has_next, "endCursor": cursor },
        "nodes": files,
    } } } } })
}

// GitHubPullRequestApi.test.ts:4778
#[tokio::test]
async fn reads_every_page_of_viewed_files() {
    let github = harness(|call| {
        let index = match call.variables["after"].as_str() {
            None => 0,
            Some("cursor-0") => 1,
            Some(_) => 2,
        };
        let files = json!([
            { "path": format!("src/file{index}.ts"), "viewerViewedState": "VIEWED" },
            { "path": format!("src/other{index}.ts"), "viewerViewedState": "UNVIEWED" },
        ]);
        ok(viewed_page(files, index < 2, &format!("cursor-{index}")))
    });
    let viewed = github
        .api
        .get_pull_request_files_viewed(&context(), &pull_request())
        .await
        .unwrap();
    assert_eq!(github.calls().len(), 3);
    assert!(!viewed.truncated);
    let files: Vec<(String, String)> = viewed
        .files
        .into_iter()
        .map(|file| (file.path, file.state))
        .collect();
    let expected: Vec<(String, String)> = (0..3)
        .flat_map(|index| {
            [
                (format!("src/file{index}.ts"), "viewed".to_string()),
                (format!("src/other{index}.ts"), "unviewed".to_string()),
            ]
        })
        .collect();
    assert_eq!(files, expected);
}

// GitHubPullRequestApi.test.ts:4831
#[tokio::test]
async fn stops_paging_viewed_files_rather_than_following_a_change_without_end() {
    let file = json!([{ "path": "src/file.ts", "viewerViewedState": "VIEWED" }]);
    let github = harness(move |_| ok(viewed_page(file.clone(), true, "cursor")));
    let viewed = github
        .api
        .get_pull_request_files_viewed(&context(), &pull_request())
        .await
        .unwrap();
    assert_eq!(github.calls().len(), 2);
    assert!(viewed.truncated);
}

fn node_id_of(number: &Value) -> Value {
    json!({ "data": { "repository": { "pullRequest": { "id": format!("PR_{number}") } } } })
}

// GitHubPullRequestApi.test.ts:4865
#[tokio::test]
async fn does_not_remember_a_node_id_lookup_that_failed() {
    let lookups = AtomicUsize::new(0);
    let github = harness(move |call| {
        if call.operation_name != "PullRequestNodeId" {
            text("{}")
        } else if lookups.fetch_add(1, Ordering::SeqCst) == 0 {
            text("{\"message\":\"not found\"}")
        } else {
            ok(node_id_of(&call.variables["number"]))
        }
    });
    let files = [("src/a.ts".to_string(), true)];
    let context = context();
    let input = PullRequestInput {
        number: 25,
        ..pull_request()
    };
    let write = || {
        github
            .api
            .set_pull_request_files_viewed(&context, &input, &files)
    };
    assert_eq!(
        write().await.unwrap_err().tag(),
        "GitHubPullRequestReadError"
    );
    write().await.unwrap();
    let calls = github.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2].variables["_0_pullRequestId"], "PR_25");
}

// GitHubPullRequestApi.test.ts:4894
#[tokio::test]
async fn keeps_the_pull_request_being_ticked_through_not_the_one_looked_up_first() {
    const HOT: u64 = 9_000;
    let github = harness(|call| {
        if call.operation_name == "PullRequestNodeId" {
            ok(node_id_of(&call.variables["number"]))
        } else {
            text("{}")
        }
    });
    let files = [("src/a.ts".to_string(), true)];
    let context = context();
    let tick = async |number: u64| {
        let input = PullRequestInput {
            number,
            ..pull_request()
        };
        github
            .api
            .set_pull_request_files_viewed(&context, &input, &files)
            .await
            .unwrap();
    };
    tick(HOT).await;
    for filled in 0..NODE_ID_CACHE_CAPACITY as u64 {
        tick(HOT + 1 + filled).await;
        tick(HOT).await;
    }
    let hot_lookups = github
        .variables_of("PullRequestNodeId")
        .into_iter()
        .filter(|variables| variables["number"] == HOT)
        .count();
    assert_eq!(hot_lookups, 1);
}

// GitHubPullRequestApi.test.ts:783
#[tokio::test]
async fn turns_maintainer_edits_off_without_rewriting_the_text() {
    let github = harness(|call| {
        if call.operation_name == "PullRequestNodeId" {
            ok(node_id_of(&json!(7)))
        } else {
            ok(json!({}))
        }
    });
    let input = UpdatePullRequestInput {
        pull_request: pull_request(),
        maintainer_can_modify: Some(false),
        ..UpdatePullRequestInput::default()
    };
    github
        .api
        .update_pull_request(&context(), &input)
        .await
        .unwrap();
    assert_eq!(
        github.variables_of("mutation UpdatePullRequest"),
        vec![json!({ "pullRequestId": "PR_7", "maintainerCanModify": false })]
    );
}

#[tokio::test]
async fn reads_the_line_counts_of_the_changed_files() {
    let github = harness(route(vec![(
        "PullRequestFileStats",
        json!({ "data": { "repository": { "pullRequest": { "files": {
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [
                { "path": "src/a.ts", "additions": 3, "deletions": 1 },
                { "path": "", "additions": 9, "deletions": 9 },
            ],
        } } } } }),
    )]));
    let stats = github
        .api
        .get_pull_request_file_stats(&context(), &pull_request())
        .await
        .unwrap();
    assert!(!stats.truncated);
    assert_eq!(
        serde_json::to_value(stats.files).unwrap(),
        json!([{ "path": "src/a.ts", "additions": 3, "deletions": 1 }])
    );
}

#[tokio::test]
async fn takes_a_watch_fingerprint_from_its_own_slice_of_the_batch() {
    let github = harness(route(vec![(
        "PullRequestWatchFingerprint",
        json!({ "data": { "_0_repository": { "pullRequest": {
            "state": "OPEN",
            "mergeable": "MERGEABLE",
            "headRefOid": "abc",
            "comments": { "totalCount": 2, "nodes": [{ "lastEditedAt": "2026-01-02T00:00:00Z" }] },
            "reviews": { "totalCount": 1, "nodes": [] },
            "reviewThreads": { "totalCount": 4 },
            "commits": { "nodes": [] },
        } } } }),
    )]));
    let fingerprint = github
        .api
        .get_pull_request_watch_fingerprint(&context(), &pull_request())
        .await
        .unwrap()
        .expect("a fingerprint");
    assert_eq!(fingerprint.status, "OPEN MERGEABLE abc   0");
    assert_eq!(fingerprint.remarks, "2 2026-01-02T00:00:00Z 1  4");
}
