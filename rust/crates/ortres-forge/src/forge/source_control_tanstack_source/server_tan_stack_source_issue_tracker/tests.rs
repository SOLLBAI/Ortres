#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use futures::{StreamExt, stream};
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::testing::credentials;

type Writes = Arc<Mutex<Vec<(String, String, Value)>>>;

struct Fake {
    tracker: TanStackSourceIssueTracker,
    paths: Arc<Mutex<Vec<String>>>,
    writes: Writes,
}

fn target() -> IssueScopeTarget {
    IssueScopeTarget {
        cwd: "/repo".to_owned(),
        host: "source.tanstack.com".to_owned(),
        scope: "TanStack/ai".to_owned(),
    }
}

fn issue(key: &str) -> IssueTarget {
    let at = target();
    IssueTarget {
        cwd: at.cwd,
        host: at.host,
        scope: at.scope,
        key: key.to_owned(),
    }
}

/// A source that answers each read by its path, and takes every write.
fn with_api(routes: Vec<(&'static str, Value)>) -> Fake {
    let paths: Arc<Mutex<Vec<String>>> = Arc::default();
    let writes: Writes = Arc::default();
    let (seen, written) = (Arc::clone(&paths), Arc::clone(&writes));
    let client: HttpClient = Arc::new(move |request| {
        let url = request.url.to_string();
        let path = url
            .split_once("/api/v1")
            .map_or_else(|| url.clone(), |(_, path)| path.to_owned());
        seen.lock().unwrap().push(path.clone());
        let body = if request.method == Method::GET {
            let answer = routes.iter().find(|(route, _)| *route == path);
            answer
                .unwrap_or_else(|| panic!("unexpected {path}"))
                .1
                .to_string()
        } else {
            let body = request.body.as_deref().unwrap_or_default();
            written.lock().unwrap().push((
                request.method.to_string(),
                path,
                serde_json::from_slice(body).unwrap(),
            ));
            "{}".to_owned()
        };
        Box::pin(async move {
            Ok(HttpResponse {
                status: 200,
                headers: Default::default(),
                body: stream::iter([Ok(body.into_bytes())]).boxed(),
            })
        })
    });
    let api = Arc::new(TanStackSourceApi::make(client, credentials()));
    Fake {
        tracker: TanStackSourceIssueTracker::make(api),
        paths,
        writes,
    }
}

fn row(number: i64, state: &str, created_at: i64) -> Value {
    json!({
        "number": number,
        "title": format!("Issue {number}"),
        "state": state,
        "author": "alice",
        "labels": ["bug"],
        "assignees": ["bob"],
        "comments": 1,
        "createdAt": created_at,
    })
}

fn listing(state: IssueListState, limit: u32, cursor: Option<String>) -> IssueListQuery {
    IssueListQuery {
        target: target(),
        involvement: IssueInvolvementFilter::All,
        state,
        limit,
        query: None,
        labels: None,
        assignee: None,
        sort: crate::server_issue_tracker::IssueListSort::Created,
        cursor,
        refresh: None,
    }
}

fn keys(page: &TrackerIssuePage) -> Vec<&str> {
    page.items.iter().map(|issue| issue.key.as_str()).collect()
}

// TanStackSourceIssueTracker.test.ts:50
#[tokio::test]
async fn lists_open_and_closed_issues_together_newest_first_under_one_cursor_each() {
    let fake = with_api(vec![
        (
            "/repos/TanStack/ai/issues?state=open",
            json!({ "items": [row(3, "open", 30)], "next": "o2" }),
        ),
        (
            "/repos/TanStack/ai/issues?state=closed",
            json!({ "items": [row(4, "closed", 40)], "next": null }),
        ),
        (
            "/repos/TanStack/ai/issues?state=open&cursor=o2",
            json!({ "items": [row(1, "open", 10)], "next": null }),
        ),
    ]);
    let first = fake
        .tracker
        .list(&listing(IssueListState::All, 2, None))
        .await
        .unwrap();
    assert_eq!(keys(&first), ["4", "3"]);
    assert_eq!(first.items[0].state.category, IssueStateCategory::Closed);
    assert_eq!(first.items[1].state.category, IssueStateCategory::Open);
    assert_eq!(
        first.items[0].url,
        "https://source.tanstack.com/@TanStack/ai/issues/4"
    );
    let cursor = first.next_cursor.expect("a next page");
    let second = fake
        .tracker
        .list(&listing(IssueListState::All, 2, Some(cursor)))
        .await
        .unwrap();
    assert_eq!(keys(&second), ["1"]);
    assert_eq!(second.next_cursor, None);
    // The closed listing had ended, so it is not read again.
    let paths = fake.paths.lock().unwrap();
    let closed = paths.iter().filter(|path| path.contains("state=closed"));
    assert_eq!(closed.count(), 1);
}

// TanStackSourceIssueTracker.test.ts:95
#[tokio::test]
async fn reads_comments_events_and_the_pull_requests_that_fix_it_hiding_held_entries() {
    let mut detail = row(2219, "open", 1_000);
    let more = json!({
        // The issue's own count, which a first timeline page may not reach.
        "comments": 12,
        "kind": "issue",
        "body": "Spec changed.",
        "assignees": [{ "username": "bob", "note": null }],
        "timeline": [
            { "event": "labeled", "actor": "alice", "at": 2_000 },
            { "event": "linked_from", "actor": "bob", "at": 3_000 },
            { "id": 7, "comment": "On it.", "author": "bob", "at": 4_000, "moderation": "visible" },
            { "id": 8, "comment": null, "author": "spam", "at": 5_000,
              "moderation": "quarantined" },
        ],
        // Older conversation carries on past this first page.
        "next": "t2",
        "fixedBy": [{ "number": 2221, "title": "fix(ai-mcp): follow the spec", "state": "open" }],
    });
    for (key, value) in more.as_object().unwrap() {
        detail[key.as_str()] = value.clone();
    }
    let fake = with_api(vec![
        ("/user", json!({ "username": "alice" })),
        ("/repos/TanStack/ai/issues/2219", detail),
    ]);
    let found = fake.tracker.detail(&issue("2219")).await.unwrap();
    assert_eq!(found.body, "Spec changed.");
    assert_eq!(found.viewer.as_deref(), Some("alice"));
    let assignees: Vec<&str> = (found.summary.assignees.iter())
        .map(|actor| actor.login.as_str())
        .collect();
    assert_eq!(assignees, ["bob"]);
    let events: Vec<IssueEventKind> = found.events.iter().map(|event| event.kind).collect();
    assert_eq!(
        events,
        [IssueEventKind::Labeled, IssueEventKind::Referenced]
    );
    let comments: Vec<(&str, &str)> = (found.comments.iter())
        .map(|comment| (comment.id.as_str(), comment.body.as_str()))
        .collect();
    assert_eq!(comments, [("7", "On it.")]);
    assert_eq!(found.summary.updated_at, "1970-01-01T00:00:05.000Z");
    assert_eq!(found.summary.comment_count, 12);
    assert_eq!(found.comments_cursor.as_deref(), Some("t2"));
    assert_eq!(
        found.linked_pull_requests,
        [IssueLinkedPullRequest {
            repository: "TanStack/ai".to_owned(),
            number: 2221,
            title: "fix(ai-mcp): follow the spec".to_owned(),
            url: "https://source.tanstack.com/@TanStack/ai/pull/2221".to_owned(),
            state: PullRequestState::Open,
            is_draft: false,
            closes_issue: true,
        }]
    );
}

// TanStackSourceIssueTracker.test.ts:160
#[tokio::test]
async fn keeps_an_explicit_assignee_while_also_requiring_the_viewer_to_be_assigned() {
    let mut second = row(2, "open", 20);
    second["assignees"] = json!(["bob"]);
    let mut first = row(1, "open", 10);
    first["assignees"] = json!(["bob", "Alice"]);
    let fake = with_api(vec![(
        "/repos/TanStack/ai/issues?assignee=bob&state=open",
        json!({ "items": [second, first], "next": null }),
    )]);
    let query = IssueListQuery {
        involvement: IssueInvolvementFilter::Assigned {
            viewer: "alice".to_owned(),
        },
        assignee: Some("bob".to_owned()),
        ..listing(IssueListState::Open, 50, None)
    };
    let page = fake.tracker.list(&query).await.unwrap();
    assert_eq!(keys(&page), ["1"]);
    assert_eq!(
        *fake.paths.lock().unwrap(),
        ["/repos/TanStack/ai/issues?assignee=bob&state=open"]
    );
}

// TanStackSourceIssueTracker.test.ts:189
#[tokio::test]
async fn writes_each_changed_field_on_its_own_route_clearing_labels_and_assignees() {
    let fake = with_api(Vec::new());
    fake.tracker
        .rewrite(&IssueUpdateQuery {
            target: issue("7"),
            title: Some("New title".to_owned()),
            body: None,
            labels: Some(Vec::new()),
            assignees: Some(Vec::new()),
            held_assignees: None,
        })
        .await
        .unwrap();
    fake.tracker
        .move_to(&IssueSetStateQuery {
            target: issue("7"),
            state: "Closed".to_owned(),
        })
        .await
        .unwrap();
    let writes = [
        ("PATCH", "", json!({ "title": "New title" })),
        ("PUT", "/labels", json!({ "labels": [] })),
        ("PUT", "/assignees", json!({ "assignees": [] })),
        ("PATCH", "", json!({ "state": "closed" })),
    ]
    .map(|(method, suffix, body)| {
        (
            method.to_owned(),
            format!("/repos/TanStack/ai/issues/7{suffix}"),
            body,
        )
    });
    assert_eq!(*fake.writes.lock().unwrap(), writes);
}

// TanStackSourceIssueTracker.test.ts:205
#[tokio::test]
async fn sends_nothing_for_a_key_that_is_not_an_issue_number() {
    let fake = with_api(vec![("/user", json!({ "username": "alice" }))]);
    for key in ["7/labels", "7/../8", "7?state=open", "0", "x"] {
        let target = issue(key);
        let tracker = &fake.tracker;
        assert!(tracker.detail(&target).await.is_err(), "{key}");
        let comments = IssueCommentsQuery {
            target: target.clone(),
            cursor: "t2".to_owned(),
        };
        assert!(tracker.comments_page(&comments).await.is_err(), "{key}");
        let comment = IssueCommentQuery {
            target: target.clone(),
            body: "Hello.".to_owned(),
        };
        assert!(tracker.post_comment(&comment).await.is_err(), "{key}");
        let update = IssueUpdateQuery {
            target: target.clone(),
            title: Some("New title".to_owned()),
            body: None,
            labels: Some(Vec::new()),
            assignees: Some(Vec::new()),
            held_assignees: None,
        };
        assert!(tracker.rewrite(&update).await.is_err(), "{key}");
        let state = IssueSetStateQuery {
            target,
            state: "Closed".to_owned(),
        };
        assert!(tracker.move_to(&state).await.is_err(), "{key}");
    }
    // Reading an issue asks for the viewer alongside it.
    let paths = fake.paths.lock().unwrap();
    assert!(paths.iter().all(|path| path == "/user"), "{paths:?}");
}
