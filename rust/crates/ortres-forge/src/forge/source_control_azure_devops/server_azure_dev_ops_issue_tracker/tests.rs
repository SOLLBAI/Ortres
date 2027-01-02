//! The cases of `AzureDevOpsIssueTracker.test.ts`, by their reads and through the whole
//! operations.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::{
    AzureCliInvocation, RunProcess,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::work_item_states;
use super::*;
use crate::server_issue_tracker::{
    IssueCreateQuery, IssueInvolvementFilter, IssueListQuery, IssueListSort, IssueScopeTarget,
    IssueSetStateQuery, IssueTarget, IssueTrackerApi, IssueUpdateQuery,
};
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};

type Seen = Arc<Mutex<Vec<Vec<String>>>>;

fn output(stdout: String) -> SourceControlProcessOutput {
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

fn cli(run: RunProcess) -> Arc<AzureDevOpsCli> {
    Arc::new(AzureDevOpsCli::make(
        run,
        AzureCliInvocation {
            command: "az".to_owned(),
            args: Vec::new(),
            env: None,
        },
    ))
}

fn tracker(
    respond: impl Fn(&[String]) -> Result<Value, Value> + Send + Sync + 'static,
) -> (AzureDevOpsIssueTracker, Seen) {
    let seen = Seen::default();
    let calls = seen.clone();
    let run: RunProcess = Arc::new(move |input: SourceControlProcessInput| {
        calls.lock().unwrap().push(input.args.clone());
        let answer = respond(&input.args).map(|value| output(value.to_string()));
        Box::pin(async move { answer })
    });
    (make(cli(run), std::env::temp_dir()), seen)
}

fn resource(args: &[String]) -> Option<&str> {
    let index = args.iter().position(|arg| arg == "--resource")?;
    args.get(index + 1).map(String::as_str)
}

fn work_item_json() -> Value {
    json!({
        "id": 7,
        "url": "https://dev.azure.com/acme/_apis/wit/workItems/7",
        "fields": {
            "System.Title": "Composer loses focus",
            "System.State": "Shipped",
            "System.CreatedDate": "2026-07-01T00:00:00Z",
            "System.ChangedDate": "2026-07-03T00:00:00Z",
            "Microsoft.VSTS.Common.ClosedDate": "2026-07-03T00:00:00Z",
            "System.CreatedBy": { "uniqueName": "octo@acme.test", "displayName": "Octo Cat" },
            "System.AssignedTo": "Theo <theo@acme.test>",
            "System.Tags": "bug; ui; bug",
            "System.TeamProject": "Web App",
            "System.WorkItemType": "Bug",
            "System.CommentCount": 2,
            "System.Description": "<p>Typing drops focus.</p>",
        },
        "relations": [
            { "rel": "ArtifactLink", "url": "vstfs:///Git/PullRequestId/p-guid%2Fr-guid%2F50" },
            {
                "rel": "System.LinkTypes.Related",
                "url": "https://dev.azure.com/acme/_apis/wit/workItems/8",
            },
        ],
    })
}

/// A custom process: "Shipped" is finished only because its category says so.
fn work_item_types_json() -> Value {
    json!({ "value": [
        { "name": "Epic", "states": [{ "name": "Funded", "category": "Proposed" }] },
        { "name": "Bug", "states": [
            { "name": "Active", "category": "InProgress" },
            { "name": "Shipped", "category": "Completed" },
        ] },
    ] })
}

fn answer(args: &[String]) -> Result<Value, Value> {
    if args[0] == "boards" {
        return Ok(work_item_json());
    }
    if args[0] == "repos" {
        return Ok(json!({
            "pullRequestId": 50,
            "title": "fix(web): keep composer focus",
            "status": "completed",
            "isDraft": false,
            "sourceRefName": "refs/heads/fix",
            "targetRefName": "refs/heads/main",
            "creationDate": "2026-07-02T00:00:00Z",
            "closedDate": "2026-07-03T00:00:00Z",
            "mergeStatus": "succeeded",
            "repository": {
                "id": "r-guid",
                "name": "web",
                "webUrl": "https://dev.azure.com/acme/Web%20App/_git/web",
                "project": { "id": "p-guid", "name": "Web App" },
            },
            "createdBy": { "uniqueName": "theo@acme.test", "displayName": "Theo" },
            "description": "",
            "reviewers": [],
            "_links": {
                "web": { "href": "https://dev.azure.com/acme/Web%20App/_git/web/pullrequest/50" },
            },
        }));
    }
    Ok(match resource(args) {
        Some("workitemtypes") => work_item_types_json(),
        Some("comments") => json!({
            "continuationToken": "next-token",
            "comments": [
                {
                    "id": 3,
                    "text": "Still happening.",
                    "createdDate": "2026-07-04T00:00:00Z",
                    "createdBy": { "uniqueName": "octo@acme.test" },
                },
                {
                    "id": 1,
                    "text": "Repro attached.",
                    "createdDate": "2026-07-02T00:00:00Z",
                    "createdBy": { "uniqueName": "julius@acme.test", "displayName": "Julius" },
                    "reactions": [
                        { "type": "like", "count": 2, "isCurrentUserEngaged": true },
                        { "type": "dislike", "count": 0 },
                    ],
                },
                {
                    "id": 2,
                    "text": "gone",
                    "createdDate": "2026-07-02T00:00:00Z",
                    "isDeleted": true,
                },
            ],
        }),
        Some("updates") => json!({ "value": [
            {
                "id": 1,
                "revisedDate": "2026-07-01T00:00:00Z",
                "fields": { "System.Title": { "newValue": "x" } },
            },
            {
                "id": 2,
                "revisedDate": "9999-01-01T00:00:00Z",
                "revisedBy": { "uniqueName": "theo@acme.test" },
                "fields": {
                    "System.ChangedDate": { "newValue": "2026-07-03T00:00:00Z" },
                    "System.State": { "oldValue": "Active", "newValue": "Shipped" },
                    "System.Tags": { "oldValue": "ui", "newValue": "bug; ui" },
                },
            },
        ] }),
        other => panic!("unexpected az invocation {other:?}"),
    })
}

#[test]
fn reads_a_null_is_container_as_a_person() {
    let member: Member = serde_json::from_value(json!({
        "identity": { "uniqueName": "theo@acme.test", "isContainer": null }
    }))
    .unwrap();
    assert_eq!(member.identity.is_container, None);
    assert!(!member.identity.is_container.unwrap_or(false));
}

fn web_app() -> ProjectScope {
    parse_scope("dev.azure.com", "acme/Web App").unwrap()
}

fn names(states: &[Value]) -> Vec<&str> {
    states
        .iter()
        .map(|state| state["name"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn maps_a_work_item_its_conversation_and_revisions_to_the_neutral_issue_shape() {
    let (api, seen) = tracker(answer);
    let (scope, number) = target("getIssue", "dev.azure.com", "acme/Web App", "7").unwrap();
    let types = api.work_item_types("/w", "getIssue", &scope).await.unwrap();
    let closed = closed_state_names(&types);
    let item = api
        .work_item("/w", "getIssue", &scope, number, &closed)
        .await
        .unwrap();
    assert_eq!(item.key, "7");
    assert_eq!(item.display_key, "#7");
    assert_eq!(item.title, "Composer loses focus");
    assert_eq!(
        item.url,
        "https://dev.azure.com/acme/Web%20App/_workitems/edit/7"
    );
    // The project's own state name survives; the category is what the list filters by.
    assert_eq!(
        item.state,
        json!({ "category": "closed", "name": "Shipped" })
    );
    // Its own type's workflow, in Azure's order, not the stock list or another type's.
    assert_eq!(
        work_item_states(&types, &item),
        [
            json!({ "category": "open", "name": "Active" }),
            json!({ "category": "closed", "name": "Shipped" }),
        ]
    );
    let author = item.author.unwrap();
    assert_eq!(author["login"], "octo@acme.test");
    assert_eq!(author["name"], "Octo Cat");
    assert_eq!(item.assignees.len(), 1);
    assert_eq!(item.assignees[0]["login"], "Theo <theo@acme.test>");
    assert_eq!(
        item.labels,
        [
            json!({ "name": "bug", "color": null }),
            json!({ "name": "ui", "color": null }),
        ]
    );
    assert_eq!(item.comment_count, 2);
    assert_eq!(item.body, "<p>Typing drops focus.</p>");

    let (comments, cursor) = api
        .comments("/w", "getIssue", &scope, number, None)
        .await
        .unwrap();
    assert_eq!(cursor.as_deref(), Some("next-token"));
    // The first page is the newest comments, handed over oldest first.
    let ids: Vec<&str> = comments.iter().map(|comment| comment.id.as_str()).collect();
    assert_eq!(ids, ["1", "3"]);
    assert_eq!(
        comments[0].author,
        Some(json!({ "login": "julius@acme.test", "name": "Julius", "avatarUrl": null }))
    );
    assert_eq!(comments[0].body, "Repro attached.");
    assert_eq!(comments[0].created_at, "2026-07-02T00:00:00Z");
    assert_eq!(comments[0].reactions.len(), 1);
    assert_eq!(comments[0].reactions[0].content, "thumbs-up");
    assert_eq!(comments[0].reactions[0].count, 2);
    assert!(comments[0].reactions[0].viewer_has_reacted);

    // The first revision is the creation; a state move across the category line is a close.
    let events = api.updates("/w", &scope, number, &closed).await.unwrap();
    let events: Vec<_> = events
        .iter()
        .map(|event| {
            (
                event.kind.as_str(),
                event.detail.as_deref(),
                event.created_at.as_str(),
            )
        })
        .collect();
    assert_eq!(
        events,
        [
            ("closed", Some("Shipped"), "2026-07-03T00:00:00Z"),
            ("labeled", Some("bug"), "2026-07-03T00:00:00Z"),
        ]
    );

    let seen = seen.lock().unwrap();
    let organization = "https://dev.azure.com/acme".to_owned();
    // Every command names the organization rather than detecting it from the checkout.
    assert!(seen.iter().all(|args| args.contains(&organization)));
    let comments = seen
        .iter()
        .find(|args| resource(args) == Some("comments"))
        .unwrap();
    assert!(comments.contains(&"order=desc".to_owned()));
}

#[tokio::test]
async fn reads_a_bugs_text_from_repro_steps_when_it_has_no_description() {
    let (api, _) = tracker(|_| {
        let mut bug = work_item_json();
        let fields = bug["fields"].as_object_mut().unwrap();
        fields.shift_remove("System.Description");
        fields.insert(
            "Microsoft.VSTS.TCM.ReproSteps".to_owned(),
            json!("<div>Open the composer.</div>"),
        );
        Ok(bug)
    });
    let item = api
        .work_item("/w", "getIssue", &web_app(), 7, &ClosedStates::new())
        .await
        .unwrap();
    assert_eq!(item.body, "<div>Open the composer.</div>");
    assert_eq!(item.body_field, "Microsoft.VSTS.TCM.ReproSteps");
}

fn closed(names: &[&str]) -> ClosedStates {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn keeps_a_projects_finished_states_until_a_refresh_succeeds() {
    let finished = Arc::new(Mutex::new(Some("Shipped")));
    let state = finished.clone();
    let (api, seen) = tracker(move |_| match *state.lock().unwrap() {
        Some(name) => Ok(json!({ "value": [
            { "name": "Bug", "states": [{ "name": name, "category": "Completed" }] },
        ] })),
        None => Err(json!({
            "_tag": "VcsProcessExitError",
            "detail": "workflow metadata unavailable",
        })),
    });
    let reads = || seen.lock().unwrap().len();
    let scope = web_app();
    // Each `az` call costs seconds, so a second list reuses the project's states.
    for _ in 0..2 {
        let known = api.list_closed_states("/w", &scope, false).await.unwrap();
        assert_eq!(known, closed(&["shipped"]));
    }
    assert_eq!(reads(), 1);

    // An explicit refresh rereads the workflow; a failed one keeps the last good states.
    *finished.lock().unwrap() = Some("Released");
    let known = api.list_closed_states("/w", &scope, true).await.unwrap();
    assert_eq!(known, closed(&["released"]));
    assert_eq!(reads(), 2);
    *finished.lock().unwrap() = None;
    let error = api
        .list_closed_states("/w", &scope, true)
        .await
        .unwrap_err();
    assert_eq!(error.operation, "listIssues");
    assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
    let known = api.list_closed_states("/w", &scope, false).await.unwrap();
    assert_eq!(known, closed(&["released"]));
    assert_eq!(reads(), 3);
}

#[tokio::test]
async fn shares_one_workflow_read_between_callers_that_overlap() {
    let reads = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let run: RunProcess = {
        let (reads, gate) = (reads.clone(), gate.clone());
        Arc::new(move |_| {
            reads.fetch_add(1, Ordering::SeqCst);
            let gate = gate.clone();
            Box::pin(async move {
                gate.acquire().await.unwrap().forget();
                Ok(output(work_item_types_json().to_string()))
            })
        })
    };
    let api = make(cli(run), std::env::temp_dir());
    let scope = web_app();
    {
        // A read everybody gave up on does not answer, or block, the next caller.
        let abandoned = api.list_closed_states("/w", &scope, false);
        assert!(abandoned.now_or_never().is_none());
    }
    let (first, second, ()) = tokio::join!(
        api.list_closed_states("/w", &scope, false),
        api.list_closed_states("/w", &scope, true),
        async { gate.add_permits(1) },
    );
    assert_eq!(first.unwrap(), closed(&["shipped"]));
    assert_eq!(second.unwrap(), closed(&["shipped"]));
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[test]
fn refuses_a_scope_that_is_not_organization_project() {
    for scope in ["web", "acme/@secrets", "acme/web/extra", ""] {
        let error = target("getIssue", "dev.azure.com", scope, "7").unwrap_err();
        assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
        assert_eq!(
            error.detail,
            "An Azure DevOps scope is named `organization/project`."
        );
    }
    for key in ["0", "07", "x", "", "12345678901"] {
        let error = target("getIssue", "dev.azure.com", "acme/Web App", key).unwrap_err();
        assert_eq!(error.reason, IssueTrackerErrorReason::NotFound);
    }
    assert_eq!(
        parse_scope("dev.azure.com", " my org / Web App "),
        Some(ProjectScope {
            organization: "https://dev.azure.com/my%20org".to_owned(),
            project: "Web App".to_owned(),
        })
    );
}

#[tokio::test]
async fn reads_a_legacy_organizations_work_item_and_every_page_of_its_updates() {
    let rename = |id: usize| {
        json!({
            "id": id,
            "revisedDate": "2026-07-02T00:00:00Z",
            "fields": { "System.Title": { "oldValue": "a", "newValue": format!("title {id}") } },
        })
    };
    let (api, seen) = tracker(move |args| {
        if args[0] == "boards" {
            let mut item = work_item_json();
            item["url"] = json!("https://acme.visualstudio.com/p-guid/_apis/wit/workItems/7");
            return Ok(item);
        }
        let page: Vec<Value> = if args.contains(&"$skip=100".to_owned()) {
            vec![rename(102)]
        } else {
            (2..102).map(rename).collect()
        };
        Ok(json!({ "value": page }))
    });
    let (scope, number) = target("getIssue", "acme.visualstudio.com", "Web App", "7").unwrap();
    let item = api
        .work_item("/w", "getIssue", &scope, number, &ClosedStates::new())
        .await
        .unwrap();
    assert_eq!(
        item.url,
        "https://acme.visualstudio.com/Web%20App/_workitems/edit/7"
    );
    let events = api
        .updates("/w", &scope, number, &ClosedStates::new())
        .await
        .unwrap();
    assert_eq!(events.len(), 101);
    assert_eq!(events[100].detail.as_deref(), Some("title 102"));
    let organization = "https://acme.visualstudio.com".to_owned();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|args| args.contains(&organization))
    );
}

#[tokio::test]
async fn finds_no_work_item_that_belongs_to_another_project() {
    let (api, _) = tracker(answer);
    let elsewhere = parse_scope("dev.azure.com", "acme/Other").unwrap();
    let error = api
        .work_item("/w", "update", &elsewhere, 7, &ClosedStates::new())
        .await
        .unwrap_err();
    assert_eq!(error.reason, IssueTrackerErrorReason::NotFound);
    assert_eq!(error.operation, "update");
}

#[tokio::test]
async fn a_type_that_reports_no_states_falls_back_to_the_stock_workflow() {
    let (api, _) = tracker(|args| match resource(args) {
        Some("workitemtypes") => Ok(json!({ "value": [{ "name": "Bug" }] })),
        _ => answer(args),
    });
    let types = api
        .work_item_types("/w", "getIssue", &web_app())
        .await
        .unwrap();
    let item = api
        .work_item("/w", "getIssue", &web_app(), 7, &closed_state_names(&types))
        .await
        .unwrap();
    assert_eq!(
        names(&work_item_states(&types, &item)),
        [
            "New", "To Do", "Active", "Doing", "Resolved", "Done", "Closed", "Removed", "Shipped",
        ]
    );
}

#[tokio::test]
async fn an_unreadable_answer_names_the_operation() {
    let (api, _) = tracker(|_| Ok(json!({ "value": [{ "states": [] }] })));
    let error = api
        .work_item_types("/w", "create", &web_app())
        .await
        .unwrap_err();
    assert_eq!(
        error.detail,
        "Azure DevOps returned an unreadable create response."
    );
    assert!(error.cause.unwrap().contains("name"));
}

#[tokio::test]
async fn hands_az_a_request_body_in_a_file_that_is_gone_afterwards() {
    let directory = tempfile::tempdir().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let read = bodies.clone();
    let run: RunProcess = Arc::new(move |input: SourceControlProcessInput| {
        let index = input
            .args
            .iter()
            .position(|arg| arg == "--in-file")
            .unwrap();
        read.lock()
            .unwrap()
            .push(std::fs::read_to_string(&input.args[index + 1]).unwrap());
        assert_eq!(
            input.args[index + 2..index + 4],
            ["--media-type", "application/json"]
        );
        Box::pin(async { Ok(output(" {} \n".to_owned())) })
    });
    let api = make(cli(run), directory.path().to_owned());
    let raw = api
        .invoke_with_body("/w", "comment", Vec::new(), &json!({ "text": "đ" }))
        .await
        .unwrap();
    assert_eq!(raw, "{}");
    assert_eq!(*bodies.lock().unwrap(), [r#"{"text":"đ"}"#]);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn keeps_a_failures_own_text_in_the_cause_out_of_the_detail_a_caller_reads() {
    let directory = tempfile::tempdir().unwrap();
    let run: RunProcess = Arc::new(|_| panic!("az must not run without a body"));
    let api = make(cli(run), directory.path().join("missing"));
    let error = api
        .invoke_with_body("/w", "comment", Vec::new(), &json!({ "text": "x" }))
        .await
        .unwrap_err();
    assert_eq!(
        error.detail,
        "Could not write the Azure DevOps request body."
    );
    assert!(error.cause.is_some_and(|cause| !cause.is_empty()));
}

#[test]
fn builds_the_clauses_of_a_listing() {
    assert_eq!(quoted("o'hare"), "'o''hare'");
    let finished = closed(&["shipped", "done"]);
    assert_eq!(
        state_clause(IssueListState::Open, &finished),
        " AND [System.State] NOT IN ('done', 'shipped')"
    );
    assert_eq!(
        state_clause(IssueListState::Closed, &finished),
        " AND [System.State] IN ('done', 'shipped')"
    );
    assert_eq!(state_clause(IssueListState::All, &finished), "");
    // Mentions cannot be asked for over REST, so the filter sends no clause for them.
    assert_eq!(involvement_clause(IssueInvolvement::Mentioned), "");
    assert_eq!(
        involvement_clause(IssueInvolvement::Assigned),
        " AND [System.AssignedTo] = @Me"
    );
    assert_eq!(
        parse_cursor("2026-07-01T00:00:00Z|7"),
        Some(Cursor {
            date: "2026-07-01T00:00:00Z".to_owned(),
            id: 7,
        })
    );
    assert!(parse_cursor("2026-07-01T00:00:00.123Z|7").is_some());
    for cursor in [
        "",
        "2026-07-01|7",
        "2026-07-01T00:00:00Z|0",
        "2026-07-01T00:00:00Z|7\n",
    ] {
        assert_eq!(parse_cursor(cursor), None);
    }
}

fn issue(scope: &str) -> IssueTarget {
    IssueTarget {
        cwd: "/w".to_owned(),
        host: "dev.azure.com".to_owned(),
        scope: scope.to_owned(),
        key: "7".to_owned(),
    }
}

fn scope_target() -> IssueScopeTarget {
    IssueScopeTarget {
        cwd: "/w".to_owned(),
        host: "dev.azure.com".to_owned(),
        scope: "acme/Web App".to_owned(),
    }
}

fn update_of(
    scope: &str,
    title: Option<&str>,
    body: Option<&str>,
    labels: Option<&[&str]>,
    assignees: Option<&[&str]>,
) -> IssueUpdateQuery {
    let owned = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    IssueUpdateQuery {
        target: issue(scope),
        title: title.map(str::to_owned),
        body: body.map(str::to_owned),
        labels: labels.map(owned),
        assignees: assignees.map(owned),
        held_assignees: None,
    }
}

fn state_of(scope: &str, state: &str) -> IssueSetStateQuery {
    IssueSetStateQuery {
        target: issue(scope),
        state: state.to_owned(),
    }
}

fn is_write(args: &[String]) -> bool {
    args[0] == "boards" && args[2] != "show"
}

fn written(seen: &Seen) -> Vec<Vec<String>> {
    let seen = seen.lock().unwrap();
    seen.iter().filter(|args| is_write(args)).cloned().collect()
}

#[tokio::test]
async fn get_issue_maps_the_item_its_conversation_revisions_and_links() {
    let (api, seen) = tracker(answer);
    let detail = api.get_issue(&issue("acme/Web App")).await.unwrap();
    let seen = seen.lock().unwrap();
    for args in seen.iter() {
        assert!(
            args.contains(&"https://dev.azure.com/acme".to_owned()),
            "{args:?}"
        );
    }
    let wire = serde_json::to_value(&detail).unwrap();
    assert_eq!(wire["key"], "7");
    assert_eq!(wire["displayKey"], "#7");
    assert_eq!(wire["title"], "Composer loses focus");
    assert_eq!(
        wire["url"],
        "https://dev.azure.com/acme/Web%20App/_workitems/edit/7"
    );
    assert_eq!(
        wire["state"],
        json!({ "category": "closed", "name": "Shipped" })
    );
    assert_eq!(
        wire["states"],
        json!([
            { "category": "open", "name": "Active" },
            { "category": "closed", "name": "Shipped" },
        ])
    );
    assert_eq!(wire["author"]["login"], "octo@acme.test");
    assert_eq!(wire["author"]["name"], "Octo Cat");
    assert_eq!(wire["assignees"][0]["login"], "Theo <theo@acme.test>");
    assert_eq!(
        wire["labels"],
        json!([{ "name": "bug", "color": null }, { "name": "ui", "color": null }])
    );
    assert_eq!(wire["commentCount"], 2);
    assert_eq!(wire["body"], "<p>Typing drops focus.</p>");
    assert_eq!(wire["commentsCursor"], "next-token");
    for permission in ["setState", "edit", "labels", "assignees"] {
        assert_eq!(wire["viewerPermissions"][permission], true);
    }
    let comments = seen
        .iter()
        .find(|args| args.contains(&"comments".to_owned()))
        .unwrap();
    assert!(comments.contains(&"order=desc".to_owned()));
    let ids: Vec<&str> = detail.comments.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["1", "3"]);
    assert_eq!(
        wire["comments"][0],
        json!({
            "id": "1",
            "author": { "login": "julius@acme.test", "name": "Julius", "avatarUrl": null },
            "body": "Repro attached.",
            "createdAt": "2026-07-02T00:00:00Z",
            "url": null,
            "reactions": [
                { "content": "thumbs-up", "count": 2, "actors": [], "viewerHasReacted": true },
            ],
        })
    );
    let events: Vec<Value> = detail
        .events
        .iter()
        .map(|event| json!([event.kind, event.detail, event.created_at]))
        .collect();
    assert_eq!(
        events,
        [
            json!(["closed", "Shipped", "2026-07-03T00:00:00Z"]),
            json!(["labeled", "bug", "2026-07-03T00:00:00Z"]),
        ]
    );
    assert_eq!(
        wire["linkedPullRequests"],
        json!([{
            "repository": "Web App/web",
            "number": 50,
            "title": "fix(web): keep composer focus",
            "url": "https://dev.azure.com/acme/Web%20App/_git/web/pullrequest/50",
            "state": "merged",
            "isDraft": false,
            "closesIssue": false,
        }])
    );
}

#[tokio::test]
async fn update_writes_a_bugs_text_to_repro_steps_in_one_fields_list() {
    let (api, seen) = tracker(|args| {
        if args[0] != "boards" {
            return answer(args);
        }
        let mut bug = work_item_json();
        let fields = bug["fields"].as_object_mut().unwrap();
        fields.remove("System.Description");
        fields.insert(
            "Microsoft.VSTS.TCM.ReproSteps".to_owned(),
            json!("<div>Open the composer.</div>"),
        );
        Ok(bug)
    });
    let detail = api.get_issue(&issue("acme/Web App")).await.unwrap();
    assert_eq!(detail.body, "<div>Open the composer.</div>");
    let change = update_of("acme/Web App", None, Some("Close it."), Some(&["ui"]), None);
    api.update(&change).unwrap().await.unwrap();
    let writes: Vec<Vec<String>> = written(&seen)
        .iter()
        .map(|args| {
            let from = args.iter().position(|arg| arg == "--id").unwrap() + 2;
            let to = args
                .iter()
                .position(|arg| arg == "--only-show-errors")
                .unwrap();
            args[from..to].to_vec()
        })
        .collect();
    assert_eq!(
        writes,
        [[
            "--fields",
            "System.Tags=ui",
            "Microsoft.VSTS.TCM.ReproSteps=Close it."
        ]]
    );
}

#[tokio::test]
async fn filters_open_work_items_by_the_projects_own_finished_states() {
    #[derive(Default)]
    struct Project {
        bodies: Vec<String>,
        hydrated: Vec<String>,
        type_reads: usize,
        finished: String,
        unavailable: bool,
    }
    let project = Arc::new(Mutex::new(Project {
        finished: "Shipped".to_owned(),
        ..Project::default()
    }));
    let state = project.clone();
    let run: RunProcess = Arc::new(move |input: SourceControlProcessInput| {
        let args = input.args;
        let mut project = state.lock().unwrap();
        let body = args
            .iter()
            .position(|arg| arg == "--in-file")
            .map(|index| std::fs::read_to_string(&args[index + 1]).unwrap());
        let answered = match resource(&args) {
            // `az devops invoke` resolves `wit/workitems` to the create route and fails.
            Some("workitems") => Err(json!("KeyError: 'type'")),
            Some("workitemtypes") => {
                project.type_reads += 1;
                if project.unavailable {
                    Err(json!("workflow metadata unavailable"))
                } else {
                    Ok(json!({ "value": [{ "name": "Bug", "states": [
                        { "name": project.finished, "category": "Completed" },
                    ] }] }))
                }
            }
            Some("wiql") => {
                project.bodies.push(body.unwrap());
                Ok(json!({ "workItems": [{ "id": 9 }, { "id": 7 }, { "id": 3 }] }))
            }
            Some("workitemsbatch") => {
                let sent: Value = serde_json::from_str(&body.unwrap()).unwrap();
                let ids: Vec<String> = sent["ids"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(Value::to_string)
                    .collect();
                project.hydrated.push(ids.join(","));
                let mut ninth = work_item_json();
                ninth["id"] = json!(9);
                Ok(json!({ "count": 2, "value": [work_item_json(), ninth] }))
            }
            _ => answer(&args),
        };
        let answered = answered.map(|value| output(value.to_string()));
        Box::pin(async move { answered })
    });
    let api = make(cli(run), std::env::temp_dir());
    let list = IssueListQuery {
        target: scope_target(),
        involvement: IssueInvolvementFilter::Mentioned {
            viewer: "octo@acme.test".to_owned(),
        },
        state: IssueListState::Open,
        limit: 2,
        query: None,
        labels: Some(vec!["o'hare".to_owned()]),
        assignee: Some("theo@acme.test".to_owned()),
        sort: IssueListSort::Created,
        cursor: Some("2026-07-01T00:00:00Z|7".to_owned()),
        refresh: None,
    };
    let page = api.list_issues(&list).await.unwrap();
    api.list_issues(&list).await.unwrap();
    let keys: Vec<&str> = page.items.iter().map(|item| item.key.as_str()).collect();
    assert_eq!(keys, ["9", "7"]);
    assert_eq!(page.next_cursor.as_deref(), Some("2026-07-01T00:00:00Z|7"));
    {
        let project = project.lock().unwrap();
        assert_eq!(project.hydrated, ["9,7", "9,7"]);
        assert_eq!(project.type_reads, 1);
        assert_eq!(project.bodies.len(), 2);
        assert_eq!(project.bodies[1], project.bodies[0]);
        assert!(project.bodies[0].contains("AND [System.State] NOT IN ('shipped')"));
        let sent: Value = serde_json::from_str(&project.bodies[0]).unwrap();
        let query = sent["query"].as_str().unwrap();
        assert!(!query.contains("@RecentMentions"));
        assert!(query.contains(concat!(
            " AND [System.Tags] CONTAINS 'o''hare' AND [System.AssignedTo] = 'theo@acme.test'",
            " AND ([System.CreatedDate] < '2026-07-01T00:00:00Z' OR ([System.CreatedDate] = '2026-07-01T00:00:00Z' AND [System.Id] < 7))",
            " ORDER BY [System.CreatedDate] DESC, [System.Id] DESC",
        )));
    }

    // An explicit refresh rereads the workflow; a failed one keeps the last good states.
    let first_page = IssueListQuery {
        involvement: IssueInvolvementFilter::All,
        labels: None,
        assignee: None,
        sort: IssueListSort::Updated,
        cursor: None,
        ..list
    };
    let refreshed = IssueListQuery {
        refresh: Some(true),
        ..first_page.clone()
    };
    project.lock().unwrap().finished = "Released".to_owned();
    api.list_issues(&refreshed).await.unwrap();
    {
        let project = project.lock().unwrap();
        assert_eq!(project.type_reads, 2);
        assert!(project.bodies[2].contains("AND [System.State] NOT IN ('released')"));
    }
    project.lock().unwrap().unavailable = true;
    let error = api.list_issues(&refreshed).await.unwrap_err();
    assert_eq!(error.operation, "listIssues");
    assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
    api.list_issues(&first_page).await.unwrap();
    let project = project.lock().unwrap();
    assert_eq!(project.type_reads, 3);
    assert!(project.bodies[3].contains("AND [System.State] NOT IN ('released')"));
}

#[tokio::test]
async fn names_the_viewer_without_a_request_that_a_sign_in_could_refuse() {
    let (api, seen) = tracker(answer);
    assert_eq!(api.get_viewer("/w", "dev.azure.com").await.unwrap(), "@Me");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn get_issue_refuses_a_scope_without_a_request() {
    let (api, seen) = tracker(answer);
    let error = api.get_issue(&issue("web")).await.unwrap_err();
    assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn get_issue_reads_every_page_of_a_legacy_organizations_updates() {
    let (api, seen) = tracker(|args| {
        if args[0] == "boards" {
            let mut item = work_item_json();
            item["url"] = json!("https://acme.visualstudio.com/p-guid/_apis/wit/workItems/7");
            item["relations"] = json!([]);
            return Ok(item);
        }
        if resource(args) != Some("updates") {
            return answer(args);
        }
        let rename = |id: usize| {
            json!({
                "id": id,
                "revisedDate": "2026-07-02T00:00:00Z",
                "fields": { "System.Title": { "oldValue": "a", "newValue": format!("title {id}") } },
            })
        };
        let value: Vec<Value> = if args.contains(&"$skip=100".to_owned()) {
            vec![rename(102)]
        } else {
            (2..102).map(rename).collect()
        };
        Ok(json!({ "value": value }))
    });
    let at = IssueTarget {
        host: "acme.visualstudio.com".to_owned(),
        ..issue("Web App")
    };
    let detail = api.get_issue(&at).await.unwrap();
    for args in seen.lock().unwrap().iter() {
        assert!(
            args.contains(&"https://acme.visualstudio.com".to_owned()),
            "{args:?}"
        );
    }
    assert_eq!(
        detail.summary.url,
        "https://acme.visualstudio.com/Web%20App/_workitems/edit/7"
    );
    assert_eq!(detail.events.len(), 101);
    assert_eq!(
        detail.events.last().unwrap().detail.as_deref(),
        Some("title 102")
    );
}

#[tokio::test]
async fn refuses_a_write_azure_cannot_carry_out_as_asked_without_writing() {
    let (api, seen) = tracker(answer);
    let own = "acme/Web App";
    // Work item 7 is in "Web App"; an id alone would let another project's scope write to it.
    let elsewhere = "acme/Other";
    let two: &[&str] = &["a@acme.test", "b@acme.test"];
    let mut refusals = Vec::new();
    for change in [
        update_of(elsewhere, Some("x"), None, None, None),
        update_of(own, None, None, None, Some(two)),
        update_of(own, None, None, Some(&["@/etc/hostname"]), None),
    ] {
        refusals.push(api.update(&change).unwrap().await.unwrap_err().reason);
    }
    refusals.push(
        api.get_issue(&issue("acme/@secrets"))
            .await
            .unwrap_err()
            .reason,
    );
    for change in [
        state_of(elsewhere, "Active"),
        state_of(own, "Closed"),
        state_of(own, "Funded"),
    ] {
        refusals.push(api.set_state(&change).unwrap().await.unwrap_err().reason);
    }
    let failed = IssueTrackerErrorReason::Failed;
    let missing = IssueTrackerErrorReason::NotFound;
    assert_eq!(
        refusals,
        [missing, failed, failed, failed, missing, failed, failed]
    );
    assert!(written(&seen).is_empty());
}

#[tokio::test]
async fn moves_a_work_item_to_a_state_of_its_own_type() {
    let (api, seen) = tracker(answer);
    let change = state_of("acme/Web App", "Shipped");
    api.set_state(&change).unwrap().await.unwrap();
    let states: Vec<String> = written(&seen)
        .iter()
        .map(|args| args[args.iter().position(|arg| arg == "--state").unwrap() + 1].clone())
        .collect();
    assert_eq!(states, ["Shipped"]);
    // A type that reports no states falls back to the stock workflow, plus where the item is.
    let (stock, _) = tracker(|args| {
        if resource(args) == Some("workitemtypes") {
            Ok(json!({ "value": [{ "name": "Bug" }] }))
        } else {
            answer(args)
        }
    });
    let detail = stock.get_issue(&issue("acme/Web App")).await.unwrap();
    let names: Vec<&str> = detail.states.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "New", "To Do", "Active", "Doing", "Resolved", "Done", "Closed", "Removed", "Shipped"
        ]
    );
}

#[tokio::test]
async fn sends_text_that_starts_with_an_at_sign_on_stdin() {
    let writes = Arc::new(Mutex::new(Vec::<(Vec<String>, Option<String>)>::new()));
    let record = writes.clone();
    let run: RunProcess = Arc::new(move |input: SourceControlProcessInput| {
        if is_write(&input.args) {
            record
                .lock()
                .unwrap()
                .push((input.args.clone(), input.stdin));
        }
        let answered = answer(&input.args).map(|value| output(value.to_string()));
        Box::pin(async move { answered })
    });
    let api = make(cli(run), std::env::temp_dir());
    let change = update_of(
        "acme/Web App",
        Some("@/etc/hostname"),
        Some("@notes"),
        None,
        None,
    );
    api.update(&change).unwrap().await.unwrap();
    let filed = IssueCreateQuery {
        target: scope_target(),
        title: "@/etc/hostname".to_owned(),
        body: "@notes".to_owned(),
        labels: Vec::new(),
        assignees: Vec::new(),
    };
    api.create(&filed).unwrap().await.unwrap();
    let writes = writes.lock().unwrap();
    for (args, _) in writes.iter() {
        assert!(
            !args
                .iter()
                .any(|arg| arg.starts_with('@') || arg.contains("=@/"))
        );
    }
    let sent: Vec<(&str, &str, &str)> = writes
        .iter()
        .map(|(args, stdin)| {
            let text = args.iter().find(|arg| arg.ends_with("=@-")).unwrap();
            (args[2].as_str(), text.as_str(), stdin.as_deref().unwrap())
        })
        .collect();
    assert_eq!(
        sent,
        [
            ("update", "--title=@-", "@/etc/hostname"),
            ("update", "--description=@-", "@notes"),
            ("create", "--title=@-", "@/etc/hostname"),
            ("update", "--description=@-", "@notes"),
        ]
    );
}
