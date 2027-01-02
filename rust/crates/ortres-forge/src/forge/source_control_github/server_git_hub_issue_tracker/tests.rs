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
    IssueEventKind, IssueEventReferenceKind, IssueReactionContent, IssueReactionQuery,
    IssueScopeTarget, IssueSetStateQuery, IssueStateCategory, IssueTrackerApi, IssueUpdateQuery,
    PullRequestState,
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
              "isMinimized": false,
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
                  "reactors": { "totalCount": 0, "nodes": []                   }
                }
              ]
            },
            {
              "__typename": "IssueComment",
              "id": "IC_2",
              "author": { "__typename": "User", "login": "spammer", "avatarUrl": "https://avatars/spammer" },
              "body": "Buy followers.",
              "createdAt": "2026-07-02T01:00:00Z",
              "url": "https://github.com/acme/web/issues/42#issuecomment-2",
              "isMinimized": true,
              "reactionGroups": []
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

// GitHubIssueTracker.test.ts:263
#[tokio::test]
async fn writes_an_issue_lifecycle_without_mutating_pull_requests_or_foreign_comments() {
    let writes: Log<Value> = Log::default();
    let log = Arc::clone(&writes);
    let issue_state = Arc::new(Mutex::new((json!("OPEN"), Value::Null)));
    let api = tracker(move |sent| {
        if sent.is_graphql() {
            assert_eq!(sent.method, Method::POST);
            let operation = sent.operation();
            let variables = &sent.body["variables"];
            return match operation {
                "IssueStatuses" => no_statuses(),
                "IssueNodeId" | "IssueCommentScope" => {
                    assert_eq!(variables["owner"], "acme");
                    assert_eq!(variables["name"], "web");
                    let (state, reason) = issue_state.lock().unwrap().clone();
                    let issue = if variables["number"] == 42 {
                        json!({ "id": "I_42", "state": state, "stateReason": reason })
                    } else {
                        Value::Null
                    };
                    let mut data = json!({ "repository": { "issue": issue } });
                    if operation == "IssueCommentScope" {
                        data["node"] =
                            json!({ "__typename": "IssueComment", "issue": { "id": "I_other" } });
                    }
                    json!({ "data": data })
                }
                "AddReaction" | "RemoveReaction" => {
                    assert_eq!(
                        *variables,
                        json!({ "subjectId": "I_42", "content": "THUMBS_UP" })
                    );
                    log.lock().unwrap().push(json!(operation));
                    let field = if operation == "AddReaction" {
                        "addReaction"
                    } else {
                        "removeReaction"
                    };
                    json!({ "data": { field: { "reaction": { "content": "THUMBS_UP" } } } })
                }
                other => panic!("unexpected {other}"),
            };
        }
        let body = &sent.body;
        log.lock()
            .unwrap()
            .push(json!([sent.method.as_str(), sent.url, body]));
        if let Some(state) = body["state"].as_str() {
            let reason = body["state_reason"]
                .as_str()
                .map_or(Value::Null, |reason| json!(reason.to_uppercase()));
            *issue_state.lock().unwrap() = (json!(state.to_uppercase()), reason);
        }
        if sent.url.ends_with("/issues") {
            json!({ "number": 42, "html_url": "https://github.com/acme/web/issues/42" })
        } else if sent.method == Method::PATCH && body["title"] == "Dropped" {
            // What GitHub answers a caller without triage access: success, metadata untouched.
            json!({ "labels": [{ "name": "Bug" }], "assignees": [] })
        } else if sent.method == Method::PATCH {
            json!({ "labels": [], "assignees": [] })
        } else {
            json!({})
        }
    });
    let api: Arc<dyn IssueTrackerApi> = Arc::new(api);
    let target = |key: &str| target("github.com", key);
    let update = |key: &str,
                  title: &str,
                  body: Option<&str>,
                  labels: Option<&[&str]>,
                  assignees: Option<&[&str]>| {
        let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        IssueUpdateQuery {
            target: target(key),
            title: Some(title.into()),
            body: body.map(Into::into),
            labels: labels.map(names),
            assignees: assignees.map(names),
            held_assignees: None,
        }
    };
    let state = |key: &str, state: &str| IssueSetStateQuery {
        target: target(key),
        state: state.into(),
    };
    let comment = |key: &str, body: &str| IssueCommentQuery {
        target: target(key),
        body: body.into(),
    };
    let reaction = |subject: Option<&str>, reacted: bool| IssueReactionQuery {
        target: target("42"),
        subject_id: subject.map(Into::into),
        content: IssueReactionContent::ThumbsUp,
        reacted,
    };
    let failure = |result: Option<Result<(), IssueTrackerError>>| {
        let error = result.unwrap().unwrap_err();
        (error.operation, error.reason)
    };
    let failed = IssueTrackerErrorReason::Failed;
    let missing = IssueTrackerErrorReason::NotFound;

    let created = api
        .create(&IssueCreateQuery {
            target: scope("github.com"),
            title: "Fixture".into(),
            body: "Body".into(),
            labels: vec!["bug".into()],
            assignees: vec!["octocat".into()],
        })
        .unwrap()
        .await;
    assert_eq!(
        created,
        Ok(IssueCreateResult {
            key: "42".into(),
            display_key: "#42".into(),
            url: "https://github.com/acme/web/issues/42".into(),
        })
    );
    api.comment(&comment("42", "Comment"))
        .unwrap()
        .await
        .unwrap();
    api.update(&update(
        "42",
        "Updated",
        Some("Edited"),
        Some(&[]),
        Some(&[]),
    ))
    .unwrap()
    .await
    .unwrap();
    let dropped = update("42", "Dropped", None, Some(&["bug", "p1"]), None);
    let result = api.update(&dropped).unwrap().await;
    assert_eq!(failure(Some(result)), ("update".into(), failed));
    api.update(&update("42", "Dropped", None, Some(&["bug"]), Some(&[])))
        .unwrap()
        .await
        .unwrap();
    let result = api.set_state(&state("42", "closed")).unwrap().await;
    assert_eq!(failure(Some(result)), ("setState".into(), failed));
    api.set_state(&state("42", "Not planned"))
        .unwrap()
        .await
        .unwrap();
    // GitHub ignores a new reason on a closed issue, so it is refused instead of sent.
    let result = api.set_state(&state("42", "Completed")).unwrap().await;
    assert_eq!(failure(Some(result)), ("setState".into(), failed));
    for name in ["Open", "Duplicate", "Open"] {
        api.set_state(&state("42", name)).unwrap().await.unwrap();
    }
    for reacted in [true, false] {
        api.set_reaction(&reaction(None, reacted))
            .unwrap()
            .await
            .unwrap();
    }

    let result = api
        .update(&update("50", "Do not edit", None, None, None))
        .unwrap()
        .await;
    assert_eq!(failure(Some(result)), ("update".into(), missing));
    let result = api.set_state(&state("50", "Completed")).unwrap().await;
    assert_eq!(failure(Some(result)), ("setState".into(), missing));
    let result = api.comment(&comment("50", "Do not comment")).unwrap().await;
    assert_eq!(failure(Some(result)), ("comment".into(), missing));
    let foreign = reaction(Some("IC_other"), true);
    let result = api.set_reaction(&foreign).unwrap().await;
    assert_eq!(failure(Some(result)), ("setReaction".into(), failed));

    let issues = "https://api.github.com/repos/acme/web/issues";
    let one = "https://api.github.com/repos/acme/web/issues/42";
    let patch = |body: Value| json!(["PATCH", one, body]);
    assert_eq!(
        taken(&writes),
        [
            json!([
                "POST",
                issues,
                { "title": "Fixture", "body": "Body", "labels": ["bug"], "assignees": ["octocat"] }
            ]),
            json!(["POST", format!("{one}/comments"), { "body": "Comment" }]),
            patch(json!({ "title": "Updated", "body": "Edited", "labels": [], "assignees": [] })),
            patch(json!({ "title": "Dropped", "labels": ["bug", "p1"] })),
            patch(json!({ "title": "Dropped", "labels": ["bug"], "assignees": [] })),
            patch(json!({ "state": "closed", "state_reason": "not_planned" })),
            patch(json!({ "state": "open" })),
            patch(json!({ "state": "closed", "state_reason": "duplicate" })),
            patch(json!({ "state": "open" })),
            json!("AddReaction"),
            json!("RemoveReaction"),
        ]
    );
}

// GitHubIssueTracker.test.ts:434
#[tokio::test]
async fn moves_an_issue_between_the_repositorys_issue_statuses() {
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
    let writes: Log<Value> = Log::default();
    let log = Arc::clone(&writes);
    let api = tracker(
        move |sent| match sent.is_graphql().then(|| sent.operation()) {
            None => {
                log.lock()
                    .unwrap()
                    .push(json!([sent.method.as_str(), sent.url, sent.body]));
                json!({})
            }
            Some("IssueDetail") => fixture.clone(),
            Some("IssueStatuses") => json!({
                "data": {
                    "repository": {
                        "planningStatuses": { "nodes": statuses },
                        "issue": { "viewerCanSetStatus": false, "status": statuses[1] }
                    }
                }
            }),
            Some("IssueNodeId") => json!({
                "data": {
                    "repository": { "issue": { "id": "I_42", "state": "OPEN", "stateReason": null } }
                }
            }),
            Some(operation) => {
                log.lock()
                    .unwrap()
                    .push(json!([operation, sent.body["variables"]]));
                json!({ "data": { "setIssueStatus": { "clientMutationId": null } } })
            }
        },
    );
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

    let move_to = |state: &str| IssueSetStateQuery {
        target: target("github.com", "42"),
        state: state.into(),
    };
    api.set_state(&context(), &move_to("Backlog"))
        .await
        .unwrap();
    // Closing as a duplicate through a status needs the original issue, so it closes over REST.
    api.set_state(&context(), &move_to("Duplicate"))
        .await
        .unwrap();
    let refused = api
        .set_state(&context(), &move_to("Open"))
        .await
        .unwrap_err();
    assert_eq!(refused.operation, "setState");
    assert_eq!(refused.reason, IssueTrackerErrorReason::Failed);
    assert_eq!(
        taken(&writes),
        [
            json!(["SetIssueStatus", { "issueId": "I_42", "statusId": "IS_1" }]),
            json!([
                "PATCH",
                "https://api.github.com/repos/acme/web/issues/42",
                { "state": "closed", "state_reason": "duplicate" }
            ]),
        ]
    );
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
    // A comment a maintainer hid on GitHub does not reach readers or agents.
    assert_eq!(
        issue
            .comments
            .iter()
            .map(|comment| comment.id.as_str())
            .collect::<Vec<_>>(),
        ["IC_1"]
    );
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

// GitHubIssueTracker.test.ts:634
#[tokio::test]
async fn offers_yaml_issue_forms_when_blank_issues_are_disabled() {
    let form = r#"name: Bug report
description: Report broken behavior.
title: "[Bug]: "
labels: [bug, needs-triage]
assignees: "octocat, theo"
body:
  - type: markdown
    attributes:
      value: Search existing issues first.
  - type: checkboxes
    attributes:
      label: Before submitting
      options:
        - label: I searched existing issues.
          required: true
  - type: dropdown
    attributes:
      label: Area
      description: Which part is affected?
      options: [Web, Server]
      default: 1
    validations:
      required: true
  - type: textarea
    attributes:
      label: Steps to reproduce
      placeholder: Start the app.
  - type: input
    attributes:
      label: Version
      value: main
  - type: upload
    attributes:
      label: Supporting files
      description: Redact secrets before uploading.
"#;
    let blob = |text: &str, truncated: bool| json!({ "__typename": "Blob", "isTruncated": truncated, "text": text });
    let repository = |truncated: bool| {
        let config = blob(
            r#""blank_issues_enabled": false # use a template"#,
            truncated,
        );
        json!({
            "issueTemplates": [],
            "templateDirectory": {
                "__typename": "Tree",
                "entries": [
                    { "name": "config.yml", "object": config },
                    { "name": "bug_report.yml", "object": blob(form, false) },
                    {
                        "name": "empty_name.yml",
                        "object": blob("name: \"\"\ndescription: Empty name\nbody: []", false)
                    },
                    {
                        "name": "blank_name.yml",
                        "object": blob("name: \"   \"\ndescription: Blank name\nbody: []", false)
                    },
                    {
                        "name": "invalid.yml",
                        "object": blob("name: Missing required metadata\nbody: []", false)
                    },
                ]
            }
        })
    };
    let listing = |truncated: bool| {
        let repository = repository(truncated);
        tracker(move |sent| {
            assert_eq!(sent.operation(), "IssueTemplates");
            json!({ "data": { "repository": repository } })
        })
    };
    let result = listing(false)
        .list_templates(&context(), &scope("github.com"))
        .await
        .unwrap();
    assert!(!result.blank_issues_enabled);
    assert_eq!(result.templates.len(), 1);
    let template = &result.templates[0];
    assert_eq!(
        (
            template.key.as_str(),
            template.name.as_str(),
            template.about.as_str(),
            template.title.as_str(),
        ),
        (
            "bug_report.yml",
            "Bug report",
            "Report broken behavior.",
            "[Bug]: "
        )
    );
    assert_eq!(template.labels, ["bug", "needs-triage"]);
    assert_eq!(template.assignees, ["octocat", "theo"]);
    assert_eq!(
        template.body,
        "Search existing issues first.\n\n### Before submitting\n\n\
         - [ ] I searched existing issues. (required)\n\n### Area\n\n\
         Which part is affected?\n\nRequired.\n\nChoose one:\n\n- Web\n\
         - Server (default)\n\n### Steps to reproduce\n\nExample:\n> Start the app.\n\n\
         ### Version\n\nmain\n\n### Supporting files\n\nRedact secrets before uploading."
    );
    let error = listing(true)
        .list_templates(&context(), &scope("github.com"))
        .await
        .unwrap_err();
    assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
    assert_eq!(
        error.detail,
        "GitHub returned incomplete issue template contents."
    );
}

#[tokio::test]
async fn refuses_templates_and_candidates_of_a_missing_repository() {
    let api = tracker(|_| json!({ "data": { "repository": null } }));
    let templates = api
        .list_templates(&context(), &scope("github.com"))
        .await
        .unwrap_err();
    assert_eq!(templates.reason, IssueTrackerErrorReason::NotFound);
    let candidates = api
        .list_candidates(&context(), &scope("github.com"))
        .await
        .unwrap_err();
    assert_eq!(candidates.reason, IssueTrackerErrorReason::NotFound);
}
