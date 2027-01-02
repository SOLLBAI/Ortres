//! `packages/source-control-gitlab/src/server/GitLabIssueTracker.test.ts`.

use std::sync::Mutex;

use super::*;
use crate::forge::source_control_core::shared_definition::http_url::parse_git_remote_host;
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::ProcessRun;
use crate::server_issue_tracker::{
    IssueEventKind, IssueEventReference, IssueEventReferenceKind, IssueReactionContent,
    IssueStateCategory,
};
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};

fn process_output(stdout: String) -> SourceControlProcessOutput {
    SourceControlProcessOutput {
        exit_code: json!(0),
        stdout,
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: None,
        stderr_invalid_utf8: None,
    }
}

/// Every endpoint the detail read touches, answered by the path `glab api` is given.
fn answer(path: &str) -> String {
    let issue = json!({
        "iid": 42,
        "title": "Composer loses focus",
        "web_url": "https://gitlab.com/acme/web/-/issues/42",
        "description": "Typing in the composer drops focus after a paste.",
        "author": {"id": 1, "username": "octocat", "name": "Octo Cat", "avatar_url": "https://avatars/octocat"},
        "state": "closed",
        "created_at": "2026-07-01T00:00:00Z",
        "updated_at": "2026-07-03T00:00:00Z",
        "closed_at": "2026-07-03T00:00:00Z",
        "assignees": [{"id": 2, "username": "theo", "name": null}],
        "labels": ["bug", " "],
        "user_notes_count": 3,
    });
    if path == "user" {
        return json!({"username": "julius"}).to_string();
    }
    if path == "projects/acme%2Fweb/issues?iids[]=42&with_labels_details=true&per_page=1" {
        let mut detailed = issue;
        detailed["labels"] = json!([
            {"name": "bug", "color": "#E24329", "description": "Something is broken"},
            {"name": " ", "color": "#000000"},
        ]);
        return json!([detailed]).to_string();
    }
    if path.starts_with("projects/acme%2Fweb/issues/42/notes") {
        return json!([
            {"id": 7, "body": "Repro attached.", "author": {"username": "julius"}, "created_at": "2026-07-02T00:00:00Z"},
            {"id": 8, "body": "unassigned @theo", "author": {"username": "theo"}, "created_at": "2026-07-03T00:00:00Z", "system": true},
            {"id": 9, "body": "added ~7 label", "author": {"username": "theo"}, "created_at": "2026-07-03T00:00:00Z", "system": true},
            {"id": 10, "body": "mentioned in merge request api!51", "author": {"username": "theo"}, "created_at": "2026-07-04T00:00:00Z", "system": true},
        ])
        .to_string();
    }
    if path.starts_with("projects/acme%2Fweb/issues/42/resource_label_events") {
        return json!([{"id": 3, "action": "add", "created_at": "2026-07-01T01:00:00Z", "user": {"username": "theo"}, "label": {"name": "bug"}}])
            .to_string();
    }
    if path.starts_with("projects/acme%2Fweb/issues/42/resource_state_events") {
        let event = json!({"user": {"username": "theo"}, "resource_type": "Issue"});
        let mut closed = event.clone();
        closed["id"] = json!(4);
        closed["state"] = json!("closed");
        closed["created_at"] = json!("2026-07-01T02:00:00Z");
        let mut reopened = event.clone();
        reopened["id"] = json!(5);
        reopened["state"] = json!("reopened");
        reopened["created_at"] = json!("2026-07-01T03:00:00Z");
        let mut closed_later = event;
        closed_later["id"] = json!(6);
        closed_later["state"] = json!("closed");
        closed_later["created_at"] = json!("2026-07-03T00:00:00Z");
        return json!([closed, reopened, closed_later]).to_string();
    }
    let fix = json!({
        "iid": 50,
        "title": "fix(web): keep composer focus",
        "web_url": "https://gitlab.com/acme/web/-/merge_requests/50",
        "state": "merged",
        "references": {"full": "acme/web!50"},
    });
    if path.starts_with("projects/acme%2Fweb/issues/42/closed_by") {
        return json!([fix]).to_string();
    }
    if path.starts_with("projects/acme%2Fweb/issues/42/related_merge_requests") {
        return json!([fix, {
            "iid": 51,
            "title": "chore: mention",
            "web_url": "https://gitlab.com/acme/web/-/merge_requests/51",
            "state": "opened",
            "draft": true,
            "references": {"full": "acme/web!51"},
        }])
        .to_string();
    }
    if path.starts_with("projects/acme%2Fweb/issues/42/award_emoji") {
        return json!([{"id": 11, "name": "eyes", "user": {"username": "theo"}}]).to_string();
    }
    if path == "graphql" {
        return json!({"data": {
            "currentUser": {"username": "julius"},
            "project": {"mergeRequest": {"notes": {
                "pageInfo": {"hasNextPage": false},
                "nodes": [{"id": "gid://gitlab/Note/7", "awardEmoji": {"nodes": [
                    {"name": "thumbsup", "user": {"username": "julius"}},
                    {"name": "thumbsup", "user": {"username": "theo"}},
                ]}}],
            }}},
        }})
        .to_string();
    }
    panic!("unexpected path {path}");
}

fn tracker_of(
    respond: impl Fn(&SourceControlProcessInput) -> Result<SourceControlProcessOutput, Value>
    + Send
    + Sync
    + 'static,
) -> GitLabIssueTracker {
    let run: ProcessRun = Arc::new(move |input| {
        let result = respond(&input);
        Box::pin(async move { result })
    });
    make(Arc::new(GitLabCli::make(
        run,
        Default::default(),
        parse_git_remote_host,
    )))
}

fn tracker(
    on_execute: impl Fn(&[String], &SourceControlProcessInput) -> String + Send + Sync + 'static,
) -> GitLabIssueTracker {
    tracker_of(move |input| Ok(process_output(on_execute(&input.args, input))))
}

fn scope(host: &str) -> IssueScopeTarget {
    IssueScopeTarget {
        cwd: "/w".into(),
        host: host.into(),
        scope: "acme/web".into(),
    }
}

fn target(host: &str) -> IssueTarget {
    IssueTarget {
        cwd: "/w".into(),
        host: host.into(),
        scope: "acme/web".into(),
        key: "42".into(),
    }
}

fn comments_query(host: &str, cursor: &str) -> IssueCommentsQuery {
    IssueCommentsQuery {
        target: target(host),
        cursor: cursor.into(),
    }
}

fn param<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    path.split_once('?')?
        .1
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

#[tokio::test]
async fn joins_the_details_endpoints_into_the_neutral_issue_shape() {
    let hosts = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
    let award_cursors = Arc::new(Mutex::new(Vec::new()));
    let (seen_hosts, seen_cursors) = (hosts.clone(), award_cursors.clone());
    let api = tracker(move |args, input| {
        let host = input.env.as_ref().and_then(|env| env.get("GITLAB_HOST"));
        seen_hosts.lock().unwrap().insert(host.cloned().flatten());
        if args[1] == "graphql" {
            let request: Value =
                serde_json::from_str(input.stdin.as_deref().expect("stdin")).unwrap();
            // gitlab.com's schema has no `Issue.awardEmoji`; glab exits 1 on such a query.
            let query = request["query"].as_str().unwrap();
            let issue_fields = query
                .split_once("issue(iid: $iid) {")
                .and_then(|(_, rest)| rest.split_once("notes("))
                .map(|(fields, _)| fields);
            assert!(!issue_fields.is_some_and(|fields| fields.contains("awardEmoji")));
            seen_cursors
                .lock()
                .unwrap()
                .push(request["variables"]["cursor"].clone());
        }
        answer(&args[1])
    });
    let host = "gitlab.example.com";
    let issue = api.get_issue(&target(host)).await.unwrap();
    // A later page of comments carries its own awards, found by the cursor's second half.
    let later = api
        .get_comments(&comments_query(host, "2:after-100"))
        .await
        .unwrap();
    let counts: Vec<_> = later
        .comments
        .iter()
        .map(|comment| {
            comment
                .reactions
                .as_ref()
                .and_then(|r| r.first())
                .map(|r| r.count)
        })
        .collect();
    assert_eq!(counts, [Some(2)]);
    assert_eq!(
        *award_cursors.lock().unwrap(),
        [Value::Null, json!("after-100")]
    );
    // Every request names the tracker's own host rather than leaving glab to pick one.
    assert_eq!(
        hosts.lock().unwrap().iter().cloned().collect::<Vec<_>>(),
        [Some(host.to_owned())]
    );
    let got = serde_json::to_value(&issue).unwrap();
    assert_eq!(got["key"], "42");
    assert_eq!(got["displayKey"], "#42");
    assert_eq!(issue.summary.state.category, IssueStateCategory::Closed);
    assert_eq!(issue.summary.state.name, "Closed");
    assert_eq!(
        got["states"],
        json!([{"category": "open", "name": "Open"}, {"category": "closed", "name": "Closed"}])
    );
    assert_eq!(got["author"]["login"], "octocat");
    assert_eq!(got["author"]["name"], "Octo Cat");
    assert_eq!(issue.summary.assignees.len(), 1);
    assert_eq!(issue.summary.assignees[0].login, "theo");
    assert_eq!(
        got["labels"],
        json!([{"name": "bug", "color": "#E24329", "description": "Something is broken"}])
    );
    assert_eq!(issue.summary.comment_count, 3);
    assert_eq!(issue.viewer.as_deref(), Some("julius"));
    assert_eq!(issue.viewer_permissions, VIEWER_PERMISSIONS);
    assert_eq!(issue.comments_cursor, None);
    assert_eq!(
        got["reactions"],
        json!([{"content": "eyes", "count": 1, "actors": ["theo"], "viewerHasReacted": false}])
    );
    assert_eq!(
        got["comments"],
        json!([{
            "id": "7",
            "author": {"login": "julius", "name": null, "avatarUrl": null},
            "body": "Repro attached.",
            "createdAt": "2026-07-02T00:00:00Z",
            "url": null,
            "reactions": [{"content": "thumbs-up", "count": 2, "actors": ["theo"], "viewerHasReacted": true}],
        }])
    );
    // System notes become events; label notes are dropped in favour of the label events.
    let events: Vec<_> = issue
        .events
        .iter()
        .map(|event| (event.kind, event.detail.as_deref()))
        .collect();
    assert_eq!(
        events,
        [
            (IssueEventKind::Labeled, Some("bug")),
            (IssueEventKind::Closed, None),
            (IssueEventKind::Reopened, None),
            (IssueEventKind::Unassigned, Some("theo")),
            (IssueEventKind::Closed, None),
            (IssueEventKind::Referenced, Some("merge request api!51")),
        ]
    );
    assert_eq!(
        issue
            .events
            .last()
            .and_then(|event| event.reference.clone()),
        Some(IssueEventReference {
            repository: "acme/api".into(),
            number: 51,
            kind: IssueEventReferenceKind::PullRequest,
            url: "https://gitlab.com/acme/api/-/merge_requests/51".into(),
        })
    );
    // A closing merge request is not repeated as a related one.
    let links: Vec<_> = issue
        .linked_pull_requests
        .iter()
        .map(|link| (link.number, link.closes_issue, link.is_draft))
        .collect();
    assert_eq!(links, [(50, true, false), (51, false, true)]);
}

#[tokio::test]
async fn loads_the_detail_without_comment_reactions_where_gitlab_has_no_note_award_emoji() {
    // GitLab before 16.1 has no `Note.awardEmoji`; glab exits 1 on any query naming it.
    let api = tracker_of(|input| {
        if input.args[1] == "graphql" {
            Err(json!({"_tag": "VcsProcessExitError", "failureKind": "command-failed"}))
        } else {
            Ok(process_output(answer(&input.args[1])))
        }
    });
    let host = "gitlab.example.com";
    let issue = api.get_issue(&target(host)).await.unwrap();
    let comments: Vec<_> = issue
        .comments
        .iter()
        .map(|comment| (comment.id.as_str(), comment.reactions.clone()))
        .collect();
    assert_eq!(comments, [("7", Some(Vec::new()))]);
    assert_eq!(
        issue.reactions,
        Some(vec![IssueReaction {
            content: IssueReactionContent::Eyes,
            count: 1,
            actors: vec!["theo".into()],
            viewer_has_reacted: false,
        }])
    );
    let later = api
        .get_comments(&comments_query(host, "2:after-100"))
        .await
        .unwrap();
    let reactions: Vec<_> = later
        .comments
        .iter()
        .map(|comment| comment.reactions.clone())
        .collect();
    assert_eq!(reactions, [Some(Vec::new())]);
}

#[tokio::test]
async fn keeps_system_events_after_the_first_hundred_notes_in_the_issue_timeline() {
    let first_page: Vec<Value> = (0..100)
        .map(|index| {
            json!({"id": index + 1000, "body": "Discussion", "author": {"username": "julius"}, "created_at": "2026-07-02T00:00:00Z"})
        })
        .collect();
    let api = tracker(move |args, _| {
        let path = args[1].as_str();
        if path.contains("/notes?") {
            return match param(path, "page") {
                Some("1") => Value::Array(first_page.clone()).to_string(),
                Some("2") => json!([{"id": 1100, "body": "closed", "system": true, "author": {"username": "theo"}, "created_at": "2026-07-03T00:00:00Z"}])
                    .to_string(),
                _ => "[]".to_owned(),
            };
        }
        answer(path)
    });
    let issue = api.get_issue(&target("gitlab.com")).await.unwrap();
    let mut cursor = issue.comments_cursor.clone();
    while let Some(at) = cursor {
        cursor = api
            .get_comments(&comments_query("gitlab.com", &at))
            .await
            .unwrap()
            .next_cursor;
    }
    assert!(
        issue
            .events
            .iter()
            .any(|event| event.id == "note-1100" && event.kind == IssueEventKind::Closed)
    );
}

#[tokio::test]
async fn keeps_issue_label_changes_from_later_resource_event_pages() {
    let visited = Arc::new(Mutex::new(Vec::new()));
    let seen = visited.clone();
    let api = tracker(move |args, _| {
        let path = args[1].as_str();
        if !path.contains("/resource_label_events?") {
            return answer(path);
        }
        let page = param(path, "page").unwrap_or("1").to_owned();
        seen.lock().unwrap().push(page.clone());
        if page == "1" {
            return "HTTP/2.0 200 OK\r\nContent-Type: application/json\r\nX-Next-Page: 2\r\nX-Page: 1\r\n\r\n[]".to_owned();
        }
        json!([{
            "id": 7,
            "action": "add",
            "created_at": "2026-07-04T00:00:00Z",
            "label": {"name": "p1"},
        }])
        .to_string()
    });
    let issue = api.get_issue(&target("gitlab.com")).await.unwrap();
    let mut cursor = issue.comments_cursor.clone();
    while let Some(at) = cursor {
        cursor = api
            .get_comments(&comments_query("gitlab.com", &at))
            .await
            .unwrap()
            .next_cursor;
    }
    assert!(issue.events.iter().any(|event| {
        event.id == "label-7"
            && event.kind == IssueEventKind::Labeled
            && event.detail.as_deref() == Some("p1")
    }));
    assert_eq!(*visited.lock().unwrap(), ["1", "2"]);
}

#[tokio::test]
async fn follows_gitlabs_next_page_past_a_short_page_of_notes() {
    let notes = |next: &str, rows: Value| {
        format!(
            "HTTP/2.0 200 OK\r\nContent-Type: application/json\r\nX-Next-Page: {next}\r\nX-Page: 1\r\n\r\n{rows}"
        )
    };
    let api = tracker(move |args, _| {
        let path = args[1].as_str();
        if path.contains("/notes?") {
            if param(path, "activity_filter") == Some("only_activity") {
                return if param(path, "page") == Some("1") {
                    notes("2", json!([]))
                } else {
                    notes(
                        "",
                        json!([{"id": 300, "body": "closed", "system": true, "author": {"username": "theo"}, "created_at": "2026-07-03T00:00:00Z"}]),
                    )
                };
            }
            return notes(
                "2",
                json!([{"id": 1, "body": "Hi", "author": {"username": "julius"}, "created_at": "2026-07-02T00:00:00Z"}]),
            );
        }
        answer(path)
    });
    let issue = api.get_issue(&target("gitlab.com")).await.unwrap();
    assert_eq!(issue.comments_cursor.as_deref(), Some("2"));
    let ids: Vec<_> = issue.events.iter().map(|event| event.id.as_str()).collect();
    // The state event at the same instant as the old closing note is not shown twice.
    assert_eq!(ids, ["label-3", "state-4", "state-5", "note-300"]);
}

#[tokio::test]
async fn pages_a_listing_by_gitlabs_page_number_and_stops_on_a_short_page() {
    let paths = Arc::new(Mutex::new(Vec::new()));
    let seen = paths.clone();
    let api = tracker(move |args, _| {
        seen.lock().unwrap().push(args[1].clone());
        json!([{
            "iid": 42,
            "title": "Composer loses focus",
            "web_url": "https://gitlab.com/acme/web/-/issues/42",
            "created_at": "2026-07-01T00:00:00Z",
            "updated_at": "2026-07-03T00:00:00Z",
            "assignees": [{"id": 2, "username": "theo", "name": null}],
            "labels": ["bug", " "],
        }])
        .to_string()
    });
    let query = IssueListQuery {
        target: scope("gitlab.com"),
        involvement: IssueInvolvementFilter::Assigned {
            viewer: "julius".into(),
        },
        state: IssueListState::Open,
        limit: 1,
        query: None,
        labels: None,
        assignee: None,
        sort: IssueListSort::Updated,
        cursor: Some("3".into()),
        refresh: None,
    };
    let page = api.list_issues(&query).await.unwrap();
    assert_eq!(
        paths.lock().unwrap()[0],
        "projects/acme%2Fweb/issues?state=opened&assignee_username=julius&order_by=updated_at&sort=desc&with_labels_details=true&per_page=1&page=3"
    );
    // A named assignee takes the one parameter GitLab reads, so "assigned to me" drops rows here.
    let both = api
        .list_issues(&IssueListQuery {
            labels: Some(vec!["bug".into(), "needs triage".into()]),
            assignee: Some("theo".into()),
            sort: IssueListSort::Created,
            cursor: None,
            ..query.clone()
        })
        .await
        .unwrap();
    assert_eq!(
        paths.lock().unwrap()[1],
        "projects/acme%2Fweb/issues?state=opened&labels=bug%2Cneeds%20triage&assignee_username=theo&order_by=created_at&sort=desc&with_labels_details=true&per_page=1&page=1"
    );
    assert!(both.items.is_empty());
    assert_eq!(page.items[0].key, "42");
    // A host that ignores with_labels_details still sends names, which keep their chips.
    assert_eq!(
        serde_json::to_value(&page.items[0].labels).unwrap(),
        json!([{"name": "bug", "color": null}])
    );
    assert_eq!(page.next_cursor.as_deref(), Some("4"));
}

#[tokio::test]
async fn removes_the_viewers_own_award_by_id_paging_until_it_is_found() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let api = tracker(move |args, _| {
        let path = args[1].as_str();
        seen.lock()
            .unwrap()
            .push(if args.iter().any(|arg| arg == "DELETE") {
                format!("DELETE {path}")
            } else {
                path.to_owned()
            });
        if path == "user" {
            return json!({"username": "julius"}).to_string();
        }
        if path.ends_with("page=1") {
            return json!([{"id": 1, "name": "thumbsup", "user": {"username": "theo"}}])
                .to_string();
        }
        if path.ends_with("page=2") && path.contains("/notes/7/") {
            return json!([{"id": 9, "name": "thumbsup", "user": {"username": "julius"}}])
                .to_string();
        }
        "[]".to_owned()
    });
    let reaction = IssueReactionQuery {
        target: target("gitlab.com"),
        subject_id: Some("7".into()),
        content: IssueReactionContent::ThumbsUp,
        reacted: false,
    };
    api.set_reaction(&reaction).unwrap().await.unwrap();
    assert_eq!(
        calls.lock().unwrap().last().map(String::as_str),
        Some("DELETE projects/acme%2Fweb/issues/42/notes/7/award_emoji/9")
    );
    // Nothing to delete is success, with no DELETE sent.
    calls.lock().unwrap().clear();
    let on_issue = IssueReactionQuery {
        subject_id: None,
        ..reaction
    };
    api.set_reaction(&on_issue).unwrap().await.unwrap();
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "user",
            "projects/acme%2Fweb/issues/42/award_emoji?per_page=100&page=1",
            "projects/acme%2Fweb/issues/42/award_emoji?per_page=100&page=2",
        ]
    );
}

#[tokio::test]
async fn writes_a_kept_assignee_by_the_id_its_username_resolves_to() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let (seen_calls, seen_bodies) = (calls.clone(), bodies.clone());
    let api = tracker(move |args, input| {
        let path = args[1].as_str();
        seen_calls.lock().unwrap().push(path.to_owned());
        if let Some(stdin) = &input.stdin {
            seen_bodies.lock().unwrap().push(stdin.clone());
        }
        if path == "users?username=theo" {
            return json!([{"id": 2, "username": "theo"}]).to_string();
        }
        if path.starts_with("users?username=") {
            return "[]".to_owned();
        }
        "{}".to_owned()
    });
    let update = |assignees: &[&str]| IssueUpdateQuery {
        target: target("gitlab.com"),
        title: None,
        body: None,
        labels: None,
        assignees: Some(assignees.iter().map(|a| a.to_string()).collect()),
        held_assignees: None,
    };
    // The issue's own assignee comes back by login; a newly picked one by id.
    api.update(&update(&["theo", "7"])).unwrap().await.unwrap();
    assert_eq!(
        *calls.lock().unwrap(),
        ["users?username=theo", "projects/acme%2Fweb/issues/42"]
    );
    let sent: Value = serde_json::from_str(bodies.lock().unwrap().last().unwrap()).unwrap();
    assert_eq!(sent, json!({"assignee_ids": [2, 7]}));
    let error = api.update(&update(&["nobody"])).unwrap().await.unwrap_err();
    assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
}

#[tokio::test]
async fn moves_an_issue_to_a_state_by_its_name_and_refuses_any_other_name() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let seen = writes.clone();
    let api = tracker(move |args, input| {
        let body: Value = serde_json::from_str(input.stdin.as_deref().unwrap_or("null")).unwrap();
        seen.lock().unwrap().push((args[1].clone(), body));
        "{}".to_owned()
    });
    let move_to = |state: &str| IssueSetStateQuery {
        target: target("gitlab.com"),
        state: state.into(),
    };
    api.set_state(&move_to("Closed")).unwrap().await.unwrap();
    api.set_state(&move_to("Open")).unwrap().await.unwrap();
    // The category is not a state name: nothing is sent for it.
    let error = api
        .set_state(&move_to("closed"))
        .unwrap()
        .await
        .unwrap_err();
    assert_eq!(error.operation, "setState");
    assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
    let path = "projects/acme%2Fweb/issues/42".to_owned();
    assert_eq!(
        *writes.lock().unwrap(),
        [
            (path.clone(), json!({"state_event": "close"})),
            (path, json!({"state_event": "reopen"})),
        ]
    );
}

#[tokio::test]
async fn refuses_a_key_that_names_no_gitlab_issue_without_a_request() {
    let requests = Arc::new(Mutex::new(0));
    let seen = requests.clone();
    let api = tracker(move |_, _| {
        *seen.lock().unwrap() += 1;
        "{}".to_owned()
    });
    let error = api
        .get_issue(&IssueTarget {
            key: "ENG-42".into(),
            ..target("gitlab.com")
        })
        .await
        .unwrap_err();
    assert_eq!(error.reason, IssueTrackerErrorReason::NotFound);
    assert_eq!(*requests.lock().unwrap(), 0);
}
