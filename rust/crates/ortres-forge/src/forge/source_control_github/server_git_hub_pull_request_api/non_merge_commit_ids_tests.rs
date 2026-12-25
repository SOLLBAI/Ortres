#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::test_support::{
    Answer, context, harness, last_page, ok, pull_request, status, text,
};
use super::super::*;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};

fn stack_listing(url: &str) -> Value {
    json!([{
        "id": 42,
        "number": 3,
        "url": url,
        "base": { "ref": "main" },
        "pull_requests": [
            { "number": 6, "head": { "ref": "feat/one" }, "state": "closed", "merged_at": "2026-09-02" },
            { "number": 7, "head": { "ref": "feat/two" }, "state": "open", "merged_at": null },
        ],
    }])
}

// GitHubPullRequestApi.test.ts:1378
#[tokio::test]
async fn reads_the_stack_a_pull_request_is_in_on_its_host() {
    let url = "https://api.github.com/repos/acme/web/stacks/3";
    let github = harness(move |_| ok(stack_listing(url)));
    let input = PullRequestInput {
        host: "ghe.example.com".to_string(),
        ..pull_request()
    };
    let stack = github
        .api
        .get_pull_request_stack(&context(), &input, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stack.id, "42");
    assert_eq!(stack.number, 3);
    assert_eq!(stack.url, url);
    assert_eq!(stack.base, "main");
    let layers = format!("{:?}", stack.layers).to_lowercase();
    assert!(layers.contains("feat/one") && layers.contains("merged"));
    assert!(layers.contains("feat/two") && layers.contains("open"));
    let calls = github.calls();
    assert_eq!(calls[0].host, "ghe.example.com");
    assert_eq!(calls[0].path, "repos/acme/web/stacks?pull_request=7");
}

// GitHubPullRequestApi.test.ts:1430
#[tokio::test]
async fn revalidates_a_polled_stack_per_credential() {
    let reads = AtomicUsize::new(0);
    let github = harness(move |_| {
        let listing = ok(stack_listing(
            "https://api.github.com/repos/acme/web/stacks/3",
        ));
        match reads.fetch_add(1, Ordering::SeqCst) {
            0 => Answer {
                headers: vec![("etag".to_string(), "W/\"v1\"".to_string())],
                ..listing
            },
            1 => Answer {
                status: 304,
                ..text("")
            },
            _ => listing,
        }
    });
    let context = context();
    let input = pull_request();
    let read = || github.api.get_pull_request_stack(&context, &input, false);
    let first = read().await.unwrap();
    let second = read().await.unwrap();
    github.sign_in_as("other").await;
    read().await.unwrap();
    assert_eq!(second, first);
    let calls = github.calls();
    assert_eq!(calls[0].header("if-none-match"), None);
    assert_eq!(calls[1].header("if-none-match"), Some("W/\"v1\""));
    // Another account never revalidates the first account's answer.
    assert_eq!(calls[2].header("if-none-match"), None);
}

// GitHubPullRequestApi.test.ts:1470, :1493, :1518
#[tokio::test]
async fn reads_only_a_missing_stacks_preview_as_not_stacked() {
    let github = harness(|_| status(404, "Not Found"));
    let stack = github
        .api
        .get_pull_request_stack(&context(), &pull_request(), false)
        .await;
    assert_eq!(stack.unwrap(), None);
    for (code, tag) in [
        (401, "GitHubApiAuthenticationError"),
        (503, "GitHubApiResponseError"),
    ] {
        let github = harness(move |_| status(code, "no"));
        let stack = github
            .api
            .get_pull_request_stack(&context(), &pull_request(), false)
            .await;
        let error = stack.unwrap_err();
        assert_eq!(error.tag(), tag, "{code}");
        if let GitHubPullRequestApiError::Api(GitHubApiError::Response(error)) = error {
            assert_eq!(error.status, code);
        }
    }
}

// GitHubPullRequestApi.test.ts:746
#[tokio::test]
async fn keeps_recent_references_when_the_typed_number_does_not_exist() {
    let github = harness(|call| {
        let search = json!({
            "pageInfo": { "hasNextPage": false },
            "nodes": [{ "__typename": "Issue", "number": 7, "title": "Seven", "issueState": "OPEN" }],
        });
        if call.variables["exact"] == true {
            ok(json!({
                "data": { "search": search, "repository": { "issueOrPullRequest": null } },
                "errors": [{
                    "type": "NOT_FOUND",
                    "path": ["repository", "issueOrPullRequest"],
                    "message": "Could not resolve to an issue or pull request.",
                }],
            }))
        } else {
            ok(json!({ "data": { "search": search } }))
        }
    });
    let result = github
        .api
        .search_repository_references(&context(), &pull_request(), Some("99"))
        .await
        .unwrap();
    let shown = format!("{:?}", result.items);
    assert_eq!(result.items.len(), 1);
    assert!(shown.contains('7'), "{shown}");
}

fn activity(oids: &[&str]) -> Value {
    let commits: Vec<Value> = oids
        .iter()
        .map(|oid| {
            json!({ "commit": {
                "id": format!("node-{oid}"),
                "oid": oid,
                "messageHeadline": oid,
                "committedDate": "2026-07-05T00:00:00Z",
                "parents": { "totalCount": if *oid == "merge" { 2 } else { 1 } },
                "authors": { "nodes": [] },
            } })
        })
        .collect();
    json!({ "data": { "repository": { "pullRequest": {
        "author": null,
        "comments": { "nodes": [], "pageInfo": last_page() },
        "reviews": { "nodes": [], "pageInfo": last_page() },
        "commits": { "nodes": commits },
    } } } })
}

// GitHubPullRequestApi.test.ts:940
#[tokio::test]
async fn reads_stats_only_for_displayed_non_merge_commits() {
    for kind in ["mixed", "merges", "unavailable"] {
        let oids: &[&str] = if kind == "merges" {
            &["merge"]
        } else {
            &["regular", "merge"]
        };
        let page = activity(oids);
        let github = harness(move |call| {
            if call.operation_name != "PullRequestCommitStats" {
                ok(page.clone())
            } else if kind == "unavailable" {
                status(503, "Unavailable")
            } else {
                ok(json!({ "data": { "nodes": [
                    { "__typename": "Commit", "oid": "regular", "additions": 18, "deletions": 7 },
                ] } }))
            }
        });
        let activity = github
            .api
            .get_pull_request_activity(&context(), &pull_request())
            .await
            .unwrap();
        let read: Vec<&str> = activity
            .commits
            .iter()
            .map(|commit| commit.oid.as_str())
            .collect();
        assert_eq!(read, oids, "{kind}");
        let merge = activity.commits.last().unwrap();
        assert_eq!((merge.additions, merge.deletions), (None, None), "{kind}");
        let first = &activity.commits[0];
        match kind {
            "mixed" => assert_eq!((first.additions, first.deletions), (Some(18), Some(7))),
            _ => assert_eq!(first.additions, None, "{kind}"),
        }
        let asked = if kind == "merges" {
            Vec::new()
        } else {
            vec![json!({ "ids": ["node-regular"] })]
        };
        assert_eq!(
            github.variables_of("PullRequestCommitStats"),
            asked,
            "{kind}"
        );
    }
}

/// What GitHub answers for a diff too large to render.
fn diff_refused() -> Answer {
    status(406, "Sorry, the diff exceeded the maximum number of lines")
}

fn files(count: usize, first: usize) -> Vec<Value> {
    (0..count)
        .map(|index| {
            json!({
                "filename": format!("src/file{}.ts", first + index),
                "status": "modified",
                "patch": "@@ -1 +1 @@\n-old\n+new",
            })
        })
        .collect()
}

fn whole_diff() -> DiffInput {
    DiffInput {
        pull_request: pull_request(),
        cursor: None,
        commit: None,
        path: None,
    }
}

// GitHubPullRequestApi.test.ts:3440, :3491
#[tokio::test]
async fn reads_one_files_page_when_github_refuses_the_diff() {
    for (count, more) in [(2, false), (30, true)] {
        let github = harness(move |call| {
            if call.path.contains("/files?") {
                ok(json!(files(count, 1)))
            } else {
                diff_refused()
            }
        });
        let input = DiffInput {
            pull_request: PullRequestInput {
                host: "github.acme.dev".to_string(),
                ..pull_request()
            },
            ..whole_diff()
        };
        let diff = github
            .api
            .get_pull_request_diff(&context(), &input)
            .await
            .unwrap();
        assert!(!diff.truncated);
        assert_eq!(diff.next_cursor.is_some(), more);
        // The refusal covers one file's read too.
        assert_eq!(diff.withheld_files_readable, None);
        assert!(
            diff.patch
                .contains("diff --git a/src/file1.ts b/src/file1.ts")
        );
        assert!(
            diff.patch
                .contains("diff --git a/src/file2.ts b/src/file2.ts")
        );
        let calls = github.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].host, "github.acme.dev");
        assert_eq!(
            calls[1].path,
            "repos/acme/web/pulls/7/files?per_page=30&page=1"
        );
    }
}

// GitHubPullRequestApi.test.ts:3465
#[tokio::test]
async fn cuts_one_withheld_file_out_of_githubs_whole_diff() {
    let sdk = "diff --git a/patches/sdk.patch b/patches/sdk.patch\n@@ -1 +1 @@\n-old\n+new\n";
    let patch = format!(
        "diff --git a/a.ts b/a.ts\n@@ -1 +1 @@\n-a\n+b\n{sdk}diff --git a/z.ts b/z.ts\n@@ -1 +1 @@\n-y\n+z\n"
    );
    let header = "diff --git a/b.js b/b.js\n@@ -10,2 +10,2 @@\n";
    let (context_line, old, new) = ("c".repeat(1200), "a".repeat(3000), "b".repeat(1500));
    let minified = format!("{header} {context_line}\n-{old}\n+{new}\n");
    let github = harness(move |_| text(patch.clone()));
    let input = DiffInput {
        path: Some("patches/sdk.patch".to_string()),
        ..whole_diff()
    };
    let file = github
        .api
        .get_pull_request_diff(&context(), &input)
        .await
        .unwrap();
    assert_eq!(file.patch, sdk);
    assert!(!file.truncated);
    assert_eq!(file.next_cursor, None);
    let calls = github.calls();
    assert_eq!(calls[0].path, "repos/acme/web/pulls/7");
    assert_eq!(
        calls[0].header("accept"),
        Some("application/vnd.github.diff")
    );

    let github = harness(move |_| text(minified.clone()));
    let input = DiffInput {
        path: Some("b.js".to_string()),
        ..whole_diff()
    };
    let shortened = github
        .api
        .get_pull_request_diff(&context(), &input)
        .await
        .unwrap();
    let (c, a, b) = ("c".repeat(1000), "a".repeat(1000), "b".repeat(1000));
    assert_eq!(
        shortened.patch,
        format!(
            "{header} {c} …[200 more characters]\n-{a} …[2,000 more characters]\n+{b} …[500 more characters]\n"
        )
    );
}

// GitHubPullRequestApi.test.ts:3509, :3550
#[tokio::test]
async fn refuses_a_cursor_or_commit_it_cannot_put_into_a_request() {
    for (cursor, commit, tag) in [
        (Some("1&per_page=1"), None, "GitHubDiffCursorError"),
        (None, Some("../../pulls/8/files"), "GitHubDiffCommitError"),
    ] {
        let github = harness(|_| ok(json!({})));
        let input = DiffInput {
            cursor: cursor.map(str::to_string),
            commit: commit.map(str::to_string),
            ..whole_diff()
        };
        let error = github
            .api
            .get_pull_request_diff(&context(), &input)
            .await
            .unwrap_err();
        assert_eq!(error.tag(), tag);
        assert!(github.calls().is_empty());
    }
}

// GitHubPullRequestApi.test.ts:3524
#[tokio::test]
async fn reads_a_named_commit_from_the_commit_endpoint() {
    let commit = "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0";
    let github = harness(|_| ok(json!({ "files": files(2, 1) })));
    let input = DiffInput {
        commit: Some(commit.to_string()),
        ..whole_diff()
    };
    let diff = github
        .api
        .get_pull_request_diff(&context(), &input)
        .await
        .unwrap();
    assert_eq!(diff.next_cursor, None);
    assert!(
        diff.patch
            .contains("diff --git a/src/file1.ts b/src/file1.ts")
    );
    let calls = github.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].path,
        format!("repos/acme/web/commits/{commit}?per_page=30&page=1")
    );
}

// GitHubPullRequestApi.test.ts:3688, :3710
#[tokio::test]
async fn ends_the_diff_on_an_empty_page_and_reports_the_refusal_when_files_fail() {
    let github = harness(|_| text("[]"));
    let input = DiffInput {
        cursor: Some("4".to_string()),
        ..whole_diff()
    };
    let diff = github
        .api
        .get_pull_request_diff(&context(), &input)
        .await
        .unwrap();
    assert_eq!(diff.patch, "");
    assert_eq!(diff.next_cursor, None);

    let github = harness(|call| {
        if call.path.contains("/files?") {
            text("not json")
        } else {
            diff_refused()
        }
    });
    let error = github
        .api
        .get_pull_request_diff(&context(), &whole_diff())
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "GitHubApiResponseError");
}

fn thread_comments(ids: &[&str], end_cursor: Option<&str>, total: usize, author: Value) -> Value {
    let nodes: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "author": author,
                "body": id,
                "createdAt": "2026-07-01T00:00:00Z",
                "lastEditedAt": null,
                "url": format!("https://github.com/acme/web/pull/7#discussion_{id}"),
                "isMinimized": false,
                "pullRequestReview": null,
                "reactionGroups": [],
            })
        })
        .collect();
    json!({
        "totalCount": total,
        "pageInfo": { "hasNextPage": end_cursor.is_some(), "endCursor": end_cursor },
        "nodes": nodes,
    })
}

fn thread(id: &str, comments: Value) -> Value {
    json!({
        "id": id,
        "path": "src/a.ts",
        "line": 1,
        "diffSide": "RIGHT",
        "isResolved": false,
        "isOutdated": false,
        "comments": comments,
    })
}

fn one_thread(id: &str, comment: &str) -> Value {
    thread(id, thread_comments(&[comment], None, 1, Value::Null))
}

fn threads_page(nodes: Vec<Value>, end_cursor: Option<&str>, requested: Vec<Value>) -> Value {
    let requests: Vec<Value> = requested
        .into_iter()
        .map(|reviewer| json!({ "requestedReviewer": reviewer }))
        .collect();
    json!({ "data": {
        "viewer": { "login": "viewer" },
        "repository": { "pullRequest": {
            "reviewThreads": {
                "totalCount": nodes.len(),
                "pageInfo": { "hasNextPage": end_cursor.is_some(), "endCursor": end_cursor },
                "nodes": nodes,
            },
            "viewerCanUpdate": true,
            "viewerDidAuthor": false,
            "author": null,
            "reactionGroups": [],
            "comments": { "nodes": [] },
            "reviews": { "nodes": [] },
            "reviewRequests": { "nodes": requests },
            "latestReviews": { "nodes": [] },
            "reviewDismissals": { "pageInfo": last_page(), "nodes": [] },
            "commits": { "nodes": [] },
        } },
    } })
}

// GitHubPullRequestApi.test.ts:4434
#[tokio::test]
async fn follows_the_cursor_to_the_review_threads_the_first_page_left_behind() {
    let github = harness(|call| {
        if call.operation_name == "ReviewThreadPages" {
            let bot = json!({ "__typename": "Bot", "login": "later-bot", "avatarUrl": "https://avatars/later-bot" });
            let later = thread("PRRT_2", thread_comments(&["c2"], None, 1, bot));
            ok(threads_page(vec![later], None, Vec::new()))
        } else {
            let prior = json!({ "__typename": "User", "login": "prior", "name": null, "avatarUrl": "https://avatars/p" });
            ok(threads_page(
                vec![one_thread("PRRT_1", "c1")],
                Some("Y3Vyc29yOjE"),
                vec![prior],
            ))
        }
    });
    let conversation = github
        .api
        .list_review_thread_comments(&context(), &pull_request())
        .await
        .unwrap();
    let calls = github.calls();
    assert_eq!(calls[0].operation_name, "ReviewThreads");
    // Later pages ask for the threads alone and keep the first page's PR-wide fields.
    assert_eq!(calls[1].operation_name, "ReviewThreadPages");
    assert_eq!(calls[1].variables["after"], "Y3Vyc29yOjE");
    for field in [
        "reviewRequests",
        "commits(",
        "reviewDismissals",
        "latestReviews",
    ] {
        assert!(!calls[1].query.contains(field), "{field}");
    }
    let ids: Vec<&str> = conversation
        .comments
        .iter()
        .map(|comment| comment.id.as_str())
        .collect();
    assert_eq!(ids, vec!["c1", "c2"]);
    let reviewers: Vec<&str> = conversation
        .reviewers
        .iter()
        .map(|actor| actor.login.as_str())
        .collect();
    assert_eq!(reviewers, vec!["prior"]);
    assert_eq!(
        conversation
            .avatars_by_login
            .get("later-bot")
            .map(String::as_str),
        Some("https://avatars/later-bot")
    );
    assert!(conversation.bot_logins.contains("later-bot"));
    assert!(!conversation.truncated);
}

// GitHubPullRequestApi.test.ts:4491, :4518
#[tokio::test]
async fn pages_threads_to_a_bound_and_leaves_long_threads_for_the_reader() {
    let long = || {
        thread(
            "PRRT_1",
            thread_comments(&["c1"], Some("Y3Vyc29yOjI"), 3, Value::Null),
        )
    };
    for (next, calls) in [(Some("Y3Vyc29yOjE"), 10), (None, 1)] {
        let answer = threads_page(vec![long()], next, Vec::new());
        let github = harness(move |_| ok(answer.clone()));
        let conversation = github
            .api
            .list_review_thread_comments(&context(), &pull_request())
            .await
            .unwrap();
        assert_eq!(github.calls().len(), calls);
        assert!(conversation.truncated);
        assert_eq!(conversation.review_threads_truncated, next.is_some());
        let first = &conversation.review_threads[0];
        assert_eq!(first.comment_count, Some(3));
        assert_eq!(first.next_comments_cursor.as_deref(), Some("Y3Vyc29yOjI"));
    }
}

fn comments_page(ids: &[&str], total: usize, pull_request_id: &str) -> Value {
    json!({ "data": {
        "viewer": { "login": "viewer" },
        "repository": { "pullRequest": { "id": "PR_7" } },
        "node": {
            "__typename": "PullRequestReviewThread",
            "pullRequest": { "id": pull_request_id },
            "comments": thread_comments(ids, None, total, Value::Null),
        },
    } })
}

// GitHubPullRequestApi.test.ts:4550, :4579
#[tokio::test]
async fn reads_one_requested_page_of_a_thread_and_refuses_a_foreign_one() {
    let github = harness(|_| ok(comments_page(&["c2", "c3"], 3, "PR_7")));
    let page = github
        .api
        .get_review_thread_comments(&context(), &pull_request(), "PRRT_1", Some("Y3Vyc29yOjI"))
        .await
        .unwrap();
    let calls = github.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].variables,
        json!({ "owner": "acme", "name": "web", "number": 7, "threadId": "PRRT_1", "after": "Y3Vyc29yOjI" })
    );
    let ids: Vec<&str> = page
        .comments
        .iter()
        .map(|comment| comment.id.as_str())
        .collect();
    assert_eq!(ids, vec!["c2", "c3"]);
    assert_eq!(page.next_cursor, None);

    let github = harness(|_| ok(comments_page(&["foreign"], 1, "PR_8")));
    let error = github
        .api
        .get_review_thread_comments(
            &context(),
            &pull_request(),
            "PRRT_FOREIGN",
            Some("Y3Vyc29yOjI"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "GitHubSubjectScopeError");
}

// GitHubPullRequestApi.test.ts:4601
#[tokio::test]
async fn stops_graphql_reads_at_the_protected_reserve_until_reset() {
    let github = harness(|_| {
        let headers = [
            ("x-ratelimit-resource", "graphql"),
            ("x-ratelimit-limit", "5000"),
            ("x-ratelimit-remaining", "499"),
            // 2099-08-13T14:00:00Z.
            ("x-ratelimit-reset", "4090312800"),
        ];
        Answer {
            headers: headers
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .to_vec(),
            ..ok(json!({ "data": { "repository": {
                "mergeCommitAllowed": true,
                "squashMergeAllowed": false,
                "rebaseMergeAllowed": true,
                "autoMergeAllowed": true,
                "viewerPermission": "READ",
                "pullRequest": { "viewerCanUpdate": true, "viewerDidAuthor": true, "headRepository": null },
            } } }))
        }
    });
    let read = || async {
        github
            .api
            .get_viewer_access(&context(), &pull_request(), false)
            .await
    };
    read().await.unwrap();
    let error = read().await.unwrap_err();
    let GitHubPullRequestApiError::Api(GitHubApiError::RateLimitPaused(paused)) = error else {
        panic!("expected a pause, got {error:?}");
    };
    assert_eq!(paused.host, "github.com");
    assert_eq!(paused.retry_at, 4_090_312_800_000);
    assert_eq!(github.calls().len(), 1);
}

// GitHubPullRequestApi.test.ts:4649, :4704
#[tokio::test]
async fn reads_who_may_review_and_who_already_has_in_one_request() {
    let person = |login: &str| json!({ "login": login, "name": null, "avatarUrl": format!("https://avatars/{login}") });
    let requested = |login: &str| {
        let mut user = person(login);
        user["__typename"] = json!("User");
        json!({ "requestedReviewer": user })
    };
    for (query, assignable, requests, expected) in [
        (
            None,
            vec!["bilal", "octocat", "hubot"],
            vec!["octocat"],
            vec![("octocat", true), ("hubot", false)],
        ),
        (
            Some("octo"),
            vec!["octocat"],
            vec!["octocat", "unrelated"],
            vec![("octocat", true)],
        ),
    ] {
        let answer = json!({ "data": { "repository": {
            "assignableUsers": {
                "pageInfo": { "hasNextPage": false },
                "nodes": assignable.iter().map(|login| person(login)).collect::<Vec<_>>(),
            },
            "pullRequest": {
                "author": { "__typename": "User", "login": "bilal" },
                "reviewRequests": {
                    "nodes": requests.iter().map(|login| requested(login)).collect::<Vec<_>>(),
                },
            },
        } } });
        let github = harness(move |_| ok(answer.clone()));
        let list = github
            .api
            .list_reviewer_candidates(&context(), &pull_request(), query)
            .await
            .unwrap();
        let calls = github.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].variables["number"], 7);
        if let Some(query) = query {
            assert_eq!(calls[0].variables["query"], query);
        }
        let listed: Vec<(&str, bool)> = list
            .candidates
            .iter()
            .map(|candidate| (candidate.login.as_str(), candidate.is_requested))
            .collect();
        assert_eq!(listed, expected);
    }
}

// GitHubPullRequestApi.test.ts:4752
#[tokio::test]
async fn takes_labels_off_one_at_a_time_naming_each_in_the_path_encoded() {
    let github = harness(|_| text("[]"));
    let labels = ["good first issue".to_string(), "area/web".to_string()];
    github
        .api
        .set_labels(&context(), &pull_request(), &labels, false)
        .await
        .unwrap();
    let calls: Vec<(String, String)> = github
        .calls()
        .into_iter()
        .map(|call| (call.method, call.path))
        .collect();
    assert_eq!(
        calls,
        ["good%20first%20issue", "area%2Fweb"].map(|label| (
            "DELETE".to_string(),
            format!("repos/acme/web/issues/7/labels/{label}")
        ))
    );
}

// GitHubPullRequestApi.test.ts:1010
#[tokio::test]
async fn reads_commit_stats_alongside_later_activity_pages() {
    let first = activity(&["regular"]);
    let github = harness(move |call| {
        if call.operation_name == "PullRequestCommitStats" {
            ok(json!({ "data": { "nodes": [
                { "__typename": "Commit", "oid": "regular", "additions": 3, "deletions": 1 },
            ] } }))
        } else if call.variables["head"] == true {
            let mut page = first.clone();
            page["data"]["repository"]["pullRequest"]["comments"]["pageInfo"] =
                json!({ "hasNextPage": true, "endCursor": "c1" });
            ok(page)
        } else {
            ok(json!({ "data": { "repository": { "pullRequest": {
                "comments": { "nodes": [], "pageInfo": last_page() },
                "reviews": { "nodes": [], "pageInfo": last_page() },
            } } } }))
        }
    });
    let activity = github
        .api
        .get_pull_request_activity(&context(), &pull_request())
        .await
        .unwrap();
    let commit = &activity.commits[0];
    assert_eq!((commit.additions, commit.deletions), (Some(3), Some(1)));
    assert!(!activity.truncated);
    assert_eq!(github.calls().len(), 3);
}

// GitHubPullRequestApi.test.ts:1079
#[tokio::test]
async fn reports_activity_truncated_when_comment_pages_remain_past_the_cap() {
    let github = harness(|call| {
        let more = json!({ "hasNextPage": true, "endCursor": "c1" });
        let mut pull_request = json!({ "comments": { "nodes": [], "pageInfo": more } });
        if call.variables["head"] == true {
            pull_request["author"] = Value::Null;
            pull_request["commits"] = json!({ "nodes": [] });
            pull_request["reviews"] = json!({ "nodes": [], "pageInfo": last_page() });
        }
        ok(json!({ "data": { "repository": { "pullRequest": pull_request } } }))
    });
    let activity = github
        .api
        .get_pull_request_activity(&context(), &pull_request())
        .await
        .unwrap();
    assert!(activity.truncated);
}

// GitHubPullRequestApi.test.ts:1107
#[tokio::test]
async fn loads_the_complete_hover_card_with_one_graphql_request() {
    let author = json!({
        "__typename": "User",
        "login": "octocat",
        "name": "Octo Cat",
        "avatarUrl": "https://github.example/avatar.png",
    });
    let answer = json!({ "data": { "repository": { "pullRequest": {
        "number": 7,
        "title": "Fast previews",
        "url": "https://github.example/acme/web/pull/7",
        "state": "MERGED",
        "isDraft": false,
        "createdAt": "2026-07-01T00:00:00Z",
        "author": author,
    } } } });
    let github = harness(move |_| ok(answer.clone()));
    let input = PullRequestInput {
        host: "github.example".to_string(),
        ..pull_request()
    };
    let preview = github
        .api
        .get_pull_request_preview(&context(), &input)
        .await
        .unwrap();
    let shown = format!("{preview:?}");
    for part in [
        "Fast previews",
        "https://github.example/acme/web/pull/7",
        "merged",
        "2026-07-01T00:00:00Z",
        "Octo Cat",
        "https://github.example/avatar.png",
    ] {
        assert!(
            shown.to_lowercase().contains(&part.to_lowercase()),
            "{part}: {shown}"
        );
    }
    let calls = github.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].host, "github.example");
}

// GitHubPullRequestApi.test.ts:4392, :4411
#[tokio::test]
async fn pages_an_oversized_patch_by_file_and_fails_an_oversized_files_page() {
    let cut = " ".repeat(9_000_000);
    let oversized = format!("diff --git a/a b/a\n@@ -1 +1 @@{cut}");
    let github = harness(move |call| {
        if call.path.contains("/files?") {
            ok(json!(files(1, 1)))
        } else {
            text(oversized.clone())
        }
    });
    let slice = github
        .api
        .get_pull_request_diff(&context(), &whole_diff())
        .await
        .unwrap();
    assert_eq!(
        github.calls()[1].path,
        "repos/acme/web/pulls/7/files?per_page=30&page=1"
    );
    assert!(slice.patch.contains("src/file1.ts"));
    assert!(!slice.patch.contains("diff --git a/a b/a"));
    assert_eq!(slice.withheld_files_readable, Some(true));
    assert_eq!(github.calls().len(), 2);

    let github = harness(move |call| {
        if call.path.contains("/files?") {
            text(format!("{}{cut}", json!(files(1, 1))))
        } else {
            diff_refused()
        }
    });
    let error = github
        .api
        .get_pull_request_diff(&context(), &whole_diff())
        .await
        .unwrap_err();
    // The refusal of the diff, not the oversized page, is what is reported.
    let GitHubPullRequestApiError::Api(GitHubApiError::Response(error)) = error else {
        panic!("expected the refusal, got {error:?}");
    };
    assert_eq!(error.status, 406);
}

fn refused_review_request() -> Value {
    json!({
        "type": "FORBIDDEN",
        "message": "Resource not accessible by integration",
        "path": ["repository", "pullRequest", "reviewRequests", "nodes", 0, "requestedReviewer"],
    })
}

// GitHubPullRequestApi.test.ts:4007
#[tokio::test]
async fn does_not_retry_a_reviewer_refusal_beside_another_failure() {
    let check_path = json!({
        "type": "FORBIDDEN",
        "message": "Resource not accessible by integration",
        "path": ["repository", "pullRequest", "commits", "nodes", 0, "commit", "statusCheckRollup"],
    });
    let rate_limit = json!({ "message": "API rate limit exceeded", "type": "RATE_LIMITED" });
    for (name, errors, code, tag) in [
        (
            "check-path",
            vec![check_path],
            200,
            "GitHubApiResponseError",
        ),
        (
            "http-403",
            vec![refused_review_request()],
            403,
            "GitHubApiResponseError",
        ),
        (
            "rate-limit",
            vec![refused_review_request(), rate_limit],
            200,
            "GitHubApiRateLimitError",
        ),
    ] {
        let github = harness(move |_| Answer {
            status: code,
            ..ok(json!({ "data": null, "errors": errors }))
        });
        let input = |index: usize| PullRequestInput {
            host: format!("github-{name}-{index}.test"),
            ..pull_request()
        };
        let refusal = "Resource not accessible by integration (at repository.pullRequest.";
        let detail = github
            .api
            .get_pull_request_detail(&context(), &input(0))
            .await
            .unwrap_err();
        assert_eq!(detail.tag(), tag, "{name}");
        assert_eq!(github.calls().len(), 1, "{name}");
        let threads = github
            .api
            .list_review_thread_comments(&context(), &input(1))
            .await
            .unwrap_err();
        assert_eq!(threads.tag(), tag, "{name}");
        assert_eq!(github.calls().len(), 2, "{name}");
        for error in [detail, threads] {
            if let GitHubPullRequestApiError::Api(GitHubApiError::Response(error)) = error {
                assert_eq!(error.status, code, "{name}");
                let reported = error.github_errors.unwrap_or_default();
                assert!(
                    reported.iter().any(|message| message.starts_with(refusal)),
                    "{name}: {reported:?}"
                );
            }
        }
    }
}

// GitHubPullRequestApi.test.ts:4059
#[tokio::test]
async fn keeps_thread_cursors_after_a_reviewer_refusal() {
    let reads = AtomicUsize::new(0);
    let github = harness(move |call| {
        if call.operation_name == "ReviewThreadPages" {
            return ok(threads_page(vec![one_thread("T3", "c3")], None, Vec::new()));
        }
        let read = reads.fetch_add(1, Ordering::SeqCst);
        let mut page = match read {
            0 | 1 => threads_page(vec![one_thread("T2", "c2")], Some("last"), Vec::new()),
            _ => threads_page(Vec::new(), None, Vec::new()),
        };
        if read == 0 {
            page["errors"] = json!([refused_review_request()]);
        }
        ok(page)
    });
    let input = PullRequestInput {
        repository: "acme/refused-threads".to_string(),
        ..pull_request()
    };
    let conversation = github
        .api
        .list_review_thread_comments(&context(), &input)
        .await
        .unwrap();
    let asked = |needle: &str, key: &str| -> Vec<Value> {
        github
            .calls()
            .into_iter()
            .filter(|call| call.operation_name == needle)
            .map(|call| call.variables[key].clone())
            .collect()
    };
    assert_eq!(
        asked("ReviewThreads", "requestedReviewers"),
        vec![json!(50), json!(0)]
    );
    assert_eq!(asked("ReviewThreadPages", "after"), vec![json!("last")]);
    let ids: Vec<&str> = conversation
        .comments
        .iter()
        .map(|comment| comment.id.as_str())
        .collect();
    assert_eq!(ids, vec!["c2", "c3"]);
    assert!(conversation.reviewers.is_empty());
    assert!(!conversation.truncated);
    github
        .api
        .list_review_thread_comments(&context(), &input)
        .await
        .unwrap();
    assert_eq!(
        asked("ReviewThreads", "requestedReviewers").last(),
        Some(&json!(0))
    );
}

// GitHubPullRequestApi.test.ts:4368
#[tokio::test]
async fn preserves_the_reserve_for_automatic_detail_reads_and_allows_manual_checks() {
    let github = harness(|_| {
        let headers = [
            ("x-ratelimit-resource", "graphql"),
            ("x-ratelimit-limit", "5000"),
            ("x-ratelimit-remaining", "499"),
            // 2099-08-13T14:00:00Z.
            ("x-ratelimit-reset", "4090312800"),
        ];
        Answer {
            headers: headers
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .to_vec(),
            ..text(
                r#"{"data":{"repository":{
                    "mergeCommitAllowed":true,"squashMergeAllowed":false,
                    "rebaseMergeAllowed":true,"autoMergeAllowed":true,"viewerPermission":"WRITE",
                    "pullRequest":{
                        "number":7,"title":"Pull request 7",
                        "url":"https://github.com/acme/web/pull/7","body":"",
                        "isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED",
                        "reviewDecision":null,"additions":0,"deletions":0,"changedFiles":0,
                        "mergedAt":null,"mergeCommit":null,"mergedBy":null,"closedAt":null,
                        "isCrossRepository":false,"maintainerCanModify":true,
                        "headRepositoryOwner":null,"headRepository":null,"headRef":null,
                        "author":null,"autoMergeRequest":null,"headRefName":"feature",
                        "baseRefName":"main","headRefOid":"abc123","state":"OPEN",
                        "createdAt":"2026-07-01T00:00:00Z","updatedAt":"2026-07-02T00:00:00Z",
                        "viewerCanUpdate":true,"viewerDidAuthor":false,
                        "viewerCanUpdateBranch":true,"baseRef":{"compare":{"behindBy":2}},
                        "reviewRequests":{"nodes":[]},"labels":{"nodes":[]},
                        "commits":{"nodes":[]}
                    }
                }}}"#,
            )
        }
    });
    let input = PullRequestInput {
        host: "github.core-reserve.test".to_string(),
        ..pull_request()
    };
    github
        .api
        .get_pull_request_detail(&context(), &input)
        .await
        .unwrap();
    let error = github
        .api
        .get_pull_request_detail(&context(), &input)
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "SourceControlRateLimitPausedError");
    assert_eq!(github.calls().len(), 1);
    let interactive = GitHubRequestContext {
        interactive: true,
        ..context()
    };
    github
        .api
        .get_pull_request_detail(&interactive, &input)
        .await
        .unwrap();
    assert_eq!(github.calls().len(), 2);
}
