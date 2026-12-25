#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::test_support::{
    Answer, Call, Harness, context, harness, list_page, ok, pull_request, rows, search_page, status,
};
use super::super::*;
use crate::forge::source_control_github::server_git_hub_credentials::GitHubCredentialSource;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubApiError;
use crate::server_git_hub_pull_request_json_unset_timestamp::GitHubPullRequestListItem;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestInvolvement, PullRequestListFilters,
};
use crate::server_pull_request_provider::{
    ProviderAcrossListCursor, ProviderListCursor, ProviderRepositoryNumber,
};

fn summarized(number: u64) -> Value {
    json!({
        "number": number,
        "title": format!("Pull request {number}"),
        "url": format!("https://github.com/acme/web/pull/{number}"),
        "author": {
            "__typename": "User",
            "login": "octocat",
            "name": "Octo Cat",
            "avatarUrl": "https://avatars.githubusercontent.com/u/1",
        },
        "baseRefName": "main",
        "headRefName": format!("feat/{number}"),
        "state": "OPEN",
        "isDraft": false,
        "mergeable": "MERGEABLE",
        "reviewDecision": null,
        "latestReviews": { "nodes": [
            { "state": "APPROVED", "isMinimized": false, "author": { "__typename": "User", "login": "reviewer" } },
        ] },
        "additions": 12,
        "deletions": 3,
        "changedFiles": 2,
        "updatedAt": "2026-08-24T12:34:56.000Z",
        "mergedAt": null,
        "closedAt": null,
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] },
    })
}

fn numbered(number: u64) -> PullRequestInput {
    PullRequestInput {
        number,
        ..pull_request()
    }
}

// GitHubPullRequestApi.test.ts:1207
#[tokio::test]
async fn reads_linked_pull_requests_on_one_host_together() {
    let github = harness(|_| {
        ok(json!({ "data": {
            "_0_repository": { "pullRequest": summarized(7) },
            "_1_repository": { "pullRequest": summarized(8) },
        } }))
    });
    let context = context();
    let (first, second) = (numbered(7), numbered(8));
    let (seven, eight) = futures::future::join(
        github.api.get_pull_request_summary(&context, &first),
        github.api.get_pull_request_summary(&context, &second),
    )
    .await;
    let (seven, eight) = (seven.unwrap(), eight.unwrap());
    assert_eq!(seven.number, 7);
    assert_eq!(seven.state, "open");
    assert_eq!(seven.head_branch, "feat/7");
    assert_eq!(eight.head_branch, "feat/8");
    let shown = serde_json::to_value(&seven).unwrap();
    assert_eq!(shown["author"]["login"], "octocat");
    assert_eq!(shown["changedFiles"], 2);
    assert_eq!(shown["reviewDecision"], "approved");
    assert_eq!(shown["checksState"], "passing");
    assert_eq!(shown["mergeability"], "mergeable");
    let calls = github.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].query.contains(
        "_0_repository:repository(owner:$_0_owner name:$_0_name){pullRequest(number:$_0_number)"
    ));
    let variables = &calls[0].variables;
    assert_eq!(variables["_0_owner"], "acme");
    assert_eq!(variables["_0_name"], "web");
    assert_eq!(variables["_0_number"], 7);
    assert_eq!(variables["_0_stacks"], true);
    assert_eq!(variables["_1_number"], 8);
}

// GitHubPullRequestApi.test.ts:1308
#[tokio::test]
async fn fails_only_the_pull_request_github_cannot_find() {
    let github = harness(|_| {
        ok(json!({
            "data": {
                "_0_repository": { "pullRequest": null },
                "_1_repository": { "pullRequest": summarized(8) },
            },
            "errors": [{
                "type": "NOT_FOUND",
                "path": ["_0_repository", "pullRequest"],
                "message": "Could not resolve to a PullRequest with the number of 7.",
            }],
        }))
    });
    let context = context();
    let (first, second) = (numbered(7), numbered(8));
    let (seven, eight) = futures::future::join(
        github.api.get_pull_request_summary(&context, &first),
        github.api.get_pull_request_summary(&context, &second),
    )
    .await;
    assert!(matches!(
        seven,
        Err(GitHubPullRequestApiError::Api(GitHubApiError::NotFound(_)))
    ));
    assert_eq!(eight.unwrap().head_branch, "feat/8");
    assert_eq!(github.calls().len(), 1);
}

fn list_input() -> ListPullRequestsInput {
    ListPullRequestsInput {
        cwd: "/w".to_string(),
        repository: "acme/web".to_string(),
        host: "github.com".to_string(),
        state: "open".to_string(),
        involvement: PullRequestInvolvement::All,
        viewer: "bilal".to_string(),
        limit: 10,
        query: None,
        cursor: None,
        filters: None,
    }
}

fn search_input() -> SearchPullRequestsInput {
    SearchPullRequestsInput {
        cwd: "/w".to_string(),
        host: "github.com".to_string(),
        repositories: vec!["acme/web".to_string()],
        state: "open".to_string(),
        involvement: PullRequestInvolvement::All,
        viewer: "bilal".to_string(),
        limit: 10,
        query: None,
        cursor: None,
        filters: None,
    }
}

fn plain(count: u64, first: u64) -> Vec<Value> {
    rows(count, first, |_| json!({}))
}

/// Membership reads answer apart from the listing, as the TypeScript mock does.
fn is_membership(call: &Call) -> bool {
    call.query.starts_with("query PullRequestStackMembership(")
}

/// The first search is empty, then each `PullRequestList` takes the next of `listings`.
fn fallback(listings: Vec<Vec<Value>>) -> impl Fn(&Call) -> Answer + Send + Sync + 'static {
    let next = AtomicUsize::new(0);
    move |call| {
        if is_membership(call) {
            ok(json!({ "data": {} }))
        } else if call.operation_name == "PullRequestSearch" {
            ok(search_page(Vec::new(), false))
        } else {
            let index = next.fetch_add(1, Ordering::SeqCst);
            ok(list_page(listings.get(index).cloned().unwrap_or_default()))
        }
    }
}

fn numbers(items: &[GitHubPullRequestListItem]) -> Vec<u64> {
    items.iter().map(|item| item.number).collect()
}

fn searches(github: &Harness) -> Vec<String> {
    github
        .calls()
        .iter()
        .filter_map(|call| call.variables["q"].as_str().map(str::to_string))
        .collect()
}

// GitHubPullRequestApi.test.ts:1539
#[tokio::test]
async fn reports_truncation_from_the_extra_row_counted_before_decoding() {
    let github = harness(|call| {
        if is_membership(call) {
            ok(json!({ "data": {} }))
        } else {
            ok(search_page(plain(11, 1), false))
        }
    });
    let batch = github
        .api
        .list_pull_requests(&context(), &list_input())
        .await
        .unwrap();
    assert_eq!(batch.items.len(), 10);
    assert!(batch.truncated);
}

// GitHubPullRequestApi.test.ts:1559
#[tokio::test]
async fn reports_truncation_when_github_repeats_a_cursor_before_the_page_is_full() {
    let github = harness(|call| {
        if is_membership(call) {
            return ok(json!({ "data": {} }));
        }
        ok(json!({ "data": { "search": {
            "pageInfo": { "hasNextPage": true, "endCursor": "same" },
            "nodes": plain(100, 1),
        } } }))
    });
    let input = ListPullRequestsInput {
        limit: 250,
        ..list_input()
    };
    let batch = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(searches(&github).len(), 2);
    assert!(batch.truncated);
}

// GitHubPullRequestApi.test.ts:1657. The saved-token and app cases need those sign-ins and the
// provider's access hint.
#[tokio::test]
async fn names_the_credential_github_would_not_return_a_repository_to() {
    let github = harness(|call| {
        if call.operation_name == "PullRequestSearch" {
            ok(search_page(Vec::new(), false))
        } else {
            ok(json!({
                "data": { "repository": null },
                "errors": [{
                    "type": "NOT_FOUND",
                    "path": ["repository"],
                    "message": "Could not resolve to a Repository with the name 'acme/private'.",
                }],
            }))
        }
    });
    let input = ListPullRequestsInput {
        repository: "acme/private".to_string(),
        ..list_input()
    };
    let error = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap_err();
    let GitHubPullRequestApiError::Api(GitHubApiError::NotFound(error)) = error else {
        panic!("expected a missing repository, got {error:?}");
    };
    assert_eq!(error.credential, Some(GitHubCredentialSource::Gh));
    for call in github.calls() {
        assert_eq!(call.header("authorization"), Some("Bearer secret"));
    }
}

// GitHubPullRequestApi.test.ts:1684
#[tokio::test]
async fn carries_every_repository_and_every_qualifier_into_one_search() {
    let github = harness(|_| ok(search_page(Vec::new(), false)));
    let input = SearchPullRequestsInput {
        repositories: vec!["acme/web".to_string(), "pingdotgg/t3code".to_string()],
        state: "closed".to_string(),
        involvement: PullRequestInvolvement::Reviewing,
        query: Some("pull requests page".to_string()),
        cursor: Some(ProviderAcrossListCursor {
            updated_before: "2026-07-02T00:00:00Z".to_string(),
            delivered: 10,
            seen_at: None,
            resume_after: None,
        }),
        ..search_input()
    };
    github
        .api
        .search_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(
        searches(&github),
        vec![
            "is:pr is:closed is:unmerged review-requested:bilal \"pull requests page\" \
             updated:<=2026-07-02T00:00:00Z sort:updated-desc repo:acme/web repo:pingdotgg/t3code"
        ]
    );
}

// GitHubPullRequestApi.test.ts:1710, :2164
#[tokio::test]
async fn keeps_a_searched_for_qualifier_and_backslash_inside_the_phrase() {
    for (query, phrase) in [
        (
            "x\" is:merged repo:evil/repo",
            "\"x\\\" is:merged repo:evil/repo\"",
        ),
        ("a\\\" is:merged", "\"a\\\\\\\" is:merged\""),
    ] {
        let github = harness(|_| ok(search_page(Vec::new(), false)));
        let input = SearchPullRequestsInput {
            query: Some(query.to_string()),
            ..search_input()
        };
        github
            .api
            .search_pull_requests(&context(), &input)
            .await
            .unwrap();
        assert_eq!(
            searches(&github),
            vec![format!(
                "is:pr is:open {phrase} sort:updated-desc repo:acme/web"
            )]
        );
    }
}

// GitHubPullRequestApi.test.ts:1733
#[tokio::test]
async fn refuses_to_search_for_a_repository_github_cannot_address() {
    let github = harness(|_| ok(json!({})));
    let input = SearchPullRequestsInput {
        repositories: vec!["acme/web".to_string(), "acme/web is:merged".to_string()],
        ..search_input()
    };
    let failure = github.api.search_pull_requests(&context(), &input).await;
    assert!(matches!(
        failure,
        Err(GitHubPullRequestApiError::RepositorySelector(_))
    ));
    assert!(github.calls().is_empty());
}

fn search_item(number: u64, repository: &str, updated_at: &str) -> Value {
    rows(1, number, |_| {
        json!({
            "url": format!("https://github.com/{repository}/pull/{number}"),
            "author": { "__typename": "User", "login": "octocat", "avatarUrl": "https://avatars/octocat", "name": null },
            "mergeable": "MERGEABLE",
            "updatedAt": updated_at,
            "repository": { "nameWithOwner": repository },
            "reviewRequests": { "nodes": [{ "requestedReviewer": { "__typename": "User", "login": "hubot" } }] },
            "labels": { "nodes": [{ "name": "bug", "color": "ff0000", "description": "Something is broken" }] },
        })
    })
    .remove(0)
}

// GitHubPullRequestApi.test.ts:1754
#[tokio::test]
async fn files_each_searched_row_under_the_repository_it_came_from() {
    let github = harness(|_| {
        ok(search_page(
            vec![
                search_item(7, "acme/web", "2026-07-03T00:00:00Z"),
                search_item(9, "pingdotgg/t3code", "2026-07-02T00:00:00Z"),
                json!({}),
            ],
            false,
        ))
    });
    let input = SearchPullRequestsInput {
        repositories: vec!["acme/web".to_string(), "pingdotgg/t3code".to_string()],
        ..search_input()
    };
    let batch = github
        .api
        .search_pull_requests(&context(), &input)
        .await
        .unwrap();
    let filed: Vec<(&str, u64)> = batch
        .items
        .iter()
        .map(|row| (row.repository.as_str(), row.item.number))
        .collect();
    assert_eq!(filed, vec![("acme/web", 7), ("pingdotgg/t3code", 9)]);
    for row in &batch.items {
        let avatar = row
            .item
            .author
            .as_ref()
            .and_then(|actor| actor.avatar_url.as_deref());
        assert_eq!(avatar, Some("https://avatars/octocat"));
        assert_eq!((row.item.additions, row.item.deletions), (0, 0));
    }
    let labels = format!("{:?}", batch.items[0].item.labels);
    assert!(labels.contains("bug") && labels.contains("Something is broken"));
    assert!(!batch.truncated);
}

// GitHubPullRequestApi.test.ts:1798
#[tokio::test]
async fn reports_truncation_from_the_extra_row_and_from_a_page_that_has_more() {
    let reads = AtomicUsize::new(0);
    let github = harness(move |_| {
        if reads.fetch_add(1, Ordering::SeqCst) == 0 {
            let items = (1..=3)
                .map(|number| {
                    search_item(
                        number,
                        "acme/web",
                        &format!("2026-07-0{}T00:00:00Z", 4 - number),
                    )
                })
                .collect();
            ok(search_page(items, false))
        } else {
            let item = search_item(1, "acme/web", "2026-07-03T00:00:00Z");
            ok(search_page(vec![item], true))
        }
    });
    let input = SearchPullRequestsInput {
        limit: 2,
        ..search_input()
    };
    let overflowing = github
        .api
        .search_pull_requests(&context(), &input)
        .await
        .unwrap();
    let capped = github
        .api
        .search_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(overflowing.items.len(), 2);
    assert!(overflowing.truncated);
    assert!(capped.truncated);
}

fn stacked() -> Value {
    json!({
        "stack": { "number": 3, "size": 2, "baseRefName": "main" },
        "stackEntry": { "position": 1 },
    })
}

// GitHubPullRequestApi.test.ts:1834
#[tokio::test]
async fn enriches_only_the_visible_fallback_rows_after_filtering_and_widening() {
    let listed = fallback(vec![
        rows(3, 1, |_| json!({ "isDraft": true })),
        rows(6, 1, |number| json!({ "isDraft": number < 4 })),
    ]);
    let github = harness(move |call| {
        if is_membership(call) {
            ok(json!({ "data": {
                "_0_repository": { "pullRequest": stacked() },
                "_1_repository": { "pullRequest": { "stack": null, "stackEntry": null } },
            } }))
        } else {
            listed(call)
        }
    });
    let input = ListPullRequestsInput {
        limit: 2,
        filters: Some(PullRequestListFilters {
            draft: Some("hide".to_string()),
            ..PullRequestListFilters::default()
        }),
        ..list_input()
    };
    let batch = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(numbers(&batch.items), vec![4, 5]);
    let stack = batch.items[0].stack.as_ref().unwrap();
    assert_eq!((stack.number, stack.size, stack.position), (3, 2, 1));
    assert_eq!(stack.base, "main");
    assert!(batch.items[1].stack.is_none());
    assert!(batch.truncated);
    assert!(!batch.continues);
    let memberships = github.variables_of("PullRequestStackMembership");
    assert_eq!(memberships.len(), 1);
    assert_eq!(memberships[0]["_0_number"], 4);
    assert_eq!(memberships[0]["_1_number"], 5);
}

/// Answers each alias of a batch with what `pull_request` gives for its position.
fn aliased(call: &Call, pull_request: impl Fn(usize) -> Value) -> Answer {
    let mut data = serde_json::Map::new();
    let mut index = 0;
    while call.variables.get(format!("_{index}_number")).is_some() {
        data.insert(
            format!("_{index}_repository"),
            json!({ "pullRequest": pull_request(index) }),
        );
        index += 1;
    }
    ok(json!({ "data": data }))
}

// GitHubPullRequestApi.test.ts:1887
#[tokio::test]
async fn batches_membership_reads_and_keeps_rows_when_one_chunk_fails() {
    let github = harness(|call| {
        if !is_membership(call) {
            return ok(search_page(plain(27, 1), false));
        }
        let holds_26 = call
            .variables
            .as_object()
            .is_some_and(|variables| variables.values().any(|value| value == 26));
        if holds_26 {
            return status(502, "Bad gateway");
        }
        aliased(call, |index| {
            if index == 0 {
                stacked()
            } else {
                json!({ "stack": null, "stackEntry": null })
            }
        })
    });
    let input = ListPullRequestsInput {
        limit: 26,
        ..list_input()
    };
    let batch = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(numbers(&batch.items), (1..=26).collect::<Vec<_>>());
    assert_eq!(
        batch.items[0].stack.as_ref().map(|stack| stack.number),
        Some(3)
    );
    assert!(batch.items[25].stack.is_none());
    assert!(batch.truncated);
    assert!(batch.continues);
    assert_eq!(github.variables_of("PullRequestStackMembership").len(), 2);
}

// GitHubPullRequestApi.test.ts:1943
#[tokio::test]
async fn reads_the_line_counts_in_chunks_and_files_them_by_position() {
    let github = harness(|call| {
        aliased(call, |index| {
            if index == 0 {
                json!({ "additions": 4, "deletions": 1 })
            } else {
                Value::Null
            }
        })
    });
    let change_requests: Vec<ChangeRequestKey> = (1..=26)
        .map(|number| ChangeRequestKey {
            repository: "acme/web".to_string(),
            number,
        })
        .collect();
    let stats = github
        .api
        .list_pull_request_stats(&context(), "/w", "github.com", &change_requests)
        .await
        .unwrap();
    assert_eq!(github.calls().len(), 2);
    let read: Vec<(u64, i64, i64)> = stats
        .iter()
        .map(|stat| (stat.number, stat.additions, stat.deletions))
        .collect();
    assert_eq!(read, vec![(1, 4, 1), (26, 4, 1)]);
    let calls = github.calls();
    let first = calls
        .iter()
        .find(|call| call.variables.get("_24_number").is_some())
        .unwrap();
    assert!(
        first
            .query
            .contains("_0_repository:repository(owner:$_0_owner name:$_0_name)")
    );
    assert_eq!(first.variables["_0_owner"], "acme");
    assert_eq!(first.variables["_24_number"], 25);
}

// GitHubPullRequestApi.test.ts:1983, :2019, :2078
#[tokio::test]
async fn carries_the_narrowings_into_the_search_as_qualifiers() {
    let text = |value: &str| value.to_string();
    let cases = [
        (
            PullRequestListFilters {
                draft: Some(text("hide")),
                review: Some(text("changes-requested")),
                checks: Some(text("failing")),
                labels: Some(vec![vec![text("needs design")], vec![text("quo\"te")]]),
                excluded_labels: Some(vec![text("wip")]),
                author: Some(text("octocat")),
                ..PullRequestListFilters::default()
            },
            "label:\"needs design\" label:\"quote\" -label:\"wip\" author:\"octocat\" \
             draft:false review:changes_requested status:failure ",
        ),
        (
            PullRequestListFilters {
                author: Some(text("me")),
                ..PullRequestListFilters::default()
            },
            "author:\"bilal\" ",
        ),
        (
            PullRequestListFilters {
                labels: Some(vec![
                    vec![text("size:S"), text("size:XS")],
                    vec![text("bug")],
                ]),
                ..PullRequestListFilters::default()
            },
            "label:\"size:S\",\"size:XS\" label:\"bug\" ",
        ),
    ];
    for (filters, qualifiers) in cases {
        let github = harness(fallback(Vec::new()));
        let input = ListPullRequestsInput {
            filters: Some(filters),
            ..list_input()
        };
        github
            .api
            .list_pull_requests(&context(), &input)
            .await
            .unwrap();
        assert_eq!(
            searches(&github)[0],
            format!("is:pr is:open {qualifiers}sort:updated-desc repo:acme/web")
        );
    }
}

// GitHubPullRequestApi.test.ts:2045
#[tokio::test]
async fn asks_for_one_assignee_and_names_who_each_row_is_assigned_to() {
    let github = harness(|call| {
        if is_membership(call) {
            return ok(json!({ "data": {} }));
        }
        let assignee =
            json!({ "login": "hubot", "name": null, "avatarUrl": "https://avatars/hubot" });
        let mut item = search_item(1, "acme/web", "2026-07-02T00:00:00Z");
        item["assignees"] = json!({ "nodes": [assignee] });
        ok(search_page(vec![item], false))
    });
    let input = ListPullRequestsInput {
        host: "ghe.example".to_string(),
        filters: Some(PullRequestListFilters {
            assignee: Some("hubot".to_string()),
            ..PullRequestListFilters::default()
        }),
        ..list_input()
    };
    let batch = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(
        searches(&github)[0],
        "is:pr is:open assignee:\"hubot\" sort:updated-desc repo:acme/web"
    );
    let assignees: Vec<&str> = batch.items[0]
        .assignees
        .iter()
        .flatten()
        .map(|actor| actor.login.as_str())
        .collect();
    assert_eq!(assignees, vec!["hubot"]);
}

// GitHubPullRequestApi.test.ts:2106, :2141
#[tokio::test]
async fn filters_checks_on_the_search_free_fallback() {
    for (states, kept) in [
        (&["SUCCESS", "FAILURE"][..], vec![1]),
        (&["PENDING"][..], Vec::new()),
    ] {
        let listing = rows(states.len() as u64, 1, |number| {
            let state = states[number as usize - 1];
            json!({ "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": state } } }] } })
        });
        let github = harness(fallback(vec![listing]));
        let input = ListPullRequestsInput {
            filters: Some(PullRequestListFilters {
                checks: Some("passing".to_string()),
                ..PullRequestListFilters::default()
            }),
            ..list_input()
        };
        let batch = github
            .api
            .list_pull_requests(&context(), &input)
            .await
            .unwrap();
        assert_eq!(numbers(&batch.items), kept);
        assert_eq!(searches(&github).len(), 1);
    }
}

// GitHubPullRequestApi.test.ts:2192
#[tokio::test]
async fn carries_on_from_the_instant_the_last_slice_ended_on() {
    let github = harness(|call| {
        if is_membership(call) {
            ok(json!({ "data": {} }))
        } else {
            ok(search_page(plain(3, 1), false))
        }
    });
    let input = ListPullRequestsInput {
        cursor: Some(ProviderListCursor {
            updated_before: "2026-07-02T00:00:00Z".to_string(),
            delivered: 10,
            seen_at: None,
            resume_after: None,
        }),
        ..list_input()
    };
    let batch = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(
        searches(&github)[0],
        "is:pr is:open updated:<=2026-07-02T00:00:00Z sort:updated-desc repo:acme/web"
    );
    assert!(batch.continues);
}

// GitHubPullRequestApi.test.ts:2215
#[tokio::test]
async fn skips_rows_already_delivered_at_a_tied_boundary_before_applying_the_limit() {
    // Twenty pull requests share the boundary instant, then five are older. GitHub's search has
    // no qualifier for a row number, so the boundary always comes back from its start.
    let github = harness(|call| {
        if is_membership(call) {
            return ok(json!({ "data": {} }));
        }
        let mut all = plain(20, 1);
        all.extend(rows(
            5,
            21,
            |_| json!({ "updatedAt": "2026-07-01T00:00:00Z" }),
        ));
        let q = call.variables["q"].as_str().unwrap_or_default();
        let bound = q
            .split_once("updated:<=")
            .and_then(|(_, rest)| rest.split(' ').next());
        all.retain(|row| bound.is_none_or(|bound| row["updatedAt"].as_str() <= Some(bound)));
        let start: usize = call.variables["after"]
            .as_str()
            .and_then(|after| after.parse().ok())
            .unwrap_or(0);
        let end = start + call.variables["first"].as_u64().unwrap_or(0) as usize;
        let has_next_page = end < all.len();
        let nodes: Vec<Value> = all.into_iter().take(end).skip(start).collect();
        let end_cursor = has_next_page.then(|| end.to_string());
        ok(json!({ "data": { "search": {
            "pageInfo": { "hasNextPage": has_next_page, "endCursor": end_cursor },
            "nodes": nodes,
        } } }))
    });
    let api = &github.api;
    let context = context();
    let list = |updated_before: &str, limit: usize| ListPullRequestsInput {
        limit,
        cursor: Some(ProviderListCursor {
            updated_before: updated_before.to_string(),
            delivered: 10,
            seen_at: Some((1..=10).collect()),
            resume_after: None,
        }),
        ..list_input()
    };
    let search = |updated_before: &str, limit: usize| SearchPullRequestsInput {
        limit,
        cursor: Some(ProviderAcrossListCursor {
            updated_before: updated_before.to_string(),
            delivered: 10,
            seen_at: Some(
                (1..=10)
                    .map(|number| ProviderRepositoryNumber {
                        repository: "acme/web".to_string(),
                        number,
                    })
                    .collect(),
            ),
            resume_after: None,
        }),
        ..search_input()
    };
    let found = |batch: &GitHubPullRequestSearchBatch| {
        batch
            .items
            .iter()
            .map(|row| row.item.number)
            .collect::<Vec<_>>()
    };
    let tied = "2026-07-02T00:00:00Z";
    let listed = api
        .list_pull_requests(&context, &list(tied, 10))
        .await
        .unwrap();
    assert_eq!(numbers(&listed.items), (11..=20).collect::<Vec<_>>());
    let across = api
        .search_pull_requests(&context, &search(tied, 10))
        .await
        .unwrap();
    assert_eq!(found(&across), (11..=20).collect::<Vec<_>>());

    // Rows seen earlier that no longer match must not count as skipped, or the rest is lost.
    let moved = "2026-07-01T00:00:00Z";
    let listed = api
        .list_pull_requests(&context, &list(moved, 3))
        .await
        .unwrap();
    let searched = api
        .search_pull_requests(&context, &search(moved, 3))
        .await
        .unwrap();
    assert_eq!(numbers(&listed.items), vec![21, 22, 23]);
    assert_eq!(found(&searched), vec![21, 22, 23]);
    assert!(listed.truncated && searched.truncated);
}

// GitHubPullRequestApi.test.ts:2322
#[tokio::test]
async fn answers_a_search_that_found_nothing_with_nothing() {
    let github = harness(|_| ok(search_page(Vec::new(), false)));
    let input = ListPullRequestsInput {
        query: Some("fdsfklj".to_string()),
        ..list_input()
    };
    let batch = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert!(batch.items.is_empty());
    assert_eq!(github.calls().len(), 1);
}

fn search_is_down(call: &Call) -> Answer {
    if call.operation_name == "PullRequestSearch" {
        status(502, "Server Error")
    } else if is_membership(call) {
        ok(json!({ "data": {} }))
    } else {
        ok(list_page(plain(2, 1)))
    }
}

// GitHubPullRequestApi.test.ts:2343, :2368
#[tokio::test]
async fn lists_on_a_bad_gateway_but_never_for_a_text_search() {
    let github = harness(search_is_down);
    let batch = github
        .api
        .list_pull_requests(&context(), &list_input())
        .await
        .unwrap();
    assert_eq!(numbers(&batch.items), vec![1, 2]);

    let github = harness(search_is_down);
    let input = ListPullRequestsInput {
        query: Some("flaky".to_string()),
        ..list_input()
    };
    let error = github.api.list_pull_requests(&context(), &input).await;
    assert!(matches!(
        error,
        Err(GitHubPullRequestApiError::Api(GitHubApiError::Response(ref error))) if error.status == 502
    ));
    assert!(github.variables_of("PullRequestList").is_empty());
}

// GitHubPullRequestApi.test.ts:2397
#[tokio::test]
async fn keeps_state_and_involvement_filters_on_the_search_free_fallback() {
    let listing = rows(4, 1, |number| {
        let reviewer = if number == 2 {
            json!({ "__typename": "Team", "slug": "platform", "name": "Platform" })
        } else {
            json!({ "__typename": "User", "login": "bilal" })
        };
        json!({
            "state": if number == 4 { "OPEN" } else { "CLOSED" },
            "mergedAt": (number == 3).then_some("2026-07-03T00:00:00Z"),
            "reviewRequests": { "nodes": [{ "requestedReviewer": reviewer }] },
        })
    });
    let github = harness(fallback(vec![listing]));
    let input = ListPullRequestsInput {
        state: "closed".to_string(),
        involvement: PullRequestInvolvement::Reviewing,
        ..list_input()
    };
    let batch = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(numbers(&batch.items), vec![1, 2]);
    assert_eq!(searches(&github).len(), 1);
    assert!(!batch.continues);
}

// GitHubPullRequestApi.test.ts:2430
#[tokio::test]
async fn grows_the_search_free_fallback_until_it_fills_the_filtered_page() {
    let requested = |login: &str| {
        json!({ "reviewRequests": { "nodes": [
            { "requestedReviewer": { "__typename": "User", "login": login } },
        ] } })
    };
    let github = harness(fallback(vec![
        rows(3, 1, |_| requested("somebody-else")),
        rows(4, 1, |number| {
            requested(if number == 4 {
                "bilal"
            } else {
                "somebody-else"
            })
        }),
    ]));
    let input = ListPullRequestsInput {
        involvement: PullRequestInvolvement::Reviewing,
        limit: 2,
        ..list_input()
    };
    let batch = github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(numbers(&batch.items), vec![4]);
    let firsts: Vec<Value> = github
        .variables_of("PullRequestList")
        .into_iter()
        .map(|variables| variables["first"].clone())
        .collect();
    assert_eq!(firsts, vec![json!(3), json!(6)]);
    assert!(!batch.truncated);
}

// GitHubPullRequestApi.test.ts:2164
#[tokio::test]
async fn escapes_a_backslash_before_a_quote_in_a_listed_search() {
    let github = harness(fallback(Vec::new()));
    let input = ListPullRequestsInput {
        query: Some("a\\\" is:merged".to_string()),
        ..list_input()
    };
    github
        .api
        .list_pull_requests(&context(), &input)
        .await
        .unwrap();
    assert_eq!(
        searches(&github)[0],
        "is:pr is:open \"a\\\\\\\" is:merged\" sort:updated-desc repo:acme/web"
    );
}
