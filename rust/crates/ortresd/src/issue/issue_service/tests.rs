#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use ortres_shared::git_remote::normalize_git_remote_url;
use ortres_store::issue_tracker_bindings::AccountRow;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::host_accounts::{
    IssueAssigneeChange, IssueAssigneeChanges, IssueCommentInput, IssueCommentsPageInput,
    IssueLabelChanges, IssueReactionInput, IssueRef, IssueSetStateInput, IssueUpdateInput,
};
use super::*;
use crate::forge::source_control_core::server_issue_tracker_host::current_issue_tracker_account;
use crate::forge::source_control_core::server_source_control_rate_limit::is_interactive;
use crate::forge::source_control_core::shared_definition::IssueLink;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::server_issue_tracker::{
    IssueCommentQuery, IssueCommentsPage, IssueCommentsQuery, IssueCreateQuery, IssueCreateResult,
    IssueReactionContent, IssueReactionQuery, IssueSetStateQuery, IssueTarget,
    IssueTrackerProbeResult, IssueUpdateQuery, ParsedIssueUrl, StandaloneIssueTrackerApi,
    StandaloneIssueTrackerCredential, StandaloneIssueTrackerDescriptor, TrackerIssueDetail,
    TrackerIssuePage,
};
use serde_json::Value;

type Listing =
    Box<dyn Fn(&IssueListQuery) -> Result<TrackerIssuePage, IssueTrackerError> + Send + Sync>;
type Reading =
    Box<dyn Fn(&IssueTarget) -> Result<TrackerIssueDetail, IssueTrackerError> + Send + Sync>;
type Parsing = Box<dyn Fn(&str, Option<&str>) -> Option<ParsedIssueUrl> + Send + Sync>;
type Updating = Box<dyn Fn(&IssueUpdateQuery) -> Result<(), IssueTrackerError> + Send + Sync>;
type Calls = Arc<Mutex<Vec<String>>>;

pub(crate) struct Fake {
    pub(crate) kind: IssueTrackerKind,
    pub(crate) capabilities: IssueCapabilities,
    pub(crate) descriptor: Option<StandaloneIssueTrackerDescriptor>,
    pub(crate) viewer: Box<dyn Fn() -> String + Send + Sync>,
    pub(crate) listing: Listing,
    pub(crate) reading: Reading,
    pub(crate) parsing: Parsing,
    pub(crate) updating: Updating,
    pub(crate) base_url: Option<Box<dyn Fn() -> String + Send + Sync>>,
    pub(crate) calls: Calls,
}

fn issue(key: &str, updated_at: &str) -> TrackerIssueDetail {
    serde_json::from_value(json!({
        "key": key,
        "displayKey": format!("#{key}"),
        "title": format!("Issue {key}"),
        "url": format!("https://github.com/acme/web/issues/{key}"),
        "author": null,
        "state": { "category": "open", "name": "open" },
        "createdAt": "2026-07-01T00:00:00Z",
        "updatedAt": updated_at,
        "closedAt": null,
        "assignees": [],
        "labels": [],
        "commentCount": 0,
        "body": "",
        "viewer": "julius",
        "viewerPermissions": {
            "setState": true, "comment": true, "edit": true, "labels": true, "assignees": true
        },
        "states": [],
        "comments": [],
        "commentsCursor": null,
        "events": [],
        "linkedPullRequests": []
    }))
    .unwrap()
}

fn plain(key: &str) -> TrackerIssueDetail {
    issue(key, "2026-07-02T00:00:00Z")
}

fn page(items: Vec<TrackerIssueDetail>, next_cursor: Option<&str>) -> TrackerIssuePage {
    TrackerIssuePage {
        items: items.into_iter().map(|issue| issue.summary).collect(),
        next_cursor: next_cursor.map(str::to_string),
    }
}

fn kind(name: &str) -> IssueTrackerKind {
    IssueTrackerKind(name.to_string())
}

pub(crate) fn fake(name: &str) -> Fake {
    Fake {
        kind: kind(name),
        capabilities: IssueCapabilities {
            create: true,
            edit: true,
            comment: true,
            labels: true,
            assignees: true,
            reactions: false,
            templates: false,
            linked_pull_requests: true,
            events: true,
            search: true,
        },
        descriptor: None,
        viewer: Box::new(|| "julius".to_string()),
        listing: Box::new(|_| Ok(page(Vec::new(), None))),
        reading: Box::new(|target| Ok(plain(&target.key))),
        parsing: Box::new(|_, _| None),
        updating: Box::new(|_| Ok(())),
        base_url: None,
        calls: Calls::default(),
    }
}

fn descriptor(name: &str, host: &str) -> StandaloneIssueTrackerDescriptor {
    StandaloneIssueTrackerDescriptor {
        tracker: kind(name),
        display_name: name.to_string(),
        host: host.to_string(),
        scope_noun: "team".to_string(),
        requires_base_url: None,
        base_url_placeholder: None,
        credential: StandaloneIssueTrackerCredential {
            label: "Personal API key".to_string(),
            help_url: None,
        },
    }
}

/// A standalone tracker shaped like Linear: its own host, team keys for scopes, `ENG-1` keys.
pub(crate) fn linear() -> Fake {
    Fake {
        descriptor: Some(descriptor("linear", "linear.app")),
        viewer: Box::new(|| "usr_julius".to_string()),
        reading: Box::new(|target| Ok(linear_issue(&target.key, "acme"))),
        parsing: Box::new(|url, _| {
            let workspace = [
                ("acme", "old-title"),
                ("acme", "issue-title"),
                ("acme", "canonical-title"),
                ("other-workspace", "old-title"),
                ("other-workspace", "canonical-title"),
            ]
            .into_iter()
            .find(|(workspace, title)| {
                url == format!("https://linear.app/{workspace}/issue/ENG-1/{title}")
            })?
            .0;
            Some(ParsedIssueUrl {
                link: IssueLink {
                    host: "linear.app".to_string(),
                    scope: "ENG".to_string(),
                    scope_alias: None,
                    key: "ENG-1".to_string(),
                },
                workspace: workspace.to_string(),
            })
        }),
        ..fake("linear")
    }
}

fn linear_issue(key: &str, workspace: &str) -> TrackerIssueDetail {
    let mut issue = plain(key);
    issue.summary.url = format!("https://linear.app/{workspace}/issue/{key}/canonical-title");
    issue.summary.display_key = key.to_string();
    issue
}

impl Fake {
    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}

impl IssueTrackerApi for Fake {
    fn create<'a>(
        &'a self,
        input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Result<IssueCreateResult, IssueTrackerError>>> {
        Some(Box::pin(async move {
            let scope = &input.target.scope;
            self.record(format!("create {scope}"));
            Ok(IssueCreateResult {
                key: format!("{scope}-1"),
                display_key: format!("{scope}-1"),
                url: format!("https://linear.app/acme/issue/{scope}-1"),
            })
        }))
    }
    fn kind(&self) -> &IssueTrackerKind {
        &self.kind
    }
    fn capabilities(&self) -> &IssueCapabilities {
        &self.capabilities
    }
    fn standalone(&self) -> Option<&StandaloneIssueTrackerDescriptor> {
        self.descriptor.as_ref()
    }
    fn get_viewer<'a>(
        &'a self,
        _cwd: &'a str,
        _host: &'a str,
    ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
        Box::pin(async move { Ok((self.viewer)()) })
    }
    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
        Box::pin(async move { (self.listing)(input) })
    }
    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
        Box::pin(async move { (self.reading)(input) })
    }
    fn get_comments<'a>(
        &'a self,
        _input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
        Box::pin(async move {
            self.record(format!("comments interactive={}", is_interactive()));
            Ok(IssueCommentsPage {
                comments: Vec::new(),
                next_cursor: None,
            })
        })
    }
    fn comment<'a>(
        &'a self,
        input: &'a IssueCommentQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.record(format!(
                "comment {}#{} interactive={}",
                input.target.scope,
                input.target.key,
                is_interactive()
            ));
            Ok(())
        }))
    }
    fn set_state<'a>(
        &'a self,
        input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.record(format!("state {}", input.state));
            Ok(())
        }))
    }
    fn update<'a>(
        &'a self,
        input: &'a IssueUpdateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move { (self.updating)(input) }))
    }
    fn set_reaction<'a>(
        &'a self,
        _input: &'a IssueReactionQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.record("reaction".to_string());
            Ok(())
        }))
    }
}

impl StandaloneIssueTrackerApi for Fake {
    fn parse_issue_url(&self, url: &str, base_url: Option<&str>) -> Option<ParsedIssueUrl> {
        (self.parsing)(url, base_url)
    }
    fn resolve_host<'a>(&'a self) -> Option<BoxFuture<'a, Result<String, IssueTrackerError>>> {
        let base_url = self.base_url.as_ref()?;
        Some(Box::pin(async move { Ok(authority(&base_url())) }))
    }
    fn resolve_base_url<'a>(
        &'a self,
    ) -> Option<BoxFuture<'a, Result<Option<String>, IssueTrackerError>>> {
        let base_url = self.base_url.as_ref()?;
        Some(Box::pin(async move { Ok(Some(base_url())) }))
    }
    fn probe_credential<'a>(
        &'a self,
        _token: &'a str,
        _base_url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<IssueTrackerProbeResult, IssueTrackerError>> {
        Box::pin(async { panic!("the service does not probe credentials") })
    }
}

fn authority(url: &str) -> String {
    let (_, rest) = url.split_once("://").unwrap();
    rest.split('/').next().unwrap().to_lowercase()
}

fn project(id: &str) -> IssueProject {
    IssueProject {
        id: id.to_string(),
        title: id.to_string(),
        workspace_root: format!("/w/{id}"),
        repository_identity: None,
        tracked_folders: Vec::new(),
    }
}

fn on(id: &str, provider: &str, host: &str, repository: &str) -> IssueProject {
    repository_project(id, provider, host, repository, None)
}

pub(crate) fn repo(id: &str, repository: &str) -> IssueProject {
    on(id, "github", "github.com", repository)
}

fn repository_project(
    id: &str,
    provider: &str,
    host: &str,
    repository: &str,
    origin: Option<&str>,
) -> IssueProject {
    let remote = format!("https://{host}/{repository}.git");
    let mut identity = json!({
        "canonicalKey": normalize_git_remote_url(&remote),
        "locator": { "source": "git-remote", "remoteName": "origin", "remoteUrl": remote },
        "provider": provider,
        "displayName": repository
    });
    if let Some(origin) = origin {
        identity["origin"] = json!({ "canonicalKey": origin });
    }
    IssueProject {
        repository_identity: Some(serde_json::from_value(identity).unwrap()),
        ..project(id)
    }
}

struct Projects(Vec<IssueProject>);

impl IssueProjects for Projects {
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<IssueProject>, String>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
    fn get_shell<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<IssueProject>, String>> {
        Box::pin(async move { Ok(self.0.iter().find(|p| p.id == project_id).cloned()) })
    }
}

struct NoIdentity;

impl IssueRepositoryIdentities for NoIdentity {
    fn resolve<'a>(
        &'a self,
        _workspace_root: &'a str,
    ) -> BoxFuture<'a, Option<RepositoryIdentity>> {
        Box::pin(async { None })
    }
}

#[derive(Default)]
pub(crate) struct Bindings {
    bound: Mutex<Vec<(String, Value)>>,
    unreadable: bool,
    reads: AtomicUsize,
}

impl IssueTrackerBindingsStore for Bindings {
    fn list_accounts(&self) -> Result<Vec<AccountRow>, String> {
        Ok(self
            .bound
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(_, binding)| {
                Some(AccountRow {
                    tracker: binding["tracker"].as_str()?.to_string(),
                    account_id: binding["accountId"].as_str()?.to_string(),
                })
            })
            .collect())
    }
    fn add_account(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Err("the service only reads".to_string())
    }
    fn remove_account(&self, _: &str, _: Option<&str>) -> Result<(), String> {
        Err("the service only reads".to_string())
    }
    fn list(&self, _project_id: Option<&str>) -> Result<Vec<(String, Value)>, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.unreadable {
            return Err("disk I/O error".to_string());
        }
        Ok(self.bound.lock().unwrap().clone())
    }
    fn set(&self, _: &str, _: Option<&Value>, _: &str) -> Result<(), String> {
        Err("the service only reads".to_string())
    }
}

pub(crate) fn bindings(bound: &[(&str, Value)]) -> Arc<Bindings> {
    Arc::new(Bindings {
        bound: Mutex::new(
            bound
                .iter()
                .map(|(id, binding)| ((*id).to_string(), binding.clone()))
                .collect(),
        ),
        ..Bindings::default()
    })
}

pub(crate) fn service_with(
    projects: Vec<IssueProject>,
    trackers: Vec<Fake>,
    store: Arc<Bindings>,
) -> IssueService {
    service_with_identities(projects, trackers, store, Arc::new(NoIdentity))
}

fn service_with_identities(
    projects: Vec<IssueProject>,
    trackers: Vec<Fake>,
    store: Arc<Bindings>,
    identities: Arc<dyn IssueRepositoryIdentities>,
) -> IssueService {
    let mut hosted: Vec<Arc<dyn IssueTrackerApi>> = Vec::new();
    let mut standalone: Vec<Arc<dyn StandaloneIssueTrackerApi>> = Vec::new();
    for tracker in trackers {
        if tracker.descriptor.is_some() {
            standalone.push(Arc::new(tracker));
        } else {
            hosted.push(Arc::new(tracker));
        }
    }
    IssueService::new(
        Arc::new(IssueTrackerRegistry::from_trackers(hosted, standalone)),
        Arc::new(Projects(projects)),
        identities,
        store,
        built_in_source_control_definitions().unwrap(),
        0,
    )
}

struct TrackedIdentities(RepositoryIdentity);

impl IssueRepositoryIdentities for TrackedIdentities {
    fn resolve<'a>(&'a self, workspace_root: &'a str) -> BoxFuture<'a, Option<RepositoryIdentity>> {
        let identity = (workspace_root == "/w/multi/mobile").then(|| self.0.clone());
        Box::pin(async move { identity })
    }
}

#[tokio::test]
async fn an_issue_url_in_a_tracked_folder_resolves_to_its_project() {
    let mut multi = project("multi");
    multi.tracked_folders = vec![IssueTrackedFolder {
        path: "/w/multi/mobile".to_owned(),
    }];
    let mobile = repository_project("multi", "github", "github.com", "acme/mobile", None)
        .repository_identity
        .unwrap();
    let service = service_with_identities(
        vec![multi],
        vec![fake("github")],
        bindings(&[]),
        Arc::new(TrackedIdentities(mobile)),
    );
    let found = service
        .resolve_url("https://github.com/acme/mobile/issues/12", Some("multi"))
        .await
        .unwrap();
    assert_eq!(
        resolved(&found),
        ("multi", "github.com", "acme/mobile", "12", true)
    );
}

pub(crate) fn service(projects: Vec<IssueProject>, trackers: Vec<Fake>) -> IssueService {
    service_with(projects, trackers, bindings(&[]))
}

fn reference(project: &str, tracker: &str, scope: &str, key: &str) -> IssueRef {
    IssueRef {
        project_id: project.to_string(),
        tracker: kind(tracker),
        host: None,
        scope: scope.to_string(),
        key: key.to_string(),
    }
}

fn open() -> IssueListInput {
    IssueListInput {
        state: Some(IssueListState::Open),
        ..IssueListInput::default()
    }
}

fn resolved(found: &host_accounts::ResolvedIssueUrl) -> (&str, &str, &str, &str, bool) {
    (
        &found.project_id,
        &found.host,
        &found.scope,
        &found.key,
        found.writable,
    )
}

fn taken(calls: &Calls) -> Vec<String> {
    let mut taken = std::mem::take(&mut *calls.lock().unwrap());
    taken.sort();
    taken
}

fn entries(result: &IssueListResult) -> Vec<(&str, &str)> {
    result
        .entries
        .iter()
        .map(|entry| (entry.project_id.as_str(), entry.summary.key.as_str()))
        .collect()
}

#[tokio::test]
async fn places_a_project_where_its_host_keeps_its_issues() {
    let service = service(
        vec![on(
            "p",
            "azure-devops",
            "dev.azure.com",
            "acme/Web App/_git/web",
        )],
        vec![fake("azure-devops")],
    );
    let scope = service.project_scope("p", None, None).await.unwrap();
    assert_eq!(
        json!(scope),
        json!({
            "projectId": "p",
            "tracker": "azure-devops",
            "host": "dev.azure.com",
            "scope": "acme/Web App"
        })
    );
}

#[tokio::test]
async fn reads_another_repository_on_the_same_host_but_refuses_to_write_to_it() {
    let tracker = fake("github");
    let writes = Arc::clone(&tracker.calls);
    let github = service(vec![repo("web", "acme/web")], vec![tracker]);
    let own = reference("web", "github", "acme/web", "1");
    let external = reference("web", "github", "other/backend", "7");

    assert!(github.detail(&own).await.unwrap().writable);
    // The external issue is served by the project's checkout and credentials, read-only.
    let detail = github.detail(&external).await.unwrap();
    assert_eq!(
        (detail.writable, detail.scope.as_str()),
        (false, "other/backend")
    );
    let comment = |issue: &IssueRef, body: &str| IssueCommentInput {
        issue: issue.clone(),
        body: body.to_string(),
    };
    github.comment(&comment(&own, "ok")).await.unwrap();
    let refused = github.comment(&comment(&external, "no")).await.unwrap_err();
    assert_eq!(json!(refused)["reason"], "read-only");
    assert_eq!(taken(&writes), ["comment acme/web#1 interactive=true"]);

    // A link's port picks the server: the project bound with it, not a default-port namesake.
    let ported = service(
        vec![
            on("plain", "forgejo", "gitea.test", "acme/web"),
            on("ported", "forgejo", "gitea.test:8443", "acme/web"),
        ],
        vec![fake("forgejo")],
    );
    let found = ported
        .resolve_url("https://gitea.test:8443/acme/web/issues/3", None)
        .await
        .unwrap();
    assert_eq!(
        resolved(&found),
        ("ported", "gitea.test:8443", "acme/web", "3", true)
    );
    let found = ported
        .resolve_url("https://gitea.test/acme/web/issues/3", None)
        .await
        .unwrap();
    assert_eq!(
        (found.project_id.as_str(), found.host.as_str()),
        ("plain", "gitea.test")
    );

    // A GitHub Enterprise Server's hostname need not say "github"; its project vouches for it.
    // The same holds for a self-hosted Forgejo.
    for (id, provider) in [("ghes", "github"), ("forge", "forgejo")] {
        let hosted = service(
            vec![on(id, provider, "code.acme.test", "acme/web")],
            vec![fake(provider)],
        );
        let found = hosted
            .resolve_url("https://code.acme.test/acme/web/issues/7", None)
            .await
            .unwrap();
        assert_eq!(
            resolved(&found),
            (id, "code.acme.test", "acme/web", "7", true)
        );
    }

    // A fork lists its upstream's issues and its own, counted once, and may write to both.
    let tracker = Fake {
        listing: Box::new(|input| Ok(page(vec![plain(&input.target.scope)], None))),
        ..fake("github")
    };
    let writes = Arc::clone(&tracker.calls);
    let forked = service(
        vec![repository_project(
            "fork",
            "github",
            "github.com",
            "acme/web",
            Some("github.com/me/web"),
        )],
        vec![tracker],
    );
    let listed = forked.list(&open()).await.unwrap();
    let mut scopes: Vec<&str> = listed.entries.iter().map(|e| e.scope.as_str()).collect();
    scopes.sort_unstable();
    assert_eq!(scopes, ["acme/web", "me/web"]);
    assert_eq!(listed.trackers.len(), 1);
    assert_eq!(listed.trackers[0].project_count, 1);
    forked
        .comment(&comment(&reference("fork", "github", "me/web", "1"), "ok"))
        .await
        .unwrap();
    assert_eq!(taken(&writes), ["comment me/web#1 interactive=true"]);

    // Another host is not reachable through this project's credentials at all.
    let elsewhere = IssueRef {
        host: Some("ghe.example.test".to_string()),
        ..own
    };
    let refused = github.detail(&elsewhere).await.unwrap_err();
    assert_eq!(refused, IssueError::unsupported_tracker());
}

#[tokio::test]
async fn does_not_call_a_github_issue_url_unbrowsable_without_a_github_checkout() {
    let service = service(vec![project("folder")], vec![fake("github")]);
    let resolved = service
        .resolve_url("https://github.com/acme/web/issues/1", Some("folder"))
        .await;
    assert_ne!(resolved.err(), Some(IssueError::unsupported_tracker()));
}

#[tokio::test]
async fn resolves_both_legacy_azure_work_item_urls_through_the_bound_project() {
    let host = "acme.visualstudio.com";
    let service = service(
        vec![
            on("api", "azure-devops", host, "Api/_git/api"),
            on(
                "web",
                "azure-devops",
                host,
                "DefaultCollection/Web/_git/web",
            ),
        ],
        vec![fake("azure-devops")],
    );
    for path in ["Web", "DefaultCollection/Web"] {
        let url = format!("https://{host}/{path}/_workitems/edit/9");
        let found = service.resolve_url(&url, Some("api")).await.unwrap();
        assert_eq!(
            resolved(&found),
            ("web", host, "DefaultCollection/Web", "9", true)
        );
    }
}

#[tokio::test]
async fn sends_writes_as_interactive_requests_and_reads_as_background_ones() {
    let tracker = fake("github");
    let calls = Arc::clone(&tracker.calls);
    let service = service(vec![repo("web", "acme/web")], vec![tracker]);
    let issue = reference("web", "github", "acme/web", "42");
    service
        .comments(&IssueCommentsPageInput {
            issue: issue.clone(),
            cursor: "next".to_string(),
        })
        .await
        .unwrap();
    service
        .comment(&IssueCommentInput {
            issue,
            body: "Repro attached.".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "comments interactive=false",
            "comment acme/web#42 interactive=true"
        ]
    );
}

#[tokio::test]
async fn refuses_what_the_tracker_did_not_declare_before_calling_it() {
    let tracker = fake("github");
    let calls = Arc::clone(&tracker.calls);
    let service = service(vec![repo("web", "acme/web")], vec![tracker]);
    let issue = reference("web", "github", "acme/web", "1");
    // The state is the tracker's own name, passed through: the tracker is what proves it.
    service
        .set_state(&IssueSetStateInput {
            issue: issue.clone(),
            state: "In Review".to_string(),
        })
        .await
        .unwrap();
    let refused = service
        .react(&IssueReactionInput {
            issue,
            subject_id: None,
            content: IssueReactionContent::Heart,
            reacted: true,
        })
        .await
        .unwrap_err();
    assert_eq!(json!(refused)["_tag"], "IssueOperationError");
    assert_eq!(taken(&calls), ["state In Review"]);
}

fn failure(reason: IssueTrackerErrorReason, detail: &str) -> IssueTrackerError {
    IssueTrackerError {
        tracker: kind("github"),
        operation: "listIssues".to_string(),
        reason,
        detail: detail.to_string(),
        retry_at: None,
        cause: None,
    }
}

#[tokio::test]
async fn deduplicates_and_pages_repositories_despite_partial_failures() {
    let fail_continuation = Mutex::new(true);
    let listed = Calls::default();
    let log = Arc::clone(&listed);
    let tracker = Fake {
        listing: Box::new(move |input| {
            log.lock().unwrap().push(input.target.scope.clone());
            match (input.target.scope.as_str(), input.cursor.as_deref()) {
                // A tracker may fail without a detail; the wire error still needs one.
                ("acme/api", _) => Err(failure(IssueTrackerErrorReason::Failed, " ")),
                ("acme/docs", _) => Ok(page(vec![issue("3", "2026-07-04T00:00:00Z")], None)),
                (_, Some("next")) if std::mem::take(&mut *fail_continuation.lock().unwrap()) => {
                    Err(failure(IssueTrackerErrorReason::Failed, "try again"))
                }
                (_, Some("next")) => Ok(page(vec![issue("4", "2026-07-01T00:00:00Z")], None)),
                _ => Ok(page(
                    vec![plain("1"), issue("2", "2026-07-05T00:00:00Z")],
                    Some("next"),
                )),
            }
        }),
        ..fake("github")
    };
    let service = service(
        vec![
            repo("web", "Acme/Web"),
            repo("web-worktree", "acme/web"),
            repo("api", "acme/api"),
            repo("docs", "acme/docs"),
            on("gitlab", "gitlab", "gitlab.com", "acme/gl"),
            project("plain"),
        ],
        vec![tracker],
    );
    let result = service.list(&open()).await.unwrap();
    assert_eq!(taken(&listed), ["Acme/Web", "acme/api", "acme/docs"]);
    assert_eq!(
        entries(&result),
        [("web", "2"), ("docs", "3"), ("web", "1")]
    );
    assert!(
        result
            .entries
            .iter()
            .filter(|entry| entry.project_id == "web")
            .all(|entry| entry.scope == "Acme/Web")
    );
    assert_eq!(
        json!(result.next_cursors),
        json!({ "github.com acme/web": "next" })
    );
    assert_eq!(
        json!(result.errors),
        json!([{
            "projectId": "api",
            "projectTitle": "api",
            "message": "The issue tracker request failed."
        }])
    );
    assert!(result.viewers.is_empty());
    let summaries: Vec<_> = result
        .trackers
        .iter()
        .map(|t| (t.host.as_str(), t.project_count, t.configured))
        .collect();
    assert_eq!(
        summaries,
        [("github.com", 4, true), ("gitlab.com", 1, false)]
    );
    assert_eq!(result.trackers[1].capabilities, None);

    // Narrowing to one host still names every tracker, so the client can switch between them.
    // Narrowing by involvement reads the account it compares against.
    let narrowed = service
        .list(&IssueListInput {
            host: Some("github.com".to_string()),
            involvement: Some(IssueInvolvement::Assigned),
            ..open()
        })
        .await
        .unwrap();
    assert_eq!(json!(narrowed.viewers), json!({ "github.com": "julius" }));
    assert!(narrowed.entries.iter().all(|e| e.host == "github.com"));
    assert_eq!(narrowed.trackers.len(), 2);

    // A continuation only reads the scopes it names.
    taken(&listed);
    let continuing = IssueListInput {
        cursors: Some(result.next_cursors.clone()),
        ..open()
    };
    let failed = service.list(&continuing).await.unwrap();
    assert_eq!(taken(&listed), ["Acme/Web"]);
    assert_eq!(failed.next_cursors, result.next_cursors);
    assert_eq!(
        json!(failed.errors),
        json!([{ "projectId": "web", "projectTitle": "web", "message": "try again" }])
    );
    let next = service.list(&continuing).await.unwrap();
    assert_eq!(entries(&next), [("web", "4")]);
    assert!(next.next_cursors.is_empty() && next.errors.is_empty());

    // The cursor belongs to the scope, not to the project whose spelling first read it.
    taken(&listed);
    let through = service
        .list(&IssueListInput {
            project_id: Some("web-worktree".to_string()),
            ..continuing
        })
        .await
        .unwrap();
    assert_eq!(taken(&listed), ["acme/web"]);
    assert_eq!(entries(&through), [("web-worktree", "4")]);
}

fn scopes(result: &IssueListResult) -> Vec<&str> {
    result.scopes.iter().map(|s| s.scope.as_str()).collect()
}

#[tokio::test]
async fn reads_bindings_once_per_listing_and_sees_changes_on_the_next_listing() {
    let store = bindings(&[("web", json!({ "tracker": "linear", "scope": "ENG" }))]);
    let service = service_with(
        vec![repo("web", "acme/web"), repo("docs", "acme/docs")],
        vec![fake("github"), linear()],
        Arc::clone(&store),
    );
    let first = service.list(&open()).await.unwrap();
    assert_eq!(scopes(&first), ["ENG", "acme/web", "acme/docs"]);
    assert_eq!(store.reads.load(Ordering::SeqCst), 1);

    store.bound.lock().unwrap()[0].1["scope"] = json!("OPS");
    let next = service.list(&open()).await.unwrap();
    assert_eq!(scopes(&next), ["OPS", "acme/web", "acme/docs"]);
    assert_eq!(store.reads.load(Ordering::SeqCst), 2);

    let missing = service
        .list(&IssueListInput {
            project_id: Some("missing".to_string()),
            ..open()
        })
        .await
        .unwrap();
    assert!(missing.scopes.is_empty());
    assert_eq!(store.reads.load(Ordering::SeqCst), 2);
}

fn account() -> String {
    current_issue_tracker_account().map_or_else(|| "first".to_string(), |account| account.0)
}

fn two_accounts(tracker: Fake) -> IssueService {
    service_with(
        vec![project("work"), project("home")],
        vec![tracker],
        bindings(&[
            ("work", json!({ "tracker": "linear", "scope": "ENG" })),
            (
                "home",
                json!({ "tracker": "linear", "accountId": "second", "scope": "ENG" }),
            ),
        ]),
    )
}

fn workspace_of(account: &str) -> &'static str {
    if account == "first" {
        "acme"
    } else {
        "other-workspace"
    }
}

#[tokio::test]
async fn reads_each_projects_team_as_the_account_it_is_bound_with() {
    let calls = Calls::default();
    let log = Arc::clone(&calls);
    let service = two_accounts(Fake {
        viewer: Box::new(|| format!("viewer-{}", account())),
        listing: Box::new(move |input| {
            let cursor = input.cursor.clone().unwrap_or_default();
            log.lock().unwrap().push(format!("{} {cursor}", account()));
            Ok(page(
                vec![plain("ENG-1")],
                Some(&format!("{}-next", account())),
            ))
        }),
        reading: Box::new(|target| {
            let account = account();
            let mut issue = linear_issue(&target.key, workspace_of(&account));
            issue.summary.title = account;
            Ok(issue)
        }),
        ..linear()
    });

    // The same team key on two accounts is two scopes, each with its own cursor and viewer.
    let listed = service
        .list(&IssueListInput {
            involvement: Some(IssueInvolvement::Assigned),
            ..open()
        })
        .await
        .unwrap();
    assert_eq!(taken(&calls), ["first ", "second "]);
    assert_eq!(
        json!(listed.viewers),
        json!({ "linear.app": "viewer-first", "linear.app second": "viewer-second" })
    );
    assert_eq!(
        json!(listed.next_cursors),
        json!({
            "linear.app eng": "first-next",
            "linear.app second/eng": "second-next"
        })
    );
    let second_only = IssueListInput {
        cursors: Some(IndexMap::from([(
            "linear.app second/eng".to_string(),
            "second-next".to_string(),
        )])),
        ..open()
    };
    service.list(&second_only).await.unwrap();
    assert_eq!(taken(&calls), ["second second-next"]);
    let home = reference("home", "linear", "ENG", "ENG-1");
    assert_eq!(
        service.detail(&home).await.unwrap().issue.summary.title,
        "second"
    );

    // A link resolves through the account whose workspace it names, whichever is preferred.
    let link = "https://linear.app/other-workspace/issue/ENG-1/old-title";
    let found = service.resolve_url(link, Some("work")).await.unwrap();
    assert_eq!(found.project_id, "home");
    assert_eq!(found.issue.unwrap().issue.summary.title, "second");

    // One refused key leaves the group usable, even on a continuation that skips the other.
    let refusing = |refused: &'static [&'static str]| {
        two_accounts(Fake {
            listing: Box::new(move |_| {
                if refused.contains(&account().as_str()) {
                    Err(failure(
                        IssueTrackerErrorReason::Unauthenticated,
                        "unauthenticated",
                    ))
                } else {
                    Ok(page(Vec::new(), None))
                }
            }),
            ..linear()
        })
    };
    let partly = refusing(&["second"]).list(&open()).await.unwrap();
    assert!(partly.trackers[0].configured);
    assert_eq!(partly.errors[0].project_id, "home");
    let continued = refusing(&["second"]).list(&second_only).await.unwrap();
    assert!(continued.trackers[0].configured);
    let none = refusing(&["first", "second"]).list(&open()).await.unwrap();
    assert!(!none.trackers[0].configured);

    // The preferred account missing the key does not hide why the link's own account failed.
    let limited = two_accounts(Fake {
        reading: Box::new(|_| {
            if account() == "first" {
                Err(failure(IssueTrackerErrorReason::NotFound, "not-found"))
            } else {
                Err(IssueTrackerError {
                    retry_at: Some(60.0),
                    ..failure(IssueTrackerErrorReason::RateLimited, "rate-limited")
                })
            }
        }),
        ..linear()
    });
    let refused = limited.resolve_url(link, Some("work")).await.unwrap_err();
    assert_eq!(json!(refused)["reason"], "rate-limited");
    assert_eq!(json!(refused)["retryAt"], 60.0);

    // Two users of one workspace: the account bound to the link's exact team serves it.
    let same_workspace = service_with(
        vec![project("ops"), project("eng")],
        vec![linear()],
        bindings(&[
            ("ops", json!({ "tracker": "linear", "scope": "OPS" })),
            (
                "eng",
                json!({ "tracker": "linear", "accountId": "second", "scope": "ENG" }),
            ),
        ]),
    );
    let found = same_workspace
        .resolve_url("https://linear.app/acme/issue/ENG-1/old-title", Some("ops"))
        .await
        .unwrap();
    assert_eq!((found.project_id.as_str(), found.writable), ("eng", true));
}

#[tokio::test]
async fn resolves_self_hosted_standalone_accounts_by_per_account_base_url() {
    let base_url = || {
        if account() == "home" {
            "https://home.vikunja.example:8443".to_string()
        } else {
            "https://work.vikunja.example".to_string()
        }
    };
    let vikunja = Fake {
        descriptor: Some(descriptor("vikunja", "vikunja.io")),
        base_url: Some(Box::new(base_url)),
        reading: Box::new(move |target| {
            let base = base_url();
            let mut issue = plain(&target.key);
            issue.summary.title = format!("task-{}-at-{}", target.key, authority(&base));
            issue.summary.url = format!("{base}/tasks/{}", target.key);
            Ok(issue)
        }),
        parsing: Box::new(|url, base_url| {
            let base_url = base_url?;
            let key = url.strip_prefix(base_url)?.strip_prefix("/tasks/")?;
            Some(ParsedIssueUrl {
                link: IssueLink {
                    host: authority(base_url),
                    scope: String::new(),
                    scope_alias: None,
                    key: key.to_string(),
                },
                workspace: base_url.to_string(),
            })
        }),
        ..fake("vikunja")
    };
    let service = service_with(
        vec![project("work"), project("home")],
        vec![vikunja],
        bindings(&[
            ("work", json!({ "tracker": "vikunja", "scope": "7" })),
            (
                "home",
                json!({ "tracker": "vikunja", "accountId": "home", "scope": "12" }),
            ),
        ]),
    );
    let listed = service.list(&open()).await.unwrap();
    let named: Vec<String> = listed
        .scopes
        .iter()
        .map(|s| format!("{}:{}:{}", s.project_id, s.host, s.scope))
        .collect();
    assert_eq!(
        named,
        [
            "work:work.vikunja.example:7",
            "home:home.vikunja.example:8443:12"
        ]
    );
    for (url, preferred, project, host, scope, key) in [
        (
            "https://home.vikunja.example:8443/tasks/99",
            "work",
            "home",
            "home.vikunja.example:8443",
            "12",
            "99",
        ),
        (
            "https://work.vikunja.example/tasks/42",
            "home",
            "work",
            "work.vikunja.example",
            "7",
            "42",
        ),
    ] {
        let found = service.resolve_url(url, Some(preferred)).await.unwrap();
        assert_eq!(resolved(&found), (project, host, scope, key, true));
        assert_eq!(
            found.issue.unwrap().issue.summary.title,
            format!("task-{key}-at-{host}")
        );
    }
}

#[tokio::test]
async fn rejects_a_url_from_another_workspace_with_the_same_team_and_issue_key() {
    let service = service_with(
        vec![project("web")],
        vec![linear()],
        bindings(&[("web", json!({ "tracker": "linear", "scope": "ENG" }))]),
    );
    let found = service
        .resolve_url("https://linear.app/acme/issue/ENG-1/old-title", None)
        .await
        .unwrap();
    assert_eq!((found.key.as_str(), found.writable), ("ENG-1", true));
    let refused = service
        .resolve_url(
            "https://linear.app/other-workspace/issue/ENG-1/old-title",
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        IssueError::not_found(
            "resolveUrl",
            "This issue URL does not belong to the connected workspace."
        )
    );
}

/// The two trackers of the mixed listing, both logging what they were asked for.
fn mixed_trackers(listed: &Calls) -> Vec<Fake> {
    [fake("github"), linear()]
        .into_iter()
        .map(|tracker| {
            let log = Arc::clone(listed);
            let name = tracker.kind.0.clone();
            Fake {
                listing: Box::new(move |input| {
                    log.lock().unwrap().push(format!(
                        "{name} {} {}",
                        input.target.host, input.target.scope
                    ));
                    let key = if name == "linear" {
                        format!("{}-1", input.target.scope)
                    } else {
                        "1".to_string()
                    };
                    Ok(page(vec![plain(&key)], None))
                }),
                ..tracker
            }
        })
        .collect()
}

#[tokio::test]
async fn lists_a_bound_projects_standalone_scopes_beside_its_git_host_and_serves_them() {
    let listed = Calls::default();
    let projects = || vec![repo("web", "acme/web"), project("notes")];
    let mut with_api = projects();
    with_api.push(repo("api", "acme/api"));
    let bound = service_with(
        with_api,
        mixed_trackers(&listed),
        bindings(&[(
            "web",
            json!({ "tracker": "linear", "scope": "ENG", "additionalScopes": ["OPS"] }),
        )]),
    );
    let result = bound.list(&open()).await.unwrap();
    assert_eq!(
        taken(&listed),
        [
            "github github.com acme/api",
            "github github.com acme/web",
            "linear linear.app ENG",
            "linear linear.app OPS",
        ]
    );
    let mut rows: Vec<String> = result
        .entries
        .iter()
        .map(|e| format!("{} {} {}", e.tracker, e.scope, e.summary.key))
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            "github acme/api 1",
            "github acme/web 1",
            "linear ENG ENG-1",
            "linear OPS OPS-1"
        ]
    );
    let mut trackers: Vec<_> = result
        .trackers
        .iter()
        .map(|t| (t.tracker.0.as_str(), t.host.as_str(), t.project_count))
        .collect();
    trackers.sort_unstable();
    assert_eq!(
        trackers,
        [("github", "github.com", 2), ("linear", "linear.app", 1)]
    );
    assert!(json!(result.scopes).as_array().unwrap().contains(&json!({
        "projectId": "web", "tracker": "linear", "host": "linear.app", "scope": "ENG"
    })));

    // Narrowed to one project, both of its trackers are still read.
    let selected = bound
        .list(&IssueListInput {
            project_id: Some("web".to_string()),
            ..open()
        })
        .await
        .unwrap();
    assert_eq!(
        taken(&listed),
        [
            "github github.com acme/web",
            "linear linear.app ENG",
            "linear linear.app OPS"
        ]
    );
    let mut rows: Vec<&str> = selected.entries.iter().map(|e| e.scope.as_str()).collect();
    rows.sort_unstable();
    assert_eq!(rows, ["ENG", "OPS", "acme/web"]);
    bound
        .list(&IssueListInput {
            exclude_project_ids: Some(vec!["web".to_string()]),
            ..open()
        })
        .await
        .unwrap();
    assert_eq!(taken(&listed), ["github github.com acme/api"]);

    // A reference picks the project's tracker by kind; both are the project's own, so writable.
    let linear_ref = reference("web", "linear", "ENG", "ENG-1");
    let detail = bound.detail(&linear_ref).await.unwrap();
    assert_eq!(
        (detail.host.as_str(), detail.writable),
        ("linear.app", true)
    );
    for (scope, key, writable) in [("OPS", "OPS-1", true), ("QA", "QA-1", false)] {
        let detail = bound
            .detail(&reference("web", "linear", scope, key))
            .await
            .unwrap();
        assert_eq!(detail.writable, writable, "{scope}");
    }
    let scope = |key: Option<&'static str>, scope: Option<&'static str>| {
        bound.project_scope("web", key, scope)
    };
    assert_eq!(scope(None, None).await.unwrap().scope, "ENG");
    assert_eq!(scope(Some("ops-12"), None).await.unwrap().scope, "OPS");
    let named = scope(None, Some("ACME/Web")).await.unwrap();
    assert_eq!(
        (named.tracker.0.as_str(), named.scope.as_str()),
        ("github", "acme/web")
    );
    let github = bound
        .detail(&reference("web", "github", "acme/web", "1"))
        .await
        .unwrap();
    assert_eq!(
        (github.host.as_str(), github.writable),
        ("github.com", true)
    );
    let found = bound
        .resolve_url(
            "https://linear.app/acme/issue/ENG-1/issue-title",
            Some("web"),
        )
        .await
        .unwrap();
    assert_eq!(
        resolved(&found),
        ("web", "linear.app", "ENG", "ENG-1", true)
    );

    // Unbound, the standalone scope is gone and its references are unsupported.
    taken(&listed);
    let unbound = service(projects(), mixed_trackers(&listed));
    let after = unbound.list(&open()).await.unwrap();
    assert_eq!(taken(&listed), ["github github.com acme/web"]);
    assert_eq!(after.trackers.len(), 1);
    let refused = unbound.detail(&linear_ref).await.unwrap_err();
    assert_eq!(refused, IssueError::unsupported_tracker());

    // A project with no remote at all can still be bound, and then has only the standalone one.
    let standalone_only = service_with(
        projects(),
        mixed_trackers(&listed),
        bindings(&[("notes", json!({ "tracker": "linear", "scope": "OPS" }))]),
    );
    let notes = standalone_only
        .list(&IssueListInput {
            project_id: Some("notes".to_string()),
            ..open()
        })
        .await
        .unwrap();
    assert_eq!(entries(&notes), [("notes", "OPS-1")]);

    // Bindings that cannot be read fail the listing; they are not taken for "none bound".
    let unreadable = service_with(
        projects(),
        mixed_trackers(&listed),
        Arc::new(Bindings {
            unreadable: true,
            ..Bindings::default()
        }),
    );
    let refused = unreadable.list(&open()).await.unwrap_err();
    assert_eq!(json!(refused)["operation"], "listProjects");
}

#[tokio::test]
async fn orders_merged_entries_by_created_at_when_sort_is_created_and_updated_at_otherwise() {
    let sorts = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sorts);
    let tracker = Fake {
        listing: Box::new(move |input| {
            log.lock().unwrap().push(input.sort);
            let (key, created, updated) = if input.target.scope == "acme/web" {
                (
                    "old-created-recent-update",
                    "2026-07-06T01:00:00+02:00",
                    "2026-07-10T00:00:00Z",
                )
            } else {
                (
                    "new-created-older-update",
                    "2026-07-05T23:30:00Z",
                    "2026-07-06T00:00:00Z",
                )
            };
            let mut found = issue(key, updated);
            found.summary.created_at = created.to_string();
            Ok(page(vec![found], None))
        }),
        ..fake("github")
    };
    let service = service(
        vec![repo("web", "acme/web"), repo("api", "acme/api")],
        vec![tracker],
    );
    let keys = |result: &IssueListResult| {
        result
            .entries
            .iter()
            .map(|e| e.summary.key.clone())
            .collect::<Vec<_>>()
    };
    let by_created = service
        .list(&IssueListInput {
            sort: Some(IssueListSort::Created),
            ..open()
        })
        .await
        .unwrap();
    assert_eq!(
        keys(&by_created),
        ["new-created-older-update", "old-created-recent-update"]
    );
    let by_updated = service.list(&open()).await.unwrap();
    assert_eq!(
        keys(&by_updated),
        ["old-created-recent-update", "new-created-older-update"]
    );
    assert_eq!(
        *sorts.lock().unwrap(),
        [
            IssueListSort::Created,
            IssueListSort::Created,
            IssueListSort::Updated,
            IssueListSort::Updated
        ]
    );
}

#[test]
fn a_tracker_failure_keeps_the_name_of_its_cause() {
    let error = to_issue_error(
        "detail",
        IssueTrackerError {
            tracker: kind("forgejo"),
            operation: "getIssue".to_owned(),
            reason: IssueTrackerErrorReason::NotFound,
            detail: "Gone.".to_owned(),
            retry_at: None,
            cause: None,
        },
    );
    let wire = serde_json::to_value(&error).expect("encodes");
    assert_eq!(
        wire["cause"],
        serde_json::json!({
            "name": "IssueTrackerError",
            "message": "forgejo failed in getIssue: Gone.",
        })
    );
}

#[test]
fn a_project_is_listed_whatever_its_stored_identity_lacks() {
    let project = |identity: serde_json::Value| -> IssueProject {
        serde_json::from_value(json!({
            "id": "p", "title": "P", "workspaceRoot": "/p", "repositoryIdentity": identity,
        }))
        .expect("the project is read")
    };
    let locator = json!({
        "source": "git-remote", "remoteName": "origin", "remoteUrl": "https://example.test/o/r.git",
    });
    for identity in [
        json!({ "locator": locator }),
        json!({ "canonicalKey": null, "locator": locator }),
    ] {
        let kept = project(identity)
            .repository_identity
            .expect("the identity is kept");
        assert_eq!(kept.canonical_key, "");
    }
    for unreadable in [
        json!(null),
        json!({ "canonicalKey": "example.test/o/r" }),
        json!("x"),
    ] {
        assert_eq!(project(unreadable).repository_identity, None);
    }
}

#[tokio::test]
async fn label_and_assignee_changes_apply_to_the_trackers_current_set() {
    let writes: Arc<Mutex<Vec<IssueUpdateQuery>>> = Arc::default();
    let captured = Arc::clone(&writes);
    let tracker = Fake {
        reading: Box::new(|target| {
            let mut issue = plain(&target.key);
            issue.summary.labels = serde_json::from_value(json!([
                { "name": "bug", "color": null },
                { "name": "needs-triage", "color": null },
            ]))
            .expect("labels decode");
            issue.summary.assignees = serde_json::from_value(json!([
                { "login": "Sam", "name": null, "avatarUrl": null },
                { "login": "4321", "name": null, "avatarUrl": null },
                { "login": "1234", "name": null, "avatarUrl": null },
                { "login": "Alex", "name": null, "avatarUrl": null },
            ]))
            .expect("assignees decode");
            Ok(issue)
        }),
        updating: Box::new(move |query| {
            captured.lock().unwrap().push(query.clone());
            Ok(())
        }),
        ..fake("github")
    };
    let service = service(vec![repo("web", "acme/web")], vec![tracker]);
    service
        .update(&IssueUpdateInput {
            issue: reference("web", "github", "acme/web", "42"),
            title: None,
            body: None,
            labels: None,
            assignees: None,
            label_changes: Some(IssueLabelChanges {
                add: vec!["area:web".to_owned()],
                remove: vec!["needs-triage".to_owned()],
            }),
            assignee_changes: Some(IssueAssigneeChanges {
                add: vec![IssueAssigneeChange {
                    id: "99".to_owned(),
                    login: "Pat".to_owned(),
                }],
                remove: vec!["4321".to_owned(), "Alex".to_owned()],
            }),
        })
        .await
        .unwrap();
    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 1);
    assert_eq!(
        writes[0].labels,
        Some(vec!["bug".to_owned(), "area:web".to_owned()])
    );
    assert_eq!(
        writes[0].assignees,
        Some(vec!["Sam".to_owned(), "1234".to_owned(), "99".to_owned()])
    );
    assert_eq!(writes[0].held_assignees, Some(2));
}
