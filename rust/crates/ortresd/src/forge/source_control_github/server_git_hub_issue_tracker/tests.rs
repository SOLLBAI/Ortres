#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Mutex;

use futures::StreamExt as _;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_core::server_source_control_rate_limit;
use crate::forge::source_control_github::server_git_hub_app_sign_in::{
    Dependencies, GitHubAppSignIn,
};
use crate::forge::source_control_github::server_git_hub_credentials::{
    BoxFuture, GitHubCredentials, HostSettings,
};
use crate::forge::source_control_github::server_git_hub_quota;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestPolicy;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::server_issue_tracker::{
    IssueEventKind, IssueEventReferenceKind, IssueScopeTarget, IssueStateCategory, PullRequestState,
};
use crate::server_source_control_host::SourceControlProcessOutput;

const NOW: i64 = 1_791_201_600_000;

fn detail_response() -> Value {
    serde_json::from_str(
        r##"{
  "data": {
    "viewer": { "login": "julius" },
    "repository": {
      "viewerPermission": "TRIAGE",
      "issue": {
        "__typename": "Issue",
        "number": 42,
        "title": "Composer loses focus",
        "url": "https://github.com/acme/web/issues/42",
        "author": {
          "__typename": "User",
          "login": "octocat",
          "avatarUrl": "https://avatars/octocat",
          "name": "Octo Cat"
        },
        "state": "CLOSED",
        "stateReason": "DUPLICATE",
        "createdAt": "2026-07-01T00:00:00Z",
        "updatedAt": "2026-07-03T00:00:00Z",
        "closedAt": "2026-07-03T00:00:00Z",
        "comments": {
          "totalCount": 3,
          "pageInfo": { "hasPreviousPage": true, "startCursor": "Y3Vyc29y" },
          "nodes": [
            {
              "__typename": "IssueComment",
              "id": "IC_1",
              "author": { "__typename": "User", "login": "julius", "avatarUrl": "https://avatars/julius" },
              "body": "Repro attached.",
              "createdAt": "2026-07-02T00:00:00Z",
              "url": "https://github.com/acme/web/issues/42#issuecomment-1",
              "reactionGroups": [
                {
                  "content": "THUMBS_UP",
                  "viewerHasReacted": true,
                  "reactors": {
                    "totalCount": 2,
                    "nodes": [
                      { "__typename": "User", "login": "julius" },
                      { "__typename": "User", "login": "theo" }
                    ]
                  }
                },
                {
                  "content": "EYES",
                  "viewerHasReacted": false,
                  "reactors": { "totalCount": 0, "nodes": [] }
                }
              ]
            }
          ]
        },
        "assignees": {
          "pageInfo": { "hasNextPage": false, "endCursor": null },
          "nodes": [{ "login": "theo", "name": null, "avatarUrl": "https://avatars/julius" }]
        },
        "labels": {
          "pageInfo": { "hasNextPage": true, "endCursor": "labels-next" },
          "nodes": [{ "name": "bug", "color": "d73a4a" }, null]
        },
        "body": "Typing in the composer drops focus after a paste.",
        "viewerCanUpdate": false,
        "viewerCanClose": false,
        "viewerCanReopen": true,
        "reactionGroups": [],
        "closedByPullRequestsReferences": {
          "pageInfo": { "hasNextPage": true, "endCursor": "links-next" },
          "nodes": [
            {
              "number": 50,
              "title": "fix(web): keep composer focus",
              "url": "https://github.com/acme/web/pull/50",
              "state": "MERGED",
              "isDraft": false,
              "repository": { "nameWithOwner": "acme/web" }
            }
          ]
        },
        "timelineItems": {
          "nodes": [
            {
              "__typename": "LabeledEvent",
              "id": "LE_1",
              "createdAt": "2026-07-01T01:00:00Z",
              "actor": { "__typename": "User", "login": "theo", "avatarUrl": "https://avatars/theo" },
              "label": { "name": "bug" }
            },
            {
              "__typename": "CrossReferencedEvent",
              "id": "CRE_1",
              "createdAt": "2026-07-02T01:00:00Z",
              "actor": { "__typename": "User", "login": "julius", "avatarUrl": "https://avatars/julius" },
              "source": {
                "__typename": "PullRequest",
                "number": 50,
                "title": "fix(web): keep composer focus",
                "url": "https://github.com/acme/web/pull/50",
                "state": "MERGED",
                "isDraft": false,
                "repository": { "nameWithOwner": "acme/web" }
              }
            },
            { "__typename": "MentionedEvent", "id": "ME_1", "createdAt": "2026-07-02T02:00:00Z" },
            {
              "__typename": "ClosedEvent",
              "id": "CE_1",
              "createdAt": "2026-07-03T00:00:00Z",
              "actor": null
            }
          ]
        }
      }
    }
  }
}"##,
    )
    .unwrap()
}

/// A repository GitHub has not given issue statuses yet.
fn no_statuses() -> Value {
    json!({
        "data": {
            "repository": {
                "planningStatuses": null,
                "issue": { "viewerCanSetStatus": true, "status": null }
            }
        }
    })
}

fn whole_page(nodes: Value) -> Value {
    json!({ "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes })
}

struct NoSettings;

impl HostSettings for NoSettings {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }
    fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }
}

struct Sent {
    method: Method,
    url: String,
    body: Value,
}

impl Sent {
    fn is_graphql(&self) -> bool {
        self.url.ends_with("/graphql")
    }

    /// The operation the document itself names.
    fn operation(&self) -> &str {
        let query = self.body["query"].as_str().unwrap();
        let (_, rest) = query.split_once(' ').unwrap();
        rest.split(['(', '{']).next().unwrap()
    }
}

/// `GitHubIssueTracker.make` over a transport that answers with `respond`.
fn tracker(respond: impl Fn(&Sent) -> Value + Send + Sync + 'static) -> GitHubIssueTracker {
    let http: HttpClient = Arc::new(move |request| {
        let sent = Sent {
            method: request.method,
            url: request.url,
            body: serde_json::from_slice(&request.body.unwrap()).unwrap(),
        };
        let answer = HttpResponse {
            status: 200,
            headers: HashMap::from([("content-type".into(), "application/json".into())]),
            body: futures::stream::iter([Ok(respond(&sent).to_string().into_bytes())]).boxed(),
        };
        Box::pin(async move { Ok(answer) })
    });
    let credentials = GitHubCredentials::make(
        Arc::new(NoSettings),
        Arc::new(|_| {
            Box::pin(async {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout: "test-token".to_string(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }),
        HashMap::new(),
        "/".to_string(),
    );
    let sign_in = GitHubAppSignIn::make(Dependencies {
        settings: Arc::new(NoSettings),
        http_client: Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
        client_id: None,
        now: Arc::new(|| 0.0),
        sleep: Arc::new(|_| Box::pin(async {})),
    });
    let policy = Arc::new(GitHubRequestPolicy::make_with_clock(
        Arc::new(credentials),
        Arc::new(sign_in),
        Arc::new(server_git_hub_quota::layer()),
        Arc::new(server_source_control_rate_limit::make_with_clock(Box::new(
            || NOW,
        ))),
        Box::new(|| NOW),
    ));
    GitHubIssueTracker::make(
        Arc::new(GitHubRest::make(Arc::clone(&http), Arc::clone(&policy))),
        Arc::new(GitHubGraphQlClient::layer(http, policy)),
    )
}

fn context() -> GitHubRequestContext {
    GitHubRequestContext::default()
}

fn scope(host: &str) -> IssueScopeTarget {
    IssueScopeTarget {
        cwd: "/w".into(),
        host: host.into(),
        scope: "acme/web".into(),
    }
}

fn target(host: &str, key: &str) -> IssueTarget {
    IssueTarget {
        cwd: "/w".into(),
        host: host.into(),
        scope: "acme/web".into(),
        key: key.into(),
    }
}

fn open_issues(host: &str) -> IssueListQuery {
    IssueListQuery {
        target: scope(host),
        involvement: IssueInvolvementFilter::All,
        state: IssueListState::Open,
        limit: 10,
        query: None,
        labels: None,
        assignee: None,
        sort: IssueListSort::Updated,
        cursor: None,
        refresh: None,
    }
}

type Log<T> = Arc<Mutex<Vec<T>>>;

fn taken<T>(log: &Log<T>) -> Vec<T> {
    std::mem::take(&mut log.lock().unwrap())
}

// GitHubIssueTracker.test.ts:238
#[tokio::test]
async fn reads_only_the_fields_needed_to_link_a_github_issue_and_rejects_missing_issues() {
    let requests = Log::default();
    let answering = |issue: Value| {
        let requests = Arc::clone(&requests);
        tracker(move |sent| {
            requests
                .lock()
                .unwrap()
                .push(sent.body["variables"].clone());
            json!({ "data": { "repository": { "issue": issue } } })
        })
    };
    let url = "https://github.com/acme/web/issues/42";
    let found = answering(json!({ "number": 42, "title": "Fixture issue", "url": url }));
    let target = target("github.com", "42");
    assert_eq!(
        found.get_issue_link(&context(), &target).await,
        Ok(TrackerIssueLink {
            display_key: "#42".into(),
            title: "Fixture issue".into(),
            url: url.into(),
        })
    );
    let missing = answering(Value::Null);
    let error = missing.get_issue_link(&context(), &target).await;
    assert_eq!(error.unwrap_err().reason, IssueTrackerErrorReason::NotFound);
    let variables = json!({ "owner": "acme", "name": "web", "number": 42 });
    assert_eq!(taken(&requests), [variables.clone(), variables]);
}

// GitHubIssueTracker.test.ts:263, the create and comment steps; the rest of the lifecycle is
// written by the second part of the file.
#[tokio::test]
async fn files_and_comments_without_mutating_pull_requests() {
    let writes = Log::default();
    let log = Arc::clone(&writes);
    let api = tracker(move |sent| {
        if sent.is_graphql() {
            assert_eq!(sent.method, Method::POST);
            assert_eq!(sent.operation(), "IssueNodeId");
            let variables = &sent.body["variables"];
            assert_eq!(variables["owner"], "acme");
            assert_eq!(variables["name"], "web");
            let issue = if variables["number"] == 42 {
                json!({ "id": "I_42", "state": "OPEN", "stateReason": null })
            } else {
                Value::Null
            };
            return json!({ "data": { "repository": { "issue": issue } } });
        }
        log.lock()
            .unwrap()
            .push(json!([sent.method.as_str(), sent.url, sent.body]));
        json!({ "number": 42, "html_url": "https://github.com/acme/web/issues/42" })
    });
    let created = api
        .create(
            &context(),
            &IssueCreateQuery {
                target: scope("github.com"),
                title: "Fixture".into(),
                body: "Body".into(),
                labels: vec!["bug".into()],
                assignees: vec!["octocat".into()],
            },
        )
        .await;
    assert_eq!(
        created,
        Ok(IssueCreateResult {
            key: "42".into(),
            display_key: "#42".into(),
            url: "https://github.com/acme/web/issues/42".into(),
        })
    );
    let comment = |key: &str, body: &str| IssueCommentQuery {
        target: target("github.com", key),
        body: body.into(),
    };
    let commented = api.comment(&context(), &comment("42", "Comment")).await;
    assert_eq!(commented, Ok(()));
    let refused = api
        .comment(&context(), &comment("50", "Do not comment"))
        .await
        .unwrap_err();
    assert_eq!(refused.operation, "comment");
    assert_eq!(refused.reason, IssueTrackerErrorReason::NotFound);
    assert_eq!(
        taken(&writes),
        [
            json!([
                "POST",
                "https://api.github.com/repos/acme/web/issues",
                { "title": "Fixture", "body": "Body", "labels": ["bug"], "assignees": ["octocat"] }
            ]),
            json!([
                "POST",
                "https://api.github.com/repos/acme/web/issues/42/comments",
                { "body": "Comment" }
            ]),
        ]
    );
}

// GitHubIssueTracker.test.ts:434, the read; the moves are written by the second part of the file.
#[tokio::test]
async fn reads_an_issue_with_the_repositorys_issue_statuses() {
    let status = |id: &str, name: &str, key: &str, reason: Option<&str>| {
        let state = if reason.is_none() { "OPEN" } else { "CLOSED" };
        json!({
            "id": id,
            "name": name,
            "category": { "key": key, "state": state, "stateReason": reason }
        })
    };
    let statuses = json!([
        status("IS_1", "Backlog", "backlog", None),
        status("IS_2", "In review", "started", None),
        status("IS_3", "Done", "completed", Some("COMPLETED")),
        status("IS_4", "Duplicate", "duplicate", Some("DUPLICATE")),
    ]);
    let mut fixture = detail_response();
    let issue = &mut fixture["data"]["repository"]["issue"];
    issue["state"] = json!("OPEN");
    issue["stateReason"] = Value::Null;
    issue["labels"] = whole_page(json!([]));
    issue["closedByPullRequestsReferences"] = whole_page(json!([]));
    let api = tracker(move |sent| match sent.operation() {
        "IssueDetail" => fixture.clone(),
        "IssueStatuses" => json!({
            "data": {
                "repository": {
                    "planningStatuses": { "nodes": statuses },
                    "issue": { "viewerCanSetStatus": false, "status": statuses[1] }
                }
            }
        }),
        other => panic!("unexpected {other}"),
    });
    let issue = api
        .get_issue(&context(), &target("github.com", "42"))
        .await
        .unwrap();
    assert_eq!(
        json!(issue.summary.state),
        json!({ "category": "open", "name": "In review" })
    );
    assert_eq!(
        json!(issue.states),
        json!([
            { "category": "open", "name": "Backlog" },
            { "category": "open", "name": "In review" },
            { "category": "closed", "name": "Done", "closeReason": "completed" },
            { "category": "closed", "name": "Duplicate", "closeReason": "duplicate" },
        ])
    );
    assert!(!issue.viewer_permissions.set_state);
}

// GitHubIssueTracker.test.ts:529
#[tokio::test]
async fn never_names_issue_statuses_to_an_enterprise_server() {
    let queries = Log::default();
    let log = Arc::clone(&queries);
    let api = tracker(move |sent| {
        let query = sent.body["query"].as_str().unwrap().to_string();
        let is_search = query.contains("query IssueSearch");
        log.lock().unwrap().push(query);
        if is_search {
            return json!({ "data": { "search": whole_page(json!([])) } });
        }
        let mut detail = detail_response();
        let issue = &mut detail["data"]["repository"]["issue"];
        issue["labels"] = whole_page(json!([]));
        issue["closedByPullRequestsReferences"] = whole_page(json!([]));
        detail
    });
    let host = "ghe.example.com";
    api.list_issues(&context(), &open_issues(host))
        .await
        .unwrap();
    api.get_issue(&context(), &target(host, "42"))
        .await
        .unwrap();
    let queries = taken(&queries);
    assert_eq!(queries.len(), 2);
    for query in queries {
        assert!(!query.to_lowercase().contains("status"), "{query}");
    }
}

// GitHubIssueTracker.test.ts:569
#[tokio::test]
async fn lists_issues_without_statuses_when_github_refuses_the_status_fields() {
    let operations = Log::default();
    let log = Arc::clone(&operations);
    let api = tracker(move |sent| {
        let operation = sent.operation().to_string();
        let refused = operation == "IssueSearchWithStatus";
        log.lock().unwrap().push(operation);
        if refused {
            json!({
                "data": null,
                "errors": [{ "message": "Field 'status' doesn't exist on type 'Issue'" }]
            })
        } else {
            json!({ "data": { "search": whole_page(json!([])) } })
        }
    });
    let listing = api
        .list_issues(&context(), &open_issues("github.com"))
        .await
        .unwrap();
    assert_eq!(listing.items, []);
    assert_eq!(taken(&operations), ["IssueSearchWithStatus", "IssueSearch"]);
}

// GitHubIssueTracker.test.ts:610
#[tokio::test]
async fn asks_search_for_the_labels_assignee_and_order_a_listing_names() {
    let seen = Log::default();
    let log = Arc::clone(&seen);
    let api = tracker(move |sent| {
        log.lock().unwrap().push(sent.body["variables"].clone());
        detail_response()
    });
    let answer = api
        .list_issues(
            &context(),
            &IssueListQuery {
                labels: Some(vec!["needs \"repro\"".into()]),
                assignee: Some("theo".into()),
                sort: IssueListSort::Created,
                ..open_issues("github.com")
            },
        )
        .await;
    // The canned answer is not a search result; only the query sent matters here.
    assert_eq!(
        answer.unwrap_err().detail,
        "GitHub returned an unreadable listIssues response."
    );
    assert_eq!(
        taken(&seen),
        [json!({
            "q": r#"is:issue repo:acme/web is:open label:"needs \"repro\"" assignee:"theo" sort:created-desc"#,
            "rows": 10
        })]
    );
}

/// `tracker` of the TypeScript test: a detail read whose labels and links have a second page.
fn paged_tracker(seen: &Log<Value>) -> GitHubIssueTracker {
    let seen = Arc::clone(seen);
    tracker(move |sent| {
        if sent.operation() == "IssueStatuses" {
            return no_statuses();
        }
        let variables = sent.body["variables"].clone();
        let is_page = variables.get("labelsCursor").is_some();
        seen.lock().unwrap().push(variables);
        if !is_page {
            return detail_response();
        }
        json!({
            "data": {
                "repository": {
                    "issue": {
                        "labels": whole_page(json!([{ "name": "needs repro", "color": "ffffff" }])),
                        "closedByPullRequestsReferences": whole_page(json!([{
                            "number": 61,
                            "title": "fix(web): restore focus after paste",
                            "url": "https://github.com/acme/web/pull/61",
                            "state": "OPEN",
                            "isDraft": true,
                            "repository": { "nameWithOwner": "acme/web" }
                        }]))
                    }
                }
            }
        })
    })
}

// GitHubIssueTracker.test.ts:754
#[tokio::test]
async fn maps_a_detail_read_to_the_neutral_issue_shape() {
    let seen = Log::default();
    let issue = paged_tracker(&seen)
        .get_issue(&context(), &target("github.com", "42"))
        .await
        .unwrap();
    assert_eq!(
        taken(&seen),
        [
            json!({ "owner": "acme", "name": "web", "number": 42 }),
            json!({
                "owner": "acme",
                "name": "web",
                "number": 42,
                "labelsCursor": "labels-next",
                "assigneesCursor": null,
                "closingPullRequestsCursor": "links-next",
                "withLabels": true,
                "withAssignees": false,
                "withClosingPullRequests": true
            }),
        ]
    );
    let summary = &issue.summary;
    assert_eq!(
        (&*summary.key, &*summary.display_key, &*summary.title),
        ("42", "#42", "Composer loses focus")
    );
    assert_eq!(
        issue.body,
        "Typing in the composer drops focus after a paste."
    );
    assert_eq!(
        json!(summary.state),
        json!({ "category": "closed", "name": "Duplicate", "closeReason": "duplicate" })
    );
    assert_eq!(summary.state.category, IssueStateCategory::Closed);
    assert_eq!(
        json!(issue.states),
        json!([
            { "category": "open", "name": "Open" },
            { "category": "closed", "name": "Completed", "closeReason": "completed" },
            { "category": "closed", "name": "Not planned", "closeReason": "not-planned" },
            { "category": "closed", "name": "Duplicate", "closeReason": "duplicate" },
        ])
    );
    assert_eq!(
        json!(summary.author),
        json!({
            "login": "octocat",
            "name": "Octo Cat",
            "avatarUrl": "https://avatars/octocat"
        })
    );
    assert_eq!(summary.assignees.len(), 1);
    assert_eq!(summary.assignees[0].login, "theo");
    assert_eq!(
        json!(summary.labels),
        json!([
            { "name": "bug", "color": "d73a4a" },
            { "name": "needs repro", "color": "ffffff" },
        ])
    );
    assert_eq!(summary.comment_count, 3);
    assert_eq!(issue.viewer.as_deref(), Some("julius"));
    // Triage may label, assign, close and reopen; `viewerCanUpdate: false` withholds edits.
    assert_eq!(
        json!(issue.viewer_permissions),
        json!({
            "setState": true,
            "edit": false,
            "labels": true,
            "assignees": true,
            "comment": true
        })
    );
    assert_eq!(issue.comments_cursor.as_deref(), Some("Y3Vyc29y"));
    // The viewer is left out of `actors` and shown as "You"; an empty group is dropped.
    assert_eq!(
        json!(issue.comments[0].reactions),
        json!([
            { "content": "thumbs-up", "count": 2, "actors": ["theo"], "viewerHasReacted": true }
        ])
    );
    // The closing reference wins over the cross-reference sighting of the same pull request, and
    // one past the first page, with no timeline sighting, still shows.
    assert_eq!(
        json!(issue.linked_pull_requests),
        json!([
            {
                "repository": "acme/web",
                "number": 50,
                "title": "fix(web): keep composer focus",
                "url": "https://github.com/acme/web/pull/50",
                "state": "merged",
                "isDraft": false,
                "closesIssue": true
            },
            {
                "repository": "acme/web",
                "number": 61,
                "title": "fix(web): restore focus after paste",
                "url": "https://github.com/acme/web/pull/61",
                "state": "open",
                "isDraft": true,
                "closesIssue": true
            },
        ])
    );
    assert_eq!(
        issue.linked_pull_requests[0].state,
        PullRequestState::Merged
    );
    // An event kind this page has no vocabulary for is dropped rather than guessed at.
    let events: Vec<_> = issue
        .events
        .iter()
        .map(|event| (event.kind, event.detail.as_deref()))
        .collect();
    assert_eq!(
        events,
        [
            (IssueEventKind::Labeled, Some("bug")),
            (IssueEventKind::Referenced, Some("acme/web#50")),
            (IssueEventKind::Closed, None),
        ]
    );
    // A cross-reference keeps what a surface needs to open its source, not only a label.
    let reference = issue.events[1].reference.as_ref().unwrap();
    assert_eq!(reference.repository, "acme/web");
    assert_eq!(reference.number, 50);
    assert_eq!(reference.kind, IssueEventReferenceKind::PullRequest);
    assert_eq!(reference.url, "https://github.com/acme/web/pull/50");
}

#[tokio::test]
async fn gives_up_on_an_issue_whose_pages_never_end() {
    let asked = Arc::new(Mutex::new(0));
    let count = Arc::clone(&asked);
    let api = tracker(move |sent| match sent.operation() {
        "IssueStatuses" => no_statuses(),
        "IssueDetail" => detail_response(),
        _ => {
            *count.lock().unwrap() += 1;
            let issue = &detail_response()["data"]["repository"]["issue"];
            json!({
                "data": {
                    "repository": {
                        "issue": {
                            "labels": issue["labels"],
                            "closedByPullRequestsReferences":
                                issue["closedByPullRequestsReferences"]
                        }
                    }
                }
            })
        }
    });
    let error = api
        .get_issue(&context(), &target("github.com", "42"))
        .await
        .unwrap_err();
    assert_eq!(
        error.detail,
        "GitHub did not return complete issue labels, assignees or linked pull requests."
    );
    assert_eq!(*asked.lock().unwrap(), 1);
}

#[tokio::test]
async fn reads_older_comments_and_the_viewer() {
    let api = tracker(|sent| {
        if sent.operation() == "IssueViewer" {
            assert_eq!(sent.body["variables"], json!({}));
            return json!({ "data": { "viewer": { "login": "julius" } } });
        }
        assert_eq!(
            sent.body["variables"],
            json!({ "owner": "acme", "name": "web", "number": 42, "cursor": "Y3Vyc29y" })
        );
        let comments = &detail_response()["data"]["repository"]["issue"]["comments"];
        json!({
            "data": {
                "viewer": { "login": "julius" },
                "repository": { "issue": { "comments": {
                    "pageInfo": comments["pageInfo"],
                    "nodes": comments["nodes"]
                } } }
            }
        })
    });
    let viewer = api.get_viewer(&context(), "github.com").await;
    assert_eq!(viewer.as_deref(), Ok("julius"));
    let page = api
        .get_comments(
            &context(),
            &IssueCommentsQuery {
                target: target("github.com", "42"),
                cursor: "Y3Vyc29y".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(page.comments.len(), 1);
    assert_eq!(page.comments[0].id, "IC_1");
    assert_eq!(page.next_cursor.as_deref(), Some("Y3Vyc29y"));
}

#[test]
fn addresses_only_repositories_and_issue_numbers_github_can_have() {
    let address = issue("acme/web.js", "7", "getIssue").unwrap();
    assert_eq!(address.path, "repos/acme/web.js/issues/7");
    for scope in [
        "acme",
        "acme/..",
        "acme/.",
        "-acme/web",
        "acme/web/x",
        "a/b\n",
    ] {
        let error = repository(scope, "create").unwrap_err();
        assert_eq!(
            error.detail,
            "A repository was named that GitHub cannot address."
        );
        assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
    }
    for key in [
        "",
        "0",
        "07",
        "+7",
        "-7",
        "7a",
        "2147483648",
        "99999999999999999999",
    ] {
        let error = issue("acme/web", key, "getIssue").unwrap_err();
        assert_eq!(error.reason, IssueTrackerErrorReason::NotFound, "{key}");
    }
    assert!(issue("acme/web", "2147483647", "getIssue").is_ok());
}

#[test]
fn quotes_every_word_of_a_search() {
    let query = search_query(&IssueListQuery {
        involvement: IssueInvolvementFilter::Mentioned {
            viewer: "theo".into(),
        },
        state: IssueListState::All,
        query: Some("  is:pr a\\b\u{a0}c ".into()),
        ..open_issues("github.com")
    });
    assert_eq!(
        query,
        r#"is:issue repo:acme/web mentions:theo sort:updated-desc "is:pr" "a\\b" "c""#
    );
}

#[test]
fn compares_names_as_sets() {
    let names = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    assert!(same_names(&names(&[" Bug", "bug"]), &names(&["bug"])));
    assert!(!same_names(&names(&["bug", "p1"]), &names(&["bug"])));
    assert!(same_names(&[], &[]));
}
