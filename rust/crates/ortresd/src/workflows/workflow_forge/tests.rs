#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use futures::FutureExt;
use futures::future::BoxFuture;
use indexmap::IndexMap;

use super::*;
use crate::issue::issue_service::host_accounts::ResolvedIssueUrl;
use crate::issue::issue_service::{IssueListProjectError, IssueListResult, IssueScopeRef};
use crate::server_issue_tracker::{
    IssueCapabilities, IssueState, IssueTrackerKind, IssueViewerPermissions, TrackerIssueDetail,
    TrackerIssueSummary,
};

type Reply<'a, T> = BoxFuture<'a, Result<T, String>>;

const PROJECT: &str = "project-1";

/// The three services, each answering what TypeScript's `Layer.mock` answers. `calls` keeps what
/// each was asked, and `refusal` is what every call fails with.
#[derive(Default)]
struct Services {
    calls: Mutex<Vec<Value>>,
    refusal: Option<String>,
    unregistered: bool,
    entries: Vec<IssueListEntry>,
    problems: Vec<String>,
}

impl Services {
    fn answer<T: Send>(&self, call: Value, answer: T) -> Result<T, String> {
        self.calls.lock().unwrap().push(call);
        match &self.refusal {
            Some(refusal) => Err(refusal.clone()),
            None => Ok(answer),
        }
    }

    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }
}

fn github() -> IssueTrackerKind {
    IssueTrackerKind("github".to_owned())
}

fn summary() -> TrackerIssueSummary {
    TrackerIssueSummary {
        key: "3".to_owned(),
        display_key: "#3".to_owned(),
        title: "It is slow".to_owned(),
        url: "https://github.com/me/app/issues/3".to_owned(),
        author: None,
        state: IssueState {
            category: IssueStateCategory::Closed,
            name: "Closed".to_owned(),
            close_reason: None,
        },
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        updated_at: "2026-01-02T00:00:00Z".to_owned(),
        closed_at: None,
        assignees: Vec::new(),
        labels: Vec::new(),
        comment_count: 0,
    }
}

fn entry() -> IssueListEntry {
    IssueListEntry {
        summary: summary(),
        tracker: github(),
        host: "github.com".to_owned(),
        scope: "me/app".to_owned(),
        project_id: PROJECT.to_owned(),
        project_title: "App".to_owned(),
    }
}

impl WorkflowForgeIssues for Services {
    fn list<'a>(&'a self, input: &'a IssueListInput) -> Reply<'a, IssueListResult> {
        let call = json!({
            "list": input.project_id,
            "state": input.state,
            "labels": input.labels,
            "query": input.query,
            "assignee": input.assignee,
            "sort": input.sort,
            "limit": input.limit,
        });
        let result = IssueListResult {
            viewers: IndexMap::new(),
            trackers: Vec::new(),
            entries: self.entries.clone(),
            errors: (self.problems.iter())
                .map(|message| IssueListProjectError {
                    project_id: PROJECT.to_owned(),
                    project_title: "App".to_owned(),
                    message: message.clone(),
                })
                .collect(),
            next_cursors: IndexMap::new(),
            scopes: Vec::new(),
            delta: None,
            poll: None,
        };
        std::future::ready(self.answer(call, result)).boxed()
    }

    fn detail<'a>(&'a self, input: &'a IssueRef) -> Reply<'a, IssueDetail> {
        let detail = IssueDetail {
            issue: TrackerIssueDetail {
                summary: summary(),
                body: String::new(),
                viewer: None,
                viewer_permissions: IssueViewerPermissions::default(),
                states: Vec::new(),
                reactions: None,
                comments: Vec::new(),
                comments_cursor: None,
                events: Vec::new(),
                linked_pull_requests: Vec::new(),
            },
            tracker: input.tracker.clone(),
            host: "github.com".to_owned(),
            scope: input.scope.clone(),
            project_id: input.project_id.clone(),
            project_title: "App".to_owned(),
            writable: true,
            capabilities: IssueCapabilities::default(),
        };
        std::future::ready(self.answer(json!({ "detail": input }), detail)).boxed()
    }

    fn comment<'a>(&'a self, input: &'a IssueCommentInput) -> Reply<'a, ()> {
        let call = json!({ "comment": input.issue, "body": input.body });
        std::future::ready(self.answer(call, ())).boxed()
    }

    fn set_state<'a>(&'a self, input: &'a IssueSetStateInput) -> Reply<'a, ()> {
        let call = json!({ "setState": input.issue, "state": input.state });
        std::future::ready(self.answer(call, ())).boxed()
    }

    fn create<'a>(&'a self, input: &'a IssueCreateInput) -> Reply<'a, IssueCreateResult> {
        let call = json!({
            "create": input.scope,
            "title": input.title,
            "body": input.body,
            "labels": input.labels,
            "assignees": input.assignees,
        });
        let created = IssueCreateResult {
            key: "9".to_owned(),
            display_key: "#9".to_owned(),
            url: "https://github.com/me/app/issues/9".to_owned(),
        };
        std::future::ready(self.answer(call, created)).boxed()
    }

    fn project_scope<'a>(&'a self, project_id: &'a str) -> Reply<'a, IssueScopeRef> {
        let scope = IssueScopeRef {
            project_id: project_id.to_owned(),
            tracker: github(),
            host: "github.com".to_owned(),
            scope: "me/app".to_owned(),
        };
        std::future::ready(self.answer(json!({ "projectScope": project_id }), scope)).boxed()
    }

    fn resolve_url<'a>(
        &'a self,
        url: &'a str,
        preferred_project_id: &'a str,
    ) -> Reply<'a, ResolvedIssueUrl> {
        let resolved = ResolvedIssueUrl {
            project_id: preferred_project_id.to_owned(),
            tracker: github(),
            host: "github.com".to_owned(),
            scope: "me/app".to_owned(),
            key: "3".to_owned(),
            writable: true,
            issue: None,
        };
        let call = json!({ "resolveUrl": url, "projectId": preferred_project_id });
        std::future::ready(self.answer(call, resolved)).boxed()
    }
}

impl WorkflowForgePullRequests for Services {
    fn list<'a>(&'a self, input: &'a Value) -> Reply<'a, Value> {
        let errors: Vec<Value> = (self.problems.iter())
            .map(|message| json!({ "message": message }))
            .collect();
        let entries: Vec<Value> = (self.entries.iter())
            .map(|entry| json!({ "title": entry.summary.title }))
            .collect();
        let result = json!({ "entries": entries, "errors": errors });
        std::future::ready(self.answer(json!({ "listPullRequests": input }), result)).boxed()
    }

    fn detail<'a>(&'a self, input: &'a Value) -> Reply<'a, Value> {
        let detail = json!({
            "projectId": PROJECT,
            "repository": "Me/App",
            "number": 7,
            "title": "Minutes wrap at the hour",
            "url": "https://github.com/Me/App/pull/7",
            "state": "merged",
        });
        std::future::ready(self.answer(json!({ "pullRequest": input }), detail)).boxed()
    }

    fn comment<'a>(&'a self, input: &'a Value) -> Reply<'a, ()> {
        std::future::ready(self.answer(json!({ "commentPullRequest": input }), ())).boxed()
    }

    fn run_action<'a>(&'a self, input: &'a Value) -> Reply<'a, ()> {
        std::future::ready(self.answer(json!({ "runAction": input }), ())).boxed()
    }
}

impl WorkflowForgeProjects for Services {
    fn get_by_workspace_root<'a>(&'a self, workspace_root: &'a str) -> Reply<'a, Option<String>> {
        let found = (!self.unregistered).then(|| PROJECT.to_owned());
        let call = json!({ "getByWorkspaceRoot": workspace_root });
        std::future::ready(self.answer(call, found)).boxed()
    }
}

type Noted = Arc<Mutex<Vec<ReferenceInput>>>;

fn forge(services: &Arc<Services>) -> WorkflowForge {
    layer(services.clone(), services.clone(), services.clone()).unwrap()
}

fn in_step(forge: &WorkflowForge) -> (WorkflowForge, Noted) {
    let noted = Noted::default();
    let kept = Arc::clone(&noted);
    let references = StepReferences::new(move |reference| {
        kept.lock().unwrap().push(reference);
        std::future::ready(()).boxed()
    });
    (forge.with_step_references(references), noted)
}

fn issue() -> IssueAddress {
    IssueAddress::Issue {
        issue: issue_ref(),
        title: None,
        url: None,
    }
}

fn issue_ref() -> IssueRef {
    IssueRef {
        project_id: PROJECT.to_owned(),
        tracker: github(),
        host: Some("github.com".to_owned()),
        scope: "me/app".to_owned(),
        key: "3".to_owned(),
    }
}

fn pull_request_at(project: &str) -> PullRequestAddress {
    PullRequestAddress::Url {
        project: project.to_owned(),
        url: "https://github.com/Me/App/pull/7".to_owned(),
    }
}

fn reason<T: fmt::Debug>(answer: Answer<T>) -> String {
    answer.unwrap_err().to_string()
}

#[tokio::test]
async fn what_a_step_does_through_the_forge_is_kept_against_it_one_key_per_thing() {
    let forge = forge(&Arc::default());
    let (step, noted) = in_step(&forge);
    // By its address, then as a listing names it: the same pull request either way.
    let by_address = pull_request_at("/home/me/app");
    step.pull_requests_act(&by_address, "merge", None)
        .await
        .unwrap();
    let listed = PullRequestAddress::PullRequest {
        project_id: PROJECT.to_owned(),
        host: "github.com".to_owned(),
        repository: "me/app".to_owned(),
        number: 7,
        title: None,
        url: None,
    };
    step.pull_requests_read(&listed).await.unwrap();
    step.issues_comment(&issue(), "Looking at it.")
        .await
        .unwrap();
    // Outside a step nothing is kept.
    forge.issues_comment(&issue(), "Again.").await.unwrap();

    let noted = noted.lock().unwrap();
    let kept: Vec<_> = (noted.iter())
        .map(|input| {
            (
                input.kind.as_str(),
                input.key.as_str(),
                input.title.as_str(),
                input.state.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        kept,
        [
            ("pullRequest", noted[1].key.as_str(), "", None),
            (
                "pullRequest",
                r#"["github.com","me/app",7]"#,
                "Minutes wrap at the hour",
                Some("merged"),
            ),
            ("issue", r#"["github","github.com","me/app","3"]"#, "", None),
        ]
    );
    assert_eq!(
        noted[1].address,
        json!({
            "projectId": PROJECT,
            "host": "github.com",
            "repository": "me/app",
            "number": 7,
        })
    );
}

#[tokio::test]
async fn a_step_can_name_its_project_by_a_windows_folder() {
    let (step, noted) = in_step(&forge(&Arc::default()));
    for project in ["C:\\Users\\me\\app", "C:/Users/me/app"] {
        step.pull_requests_act(&pull_request_at(project), "merge", None)
            .await
            .unwrap();
    }
    let address = json!({
        "projectId": PROJECT,
        "host": "github.com",
        "repository": "me/app",
        "number": 7,
    });
    let noted = noted.lock().unwrap();
    let addresses: Vec<_> = noted.iter().map(|input| &input.address).collect();
    assert_eq!(addresses, [&address, &address]);
}

#[test]
fn a_steps_pull_requests_are_the_ones_its_thread_was_linked_to_while_it_ran() {
    let link = |number: u64, linked_at: &str, source: &str| {
        json!({
            "host": "github.com",
            "repository": "me/app",
            "number": number,
            "url": format!("https://github.com/me/app/pull/{number}"),
            "source": source,
            "linkedAt": linked_at,
            "snapshot": null,
        })
    };
    let thread = json!({
        "projectId": PROJECT,
        "pullRequests": [
            link(1, "2026-01-01T00:00:00.000Z", "agent"),
            link(2, "2026-01-01T00:10:00.000Z", "agent"),
            link(3, "2026-01-01T00:10:00.000Z", "stack-dismissed"),
        ],
    });
    let hosts = thread_pull_requests().unwrap();
    let since = date_parse("2026-01-01T00:05:00.000Z");
    let references = linked_pull_request_references(&hosts, &thread, since);
    let kept: Vec<_> = (references.iter())
        .map(|reference| (reference.key.as_str(), reference.url.as_deref()))
        .collect();
    assert_eq!(
        kept,
        [(
            r#"["github.com","me/app",2]"#,
            Some("https://github.com/me/app/pull/2")
        )]
    );
    // With no start to compare with, every link counts but a dismissed one.
    let all = linked_pull_request_references(&hosts, &thread, None);
    let keys: Vec<_> = all.iter().map(|reference| &reference.key).collect();
    assert_eq!(
        keys,
        [
            r#"["github.com","me/app",1]"#,
            r#"["github.com","me/app",2]"#
        ]
    );
}

fn standing(state: &str, checks: Value) -> PullRequestStanding {
    standing_of(&json!({
        "state": state,
        "checks": checks,
        "mergeability": "unknown",
        "url": "https://github.com/me/app/pull/7",
    }))
    .unwrap()
}

#[test]
fn required_checks_decide_when_the_host_marks_any_and_a_pending_one_comes_first() {
    let checks = |checks: Value| standing("open", checks).checks;
    assert_eq!(checks(json!([])), StandingChecks::None);
    assert_eq!(
        checks(json!([{ "status": "failure", "placeholder": true }])),
        StandingChecks::None
    );
    assert_eq!(
        checks(json!([{ "status": "success" }, { "status": "skipped" }])),
        StandingChecks::Passing
    );
    for status in ["failure", "cancelled", "action-required"] {
        assert_eq!(
            checks(json!([{ "status": "success" }, { "status": status }])),
            StandingChecks::Failing
        );
    }
    assert_eq!(
        checks(json!([{ "status": "failure" }, { "status": "pending" }])),
        StandingChecks::Pending
    );
    assert_eq!(
        checks(json!([
            { "status": "success", "required": true },
            { "status": "failure", "required": false },
            { "status": "pending" },
        ])),
        StandingChecks::Passing
    );
    assert_eq!(
        serde_json::to_value(standing("merged", json!([]))).unwrap(),
        json!({
            "state": "merged",
            "checks": "none",
            "mergeability": "unknown",
            "url": "https://github.com/me/app/pull/7",
        })
    );
}

#[test]
fn a_wait_on_checks_ends_once_none_is_running_or_none_was_listed_for_two_minutes() {
    let open = |checks: Value| standing("open", checks);
    let until = PullRequestUntil::Checks;
    let passing = json!([{ "status": "success" }]);
    assert!(is_settled(until, &open(passing.clone()), 0));
    assert!(is_settled(
        until,
        &open(json!([{ "status": "failure" }])),
        0
    ));
    assert!(!is_settled(
        until,
        &open(json!([{ "status": "pending" }])),
        600_000
    ));
    assert!(!is_settled(until, &open(json!([])), 119_999));
    assert!(is_settled(until, &open(json!([])), 120_000));
    for until in [PullRequestUntil::Merged, PullRequestUntil::Closed] {
        assert!(!is_settled(until, &open(passing.clone()), 600_000));
        // Either end of a pull request ends every wait on it.
        assert!(is_settled(until, &standing("closed", json!([])), 0));
        assert!(is_settled(until, &standing("merged", json!([])), 0));
    }
}

#[test]
fn an_address_and_a_watch_read_as_typescript_writes_them() {
    let row = serde_json::to_value(entry()).unwrap();
    let address: IssueAddress = serde_json::from_value(row).unwrap();
    assert_eq!(
        address,
        IssueAddress::Issue {
            issue: issue_ref(),
            title: Some("It is slow".to_owned()),
            url: Some("https://github.com/me/app/issues/3".to_owned()),
        }
    );
    let watch = json!({
        "kind": "pullRequest",
        "until": "checks",
        "pullRequest": { "project": "app", "url": "https://github.com/me/app/pull/7" },
    });
    let read: PullRequestWatch = serde_json::from_value(watch.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), watch);
    let listed = json!({
        "kind": "pullRequest",
        "until": "merged",
        "pullRequest": {
            "projectId": PROJECT,
            "host": "github.com",
            "repository": "me/app",
            "number": 7,
        },
    });
    let read: PullRequestWatch = serde_json::from_value(listed.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), listed);
}

#[tokio::test]
async fn issues_are_listed_as_open_ones_unless_the_query_says_otherwise() {
    let services = Arc::new(Services {
        entries: vec![entry()],
        problems: vec!["rate limited".to_owned()],
        ..Services::default()
    });
    let forge = forge(&services);
    let plain = IssueQuery {
        project: PROJECT.to_owned(),
        ..IssueQuery::default()
    };
    // What could be read is answered, whatever else could not.
    assert_eq!(forge.issues_list(&plain).await.unwrap(), [entry()]);
    let narrow = IssueQuery {
        project: "/home/me/app".to_owned(),
        state: Some(IssueListState::All),
        labels: Some(vec!["bug".to_owned()]),
        query: Some("slow".to_owned()),
        assignee: Some("me".to_owned()),
        sort: Some(IssueListSort::Created),
        limit: Some(5),
    };
    forge.issues_list(&narrow).await.unwrap();
    assert_eq!(
        services.calls(),
        [
            json!({
                "list": PROJECT,
                "state": "open",
                "labels": null,
                "query": null,
                "assignee": null,
                "sort": null,
                "limit": null,
            }),
            json!({ "getByWorkspaceRoot": "/home/me/app" }),
            json!({
                "list": PROJECT,
                "state": "all",
                "labels": ["bug"],
                "query": "slow",
                "assignee": "me",
                "sort": "created",
                "limit": 5,
            }),
        ]
    );
}

#[tokio::test]
async fn a_listing_that_read_nothing_fails_with_its_first_problem() {
    let services = Arc::new(Services {
        problems: vec!["rate limited".to_owned(), "offline".to_owned()],
        ..Services::default()
    });
    let query = IssueQuery {
        project: PROJECT.to_owned(),
        ..IssueQuery::default()
    };
    let issues = forge(&services).issues_list(&query).await;
    assert_eq!(reason(issues), "Could not list issues: rate limited");
    let query = PullRequestQuery {
        project: PROJECT.to_owned(),
        ..PullRequestQuery::default()
    };
    let pull_requests = forge(&services).pull_requests_list(&query).await;
    assert_eq!(
        reason(pull_requests),
        "Could not list pull requests: rate limited"
    );
    // Nothing found and nothing wrong is an empty listing.
    let quiet = forge(&Arc::default());
    let found = quiet.pull_requests_list(&query).await.unwrap();
    assert_eq!(found, Vec::<Value>::new());
}

#[tokio::test]
async fn pull_requests_are_listed_and_read_past_any_held_copy() {
    let services = Arc::new(Services {
        entries: vec![entry()],
        ..Services::default()
    });
    let forge = forge(&services);
    let query = PullRequestQuery {
        project: PROJECT.to_owned(),
        state: Some("merged".to_owned()),
        query: Some("slow".to_owned()),
        limit: Some(5),
    };
    let found = forge.pull_requests_list(&query).await.unwrap();
    assert_eq!(found, [json!({ "title": "It is slow" })]);
    let plain = PullRequestQuery {
        project: PROJECT.to_owned(),
        ..PullRequestQuery::default()
    };
    forge.pull_requests_list(&plain).await.unwrap();
    let pull_request = pull_request_at(PROJECT);
    forge.pull_requests_read(&pull_request).await.unwrap();
    forge
        .pull_requests_comment(&pull_request, "Nice.")
        .await
        .unwrap();
    forge
        .pull_requests_act(&pull_request, "merge", Some("squash"))
        .await
        .unwrap();
    let named = |more: Value| {
        pull_request_input(
            &PullRequestRef {
                project_id: PROJECT.to_owned(),
                host: "github.com".to_owned(),
                repository: "me/app".to_owned(),
                number: 7,
            },
            more,
        )
    };
    let listed = json!({ "projectId": PROJECT, "state": "merged", "query": "slow", "limit": 5 });
    assert_eq!(
        services.calls(),
        [
            json!({ "listPullRequests": listed }),
            json!({ "listPullRequests": { "projectId": PROJECT, "state": "open" } }),
            json!({ "pullRequest": named(json!({ "allowStale": false })) }),
            json!({ "commentPullRequest": named(json!({ "body": "Nice." })) }),
            json!({ "runAction": named(json!({ "action": "merge", "mergeMethod": "squash" })) }),
        ]
    );
}

#[tokio::test]
async fn an_issue_is_read_moved_and_filed_and_each_is_kept_with_what_is_known_of_it() {
    let services = Arc::<Services>::default();
    let (step, noted) = in_step(&forge(&services));
    let by_address = IssueAddress::Url {
        project: PROJECT.to_owned(),
        url: "https://github.com/me/app/issues/3".to_owned(),
    };
    step.issues_read(&by_address).await.unwrap();
    step.issues_set_state(&by_address, "Closed").await.unwrap();
    let listed = IssueAddress::Issue {
        issue: issue_ref(),
        title: Some("It is slow".to_owned()),
        url: None,
    };
    step.issues_comment(&listed, "Looking.").await.unwrap();
    let filed = IssueCreate {
        project: PROJECT.to_owned(),
        title: "Faster".to_owned(),
        ..IssueCreate::default()
    };
    assert_eq!(step.issues_create(&filed).await.unwrap().key, "9");
    let calls = services.calls();
    assert_eq!(calls[3]["setState"], json!(issue_ref()));
    assert_eq!(calls[3]["state"], "Closed");
    assert_eq!(calls[5], json!({ "projectScope": PROJECT }));
    assert_eq!(
        calls[6],
        json!({
            "create": {
                "projectId": PROJECT,
                "tracker": "github",
                "host": "github.com",
                "scope": "me/app",
            },
            "title": "Faster",
            "body": "",
            "labels": [],
            "assignees": [],
        })
    );
    let noted = noted.lock().unwrap();
    let kept: Vec<_> = (noted.iter())
        .map(|input| {
            (
                input.key.as_str(),
                input.title.as_str(),
                input.url.as_deref(),
                input.state.as_deref(),
            )
        })
        .collect();
    let three = r#"["github","github.com","me/app","3"]"#;
    let at = Some("https://github.com/me/app/issues/3");
    assert_eq!(
        kept,
        [
            (three, "It is slow", at, Some("closed")),
            (three, "", at, None),
            (three, "It is slow", None, None),
            (
                r#"["github","github.com","me/app","9"]"#,
                "Faster",
                Some("https://github.com/me/app/issues/9"),
                Some("open"),
            ),
        ]
    );
}

#[tokio::test]
async fn a_refusal_says_what_was_being_done_and_keeps_no_reference() {
    let services = Arc::new(Services {
        refusal: Some("no".to_owned()),
        ..Services::default()
    });
    let (step, noted) = in_step(&forge(&services));
    let listed = PullRequestAddress::PullRequest {
        project_id: PROJECT.to_owned(),
        host: "github.com".to_owned(),
        repository: "me/app".to_owned(),
        number: 7,
        title: None,
        url: None,
    };
    let query = IssueQuery {
        project: PROJECT.to_owned(),
        ..IssueQuery::default()
    };
    let pull_requests = PullRequestQuery {
        project: PROJECT.to_owned(),
        ..PullRequestQuery::default()
    };
    let filed = IssueCreate {
        project: PROJECT.to_owned(),
        ..IssueCreate::default()
    };
    let linked = IssueAddress::Url {
        project: PROJECT.to_owned(),
        url: "https://github.com/me/app/issues/3".to_owned(),
    };
    let reasons = [
        reason(step.issues_list(&query).await),
        reason(step.issues_read(&issue()).await),
        reason(step.issues_read(&linked).await),
        reason(step.issues_comment(&issue(), "Hi").await),
        reason(step.issues_set_state(&issue(), "Closed").await),
        reason(step.issues_create(&filed).await),
        reason(step.pull_requests_list(&pull_requests).await),
        reason(step.pull_requests_read(&listed).await),
        reason(step.pull_requests_comment(&listed, "Hi").await),
        reason(step.pull_requests_act(&listed, "reopen", None).await),
        reason(
            step.pull_requests_read(&pull_request_at("/home/me/app"))
                .await,
        ),
    ];
    assert_eq!(
        reasons,
        [
            "Could not list issues: no",
            "Could not read the issue: no",
            "Could not find the issue at https://github.com/me/app/issues/3: no",
            "Could not comment on the issue: no",
            "Could not change the issue's state: no",
            "Could not find the project's issue tracker: no",
            "Could not list pull requests: no",
            "Could not read the pull request: no",
            "Could not comment on the pull request: no",
            "Could not reopen the pull request: no",
            "Could not read the project: no",
        ]
    );
    assert!(noted.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_unregistered_folder_and_a_wrong_address_are_refused_before_the_host_is_asked() {
    let services = Arc::new(Services {
        unregistered: true,
        ..Services::default()
    });
    let forge = forge(&services);
    let elsewhere = forge.pull_requests_read(&pull_request_at("/srv/app")).await;
    assert_eq!(reason(elsewhere), "No project is registered at /srv/app.");
    let not_one = PullRequestAddress::Url {
        project: PROJECT.to_owned(),
        url: "https://github.com/me/app".to_owned(),
    };
    assert_eq!(
        reason(forge.pull_requests_read(&not_one).await),
        "https://github.com/me/app is not a pull request address."
    );
    assert_eq!(
        services.calls(),
        [json!({ "getByWorkspaceRoot": "/srv/app" })]
    );
}

#[tokio::test]
async fn a_blank_project_is_refused_before_anything_is_asked() {
    let services = Arc::<Services>::default();
    let forge = forge(&services);
    for blank in ["", "  ", "\u{feff}"] {
        let project = blank.to_owned();
        let issues = IssueQuery {
            project: project.clone(),
            ..IssueQuery::default()
        };
        let filed = IssueCreate {
            project: project.clone(),
            ..IssueCreate::default()
        };
        let pull_requests = PullRequestQuery {
            project: project.clone(),
            ..PullRequestQuery::default()
        };
        let by_url = IssueAddress::Url {
            project,
            url: "https://github.com/me/app/issues/3".to_owned(),
        };
        let refused = [
            reason(forge.issues_list(&issues).await),
            reason(forge.issues_create(&filed).await),
            reason(forge.issues_read(&by_url).await),
            reason(forge.pull_requests_list(&pull_requests).await),
            reason(forge.pull_requests_read(&pull_request_at(blank)).await),
        ];
        assert_eq!(refused, ["Schema validation failed: Unknown error"; 5]);
    }
    assert!(services.calls().is_empty());
}

#[tokio::test]
async fn a_server_without_trackers_says_so_to_every_call() {
    let forge = unavailable();
    let issues = "Issues are not available to workflows on this server.";
    assert_eq!(
        reason(forge.issues_list(&IssueQuery::default()).await),
        issues
    );
    assert_eq!(reason(forge.issues_read(&issue()).await), issues);
    assert_eq!(reason(forge.issues_comment(&issue(), "").await), issues);
    assert_eq!(reason(forge.issues_set_state(&issue(), "").await), issues);
    assert_eq!(
        reason(forge.issues_create(&IssueCreate::default()).await),
        issues
    );
    let pull_requests = "Pull requests are not available to workflows on this server.";
    let pull_request = pull_request_at(PROJECT);
    assert_eq!(
        reason(forge.pull_requests_list(&PullRequestQuery::default()).await),
        pull_requests
    );
    assert_eq!(
        reason(forge.pull_requests_read(&pull_request).await),
        pull_requests
    );
    assert_eq!(
        reason(forge.pull_requests_comment(&pull_request, "").await),
        pull_requests
    );
    assert_eq!(
        reason(forge.pull_requests_act(&pull_request, "merge", None).await),
        pull_requests
    );
}

#[test]
fn a_pull_request_failure_reads_as_the_contract_error_says_it() {
    let said = services::pull_request_error_message;
    let unavailable = |reason: &str, more: Value| {
        let mut error = json!({ "_tag": "PullRequestUnavailableError", "reason": reason });
        if let (Some(error), Value::Object(more)) = (error.as_object_mut(), more) {
            error.extend(more);
        }
        said(error)
    };
    assert_eq!(
        said(json!({
            "_tag": "PullRequestOperationError",
            "operation": "merge",
            "detail": "It conflicts.",
        })),
        "Pull request operation merge failed: It conflicts."
    );
    assert_eq!(
        unavailable("cli-missing", json!({})),
        "The tool this host is read through is not installed or set up."
    );
    assert_eq!(
        unavailable("cli-missing", json!({ "requirement": "Install gh." })),
        "Install gh."
    );
    assert_eq!(
        unavailable("cli-unauthenticated", json!({})),
        "This host has no working credentials."
    );
    assert_eq!(
        unavailable("provider-unsupported", json!({})),
        "Change requests cannot be browsed for this project's host yet."
    );
    assert_eq!(
        unavailable("repository-without-project", json!({ "host": "git.me" })),
        "No project in Ortres is on git.me. Add any git.me project to read its change requests."
    );
    assert_eq!(
        unavailable("repository-without-project", json!({ "repository": "a/b" })),
        "a/b is not a project in Ortres. Add it as a project to read its change requests."
    );
    assert_eq!(
        unavailable("repository-without-project", json!({})),
        "This repository is not a project in Ortres. Add it as a project to read its change requests."
    );
}
