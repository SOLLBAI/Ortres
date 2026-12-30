#![allow(dead_code)]

//! Port of `apps/server/src/workflows/WorkflowForge.ts`: issues and pull requests for workflows,
//! through the same services the app's own Issues and Pull requests pages read. A step names a
//! project the way an agent step does, by id or by folder.

mod services;

use std::fmt;
use std::sync::Arc;

use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::run_references::{
    self, PullRequestRef, PullRequestSeen, ReferenceInput, StepReferences, issue_reference,
    note_reference, pull_request_reference,
};
use super::triggers::OpenedTrigger;
use super::workflow_agents::is_project_path;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::issue::issue_service::host_accounts::{
    IssueCommentInput, IssueCreateInput, IssueDetail, IssueRef, IssueScopeInput, IssueSetStateInput,
};
use crate::issue::issue_service::{IssueListEntry, IssueListInput};
use crate::server_issue_tracker::{
    IssueCreateResult, IssueListSort, IssueListState, IssueStateCategory,
};
use crate::source_control::source_control_definitions::source_control_definitions;
use crate::source_control::thread_pull_requests::{
    ThreadPullRequestKeySource, ThreadPullRequests, thread_pull_requests,
};

pub use services::{WorkflowForgeIssues, WorkflowForgeProjects, WorkflowForgePullRequests};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowForgeError {
    pub reason: String,
}

impl fmt::Display for WorkflowForgeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for WorkflowForgeError {}

type Answer<T> = Result<T, WorkflowForgeError>;

/// An issue by its web address, or as a trigger or a listing gave it: a listed issue reads as one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IssueAddress {
    Url {
        project: String,
        url: String,
    },
    Issue {
        #[serde(flatten)]
        issue: IssueRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
}

/// A pull request by its web address, or as a trigger or a listing gave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PullRequestAddress {
    Url {
        project: String,
        url: String,
    },
    PullRequest {
        #[serde(rename = "projectId")]
        project_id: String,
        host: String,
        repository: String,
        number: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StandingState {
    Open,
    Closed,
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StandingChecks {
    Passing,
    Failing,
    Pending,
    /// The host lists no checks for it.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StandingMergeability {
    Mergeable,
    Conflicting,
    Unknown,
}

/// Where a pull request stands, as a wait on it gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestStanding {
    pub state: StandingState,
    pub checks: StandingChecks,
    pub mergeability: StandingMergeability,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestUntil {
    Checks,
    Merged,
    Closed,
}

/// What a wait on a pull request keeps for the engine to look at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PullRequestWatch {
    #[serde(rename = "pullRequest")]
    PullRequest {
        until: PullRequestUntil,
        #[serde(rename = "pullRequest")]
        pull_request: PullRequestAddress,
    },
}

/// Checks take a moment to be listed after a push, so "none" only counts once it has stayed none.
const NO_CHECKS_AFTER_MS: i64 = 2 * 60_000;

/// `standingOf` a `PullRequestDetail`. Required checks decide when the host marks any as required;
/// otherwise all of them do.
pub fn standing_of(detail: &Value) -> serde_json::Result<PullRequestStanding> {
    let checks = detail["checks"].as_array().map(Vec::as_slice);
    let listed: Vec<&Value> = checks
        .unwrap_or_default()
        .iter()
        .filter(|check| check["placeholder"] != true)
        .collect();
    let required = |check: &&Value| check["required"] == true;
    let counted: Vec<&Value> = if listed.iter().any(required) {
        listed.into_iter().filter(required).collect()
    } else {
        listed
    };
    let failing = counted.iter().any(|check| {
        // Nothing moves `action-required` but a person, so a run waiting for it would wait for
        // good.
        ["failure", "cancelled", "action-required"]
            .iter()
            .any(|status| check["status"] == *status)
    });
    let pending = counted.iter().any(|check| check["status"] == "pending");
    Ok(PullRequestStanding {
        state: StandingState::deserialize(&detail["state"])?,
        // Pending first: the wait is for none of them still running, even once one has failed.
        checks: if counted.is_empty() {
            StandingChecks::None
        } else if pending {
            StandingChecks::Pending
        } else if failing {
            StandingChecks::Failing
        } else {
            StandingChecks::Passing
        },
        mergeability: StandingMergeability::deserialize(&detail["mergeability"])?,
        url: String::deserialize(&detail["url"])?,
    })
}

/// Whether a wait `until` this is over, the host having listed no checks for `without_checks_ms`.
pub fn is_settled(
    until: PullRequestUntil,
    standing: &PullRequestStanding,
    without_checks_ms: i64,
) -> bool {
    if standing.state != StandingState::Open {
        return true;
    }
    if until != PullRequestUntil::Checks {
        return false;
    }
    match standing.checks {
        StandingChecks::None => without_checks_ms >= NO_CHECKS_AFTER_MS,
        checks => checks != StandingChecks::Pending,
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct IssueQuery {
    pub project: String,
    /// Defaults to open.
    pub state: Option<IssueListState>,
    /// Label names an issue must carry, every one of them.
    pub labels: Option<Vec<String>>,
    /// Free text the tracker matches itself.
    pub query: Option<String>,
    pub assignee: Option<String>,
    pub sort: Option<IssueListSort>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PullRequestQuery {
    pub project: String,
    /// A `PullRequestListState`. Defaults to open.
    pub state: Option<String>,
    pub query: Option<String>,
    pub limit: Option<u32>,
}

/// `issues.create`'s input.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct IssueCreate {
    pub project: String,
    pub title: String,
    pub body: Option<String>,
    pub labels: Option<Vec<String>>,
    pub assignees: Option<Vec<String>>,
}

/// A pull request as a run's reference, under the key every way of naming it shares.
pub fn pull_request_reference_of(
    hosts: &ThreadPullRequests,
    r#ref: &PullRequestRef,
    seen: Option<&PullRequestSeen>,
) -> ReferenceInput {
    let key = hosts.normalize_thread_pull_request_key(&ThreadPullRequestKeySource {
        host: r#ref.host.clone(),
        repository: r#ref.repository.clone(),
        number: r#ref.number,
        authority: None,
        url: seen.and_then(|seen| seen.url.clone()),
    });
    pull_request_reference(
        &PullRequestRef {
            project_id: r#ref.project_id.clone(),
            host: key.host,
            repository: key.repository,
            number: key.number,
        },
        seen,
    )
}

/// The pull requests linked to a thread from `since_millis` on, as references of its step.
pub fn linked_pull_request_references(
    hosts: &ThreadPullRequests,
    thread: &Value,
    since_millis: Option<i64>,
) -> Vec<ReferenceInput> {
    let text = |value: &Value, key: &str| value[key].as_str().map(str::to_owned);
    let project_id = text(thread, "projectId").unwrap_or_default();
    hosts
        .thread_pull_requests_of(thread)
        .iter()
        .filter(|link| {
            link["source"] != "stack-dismissed"
                && since_millis.is_none_or(|since| {
                    let linked_at = link["linkedAt"].as_str().and_then(date_parse);
                    linked_at.is_some_and(|linked_at| linked_at >= since)
                })
        })
        .map(|link| {
            let snapshot = &link["snapshot"];
            pull_request_reference_of(
                hosts,
                &PullRequestRef {
                    project_id: project_id.clone(),
                    host: text(link, "host").unwrap_or_default(),
                    repository: text(link, "repository").unwrap_or_default(),
                    number: link["number"].as_u64().unwrap_or_default(),
                },
                Some(&PullRequestSeen {
                    title: text(snapshot, "title"),
                    url: text(link, "url"),
                    state: text(snapshot, "state"),
                }),
            )
        })
        .collect()
}

fn failed<E: fmt::Display>(what: &str) -> impl FnOnce(E) -> WorkflowForgeError {
    move |cause| WorkflowForgeError {
        reason: format!("{what}: {cause}"),
    }
}

fn missing(what: &str) -> WorkflowForgeError {
    WorkflowForgeError {
        reason: format!("{what} are not available to workflows on this server."),
    }
}

struct Services {
    issues: Arc<dyn WorkflowForgeIssues>,
    pull_requests: Arc<dyn WorkflowForgePullRequests>,
    projects: Arc<dyn WorkflowForgeProjects>,
    definitions: SourceControlDefinitionRegistry,
    hosts: ThreadPullRequests,
}

/// The forge of a server elsewhere. It answers with what the call touched.
pub trait RemoteForge: Send + Sync {
    fn call(
        &self,
        method: &'static str,
        input: Value,
    ) -> futures::future::BoxFuture<'static, Result<(Value, Vec<ReferenceInput>), String>>;
}

/// `WorkflowForge`. What a step does through it is kept against the step it was given to with
/// [`Self::with_step_references`]; outside a step nothing is kept.
#[derive(Clone)]
pub struct WorkflowForge {
    services: Option<Arc<Services>>,
    remote: Option<Arc<dyn RemoteForge>>,
    step_references: Option<StepReferences>,
}

/// For an engine with no trackers behind it: every call says so.
pub fn unavailable() -> WorkflowForge {
    WorkflowForge {
        services: None,
        remote: None,
        step_references: None,
    }
}

/// Serves only what the engine asks by itself: a step's own code runs beside `remote`.
pub fn remote(remote: Arc<dyn RemoteForge>) -> WorkflowForge {
    WorkflowForge {
        services: None,
        remote: Some(remote),
        step_references: None,
    }
}

/// `layer`. Fails when the built-in hosts cannot be defined, which TypeScript does at import.
pub fn layer(
    issues: Arc<dyn WorkflowForgeIssues>,
    pull_requests: Arc<dyn WorkflowForgePullRequests>,
    projects: Arc<dyn WorkflowForgeProjects>,
) -> Result<WorkflowForge, String> {
    Ok(WorkflowForge {
        services: Some(Arc::new(Services {
            issues,
            pull_requests,
            projects,
            definitions: source_control_definitions()?,
            hosts: thread_pull_requests()?,
        })),
        remote: None,
        step_references: None,
    })
}

impl Services {
    async fn project_id_of(&self, project: &str) -> Answer<String> {
        if !is_project_path(project) {
            if js_trim(project).is_empty() {
                return Err(WorkflowForgeError {
                    reason: "Schema validation failed: Unknown error".to_owned(),
                });
            }
            return Ok(project.to_owned());
        }
        let found = self
            .projects
            .get_by_workspace_root(project)
            .await
            .map_err(failed("Could not read the project"))?;
        found.ok_or_else(|| WorkflowForgeError {
            reason: format!("No project is registered at {project}."),
        })
    }

    async fn issue_ref(&self, issue: &IssueAddress) -> Answer<IssueRef> {
        let (project, url) = match issue {
            IssueAddress::Issue { issue, .. } => return Ok(issue.clone()),
            IssueAddress::Url { project, url } => (project, url),
        };
        let project_id = self.project_id_of(project).await?;
        let resolved = self
            .issues
            .resolve_url(url, &project_id)
            .await
            .map_err(failed(&format!("Could not find the issue at {url}")))?;
        Ok(IssueRef {
            project_id: resolved.project_id,
            tracker: resolved.tracker,
            host: Some(resolved.host),
            scope: resolved.scope,
            key: resolved.key,
        })
    }

    async fn pull_request_ref(&self, pull_request: &PullRequestAddress) -> Answer<PullRequestRef> {
        let (project, url) = match pull_request {
            PullRequestAddress::PullRequest {
                project_id,
                host,
                repository,
                number,
                ..
            } => {
                return Ok(PullRequestRef {
                    project_id: project_id.clone(),
                    host: host.clone(),
                    repository: repository.clone(),
                    number: *number,
                });
            }
            PullRequestAddress::Url { project, url } => (project, url),
        };
        let Some(parsed) = self.definitions.parse_change_request_url(url) else {
            return Err(WorkflowForgeError {
                reason: format!("{url} is not a pull request address."),
            });
        };
        let key = self
            .hosts
            .normalize_thread_pull_request_key(&ThreadPullRequestKeySource {
                host: parsed.link.host,
                repository: parsed.link.repository,
                number: parsed.link.number,
                authority: parsed.link.authority,
                url: None,
            });
        Ok(PullRequestRef {
            project_id: self.project_id_of(project).await?,
            host: key.host,
            repository: key.repository,
            number: key.number,
        })
    }
}

/// What an issue is called: an address that is a whole listing row already says.
fn seen_of_issue(address: &IssueAddress) -> (Option<&String>, Option<&String>) {
    match address {
        IssueAddress::Url { url, .. } => (None, Some(url)),
        IssueAddress::Issue { title, url, .. } => (title.as_ref(), url.as_ref()),
    }
}

fn seen_of_pull_request(address: &PullRequestAddress) -> PullRequestSeen {
    let (title, url) = match address {
        PullRequestAddress::Url { url, .. } => (None, Some(url.clone())),
        PullRequestAddress::PullRequest { title, url, .. } => (title.clone(), url.clone()),
    };
    PullRequestSeen {
        title,
        url,
        state: None,
    }
}

fn reference_of(r#ref: &IssueRef) -> run_references::IssueRef {
    run_references::IssueRef {
        project_id: r#ref.project_id.clone(),
        tracker: r#ref.tracker.0.clone(),
        host: r#ref.host.clone(),
        scope: r#ref.scope.clone(),
        key: r#ref.key.clone(),
    }
}

/// The input of a pull request call: the reference and what else the call takes.
fn pull_request_input(r#ref: &PullRequestRef, more: Value) -> Value {
    let mut input = Map::new();
    input.insert("projectId".to_owned(), json!(r#ref.project_id));
    input.insert("host".to_owned(), json!(r#ref.host));
    input.insert("repository".to_owned(), json!(r#ref.repository));
    input.insert("number".to_owned(), json!(r#ref.number));
    if let Value::Object(more) = more {
        input.extend(more);
    }
    Value::Object(input)
}

impl WorkflowForge {
    /// This forge for the code of one step, which keeps what the step touches.
    #[must_use]
    pub fn with_step_references(&self, references: StepReferences) -> Self {
        Self {
            services: self.services.clone(),
            remote: self.remote.clone(),
            step_references: Some(references),
        }
    }

    fn for_issues(&self) -> Answer<&Services> {
        self.services.as_deref().ok_or_else(|| missing("Issues"))
    }

    fn for_pull_requests(&self) -> Answer<&Services> {
        self.services
            .as_deref()
            .ok_or_else(|| missing("Pull requests"))
    }

    async fn note(&self, reference: ReferenceInput) {
        note_reference(self.step_references.as_ref(), reference).await;
    }

    async fn issue_touched(&self, r#ref: &IssueRef, address: &IssueAddress) {
        let mut reference = issue_reference(&reference_of(r#ref), None);
        let (title, url) = seen_of_issue(address);
        if let Some(title) = title {
            reference.title.clone_from(title);
        }
        if url.is_some() {
            reference.url = url.cloned();
        }
        self.note(reference).await;
    }

    async fn pull_request_touched(
        &self,
        services: &Services,
        r#ref: &PullRequestRef,
        seen: &PullRequestSeen,
    ) {
        let reference = pull_request_reference_of(&services.hosts, r#ref, Some(seen));
        self.note(reference).await;
    }

    /// What was opened in a project, open or closed since, for a trigger's look.
    pub async fn opened(&self, trigger: &OpenedTrigger, limit: u32) -> Answer<Vec<Value>> {
        let issues = trigger.kind == "issues";
        if let Some(remote) = &self.remote {
            let mut input = json!({ "project": trigger.project, "state": "all", "limit": limit });
            if let Some(query) = &trigger.query {
                input["query"] = json!(query);
            }
            if issues {
                input["sort"] = json!("created");
                if let Some(labels) = &trigger.labels {
                    input["labels"] = json!(labels);
                }
            }
            let method = if issues {
                "issuesList"
            } else {
                "pullRequestsList"
            };
            let listed = remote.call(method, input).await;
            let (listed, _) = listed.map_err(|reason| WorkflowForgeError { reason })?;
            return Ok(listed.as_array().cloned().unwrap_or_default());
        }
        if !issues {
            let query = PullRequestQuery {
                project: trigger.project.clone(),
                state: Some("all".to_owned()),
                limit: Some(limit),
                query: trigger.query.clone(),
            };
            return self.pull_requests_list(&query).await;
        }
        let query = IssueQuery {
            project: trigger.project.clone(),
            // Closed ones too: an item can open and close between two looks.
            state: Some(IssueListState::All),
            sort: Some(IssueListSort::Created),
            limit: Some(limit),
            labels: trigger.labels.clone(),
            query: trigger.query.clone(),
            assignee: None,
        };
        let listed = self.issues_list(&query).await?;
        let listed: Result<Vec<Value>, _> = listed.iter().map(serde_json::to_value).collect();
        listed.map_err(|error| WorkflowForgeError {
            reason: error.to_string(),
        })
    }

    /// `issues.list`.
    pub async fn issues_list(&self, query: &IssueQuery) -> Answer<Vec<IssueListEntry>> {
        let services = self.for_issues()?;
        let input = IssueListInput {
            project_id: Some(services.project_id_of(&query.project).await?),
            state: Some(query.state.unwrap_or(IssueListState::Open)),
            labels: query.labels.clone(),
            query: query.query.clone(),
            assignee: query.assignee.clone(),
            sort: query.sort,
            limit: query.limit,
            ..IssueListInput::default()
        };
        let result = services
            .issues
            .list(&input)
            .await
            .map_err(failed("Could not list issues"))?;
        // A listing answers with what it could read. One that read nothing is a failure.
        match result.errors.first() {
            Some(problem) if result.entries.is_empty() => {
                Err(failed("Could not list issues")(&problem.message))
            }
            _ => Ok(result.entries),
        }
    }

    /// `issues.read`.
    pub async fn issues_read(&self, issue: &IssueAddress) -> Answer<IssueDetail> {
        let services = self.for_issues()?;
        let r#ref = services.issue_ref(issue).await?;
        let detail = services
            .issues
            .detail(&r#ref)
            .await
            .map_err(failed("Could not read the issue"))?;
        let summary = &detail.issue.summary;
        let category = match summary.state.category {
            IssueStateCategory::Open => "open",
            IssueStateCategory::Closed => "closed",
        };
        let seen = run_references::IssueSeen {
            title: summary.title.clone(),
            url: summary.url.clone(),
            state: run_references::IssueState {
                category: category.to_owned(),
            },
        };
        self.note(issue_reference(&reference_of(&r#ref), Some(&seen)))
            .await;
        Ok(detail)
    }

    /// `issues.comment`.
    pub async fn issues_comment(&self, issue: &IssueAddress, body: &str) -> Answer<()> {
        let services = self.for_issues()?;
        let r#ref = services.issue_ref(issue).await?;
        let input = IssueCommentInput {
            issue: r#ref.clone(),
            body: body.to_owned(),
        };
        services
            .issues
            .comment(&input)
            .await
            .map_err(failed("Could not comment on the issue"))?;
        self.issue_touched(&r#ref, issue).await;
        Ok(())
    }

    /// `issues.setState`.
    pub async fn issues_set_state(&self, issue: &IssueAddress, state: &str) -> Answer<()> {
        let services = self.for_issues()?;
        let r#ref = services.issue_ref(issue).await?;
        let input = IssueSetStateInput {
            issue: r#ref.clone(),
            state: state.to_owned(),
        };
        services
            .issues
            .set_state(&input)
            .await
            .map_err(failed("Could not change the issue's state"))?;
        self.issue_touched(&r#ref, issue).await;
        Ok(())
    }

    /// `issues.create`.
    pub async fn issues_create(&self, input: &IssueCreate) -> Answer<IssueCreateResult> {
        let services = self.for_issues()?;
        let project_id = services.project_id_of(&input.project).await?;
        let scope = services
            .issues
            .project_scope(&project_id)
            .await
            .map_err(failed("Could not find the project's issue tracker"))?;
        let create = IssueCreateInput {
            scope: IssueScopeInput {
                project_id: scope.project_id.clone(),
                tracker: scope.tracker.clone(),
                host: Some(scope.host.clone()),
                scope: scope.scope.clone(),
            },
            title: input.title.clone(),
            body: input.body.clone().unwrap_or_default(),
            labels: input.labels.clone().unwrap_or_default(),
            assignees: input.assignees.clone().unwrap_or_default(),
        };
        let created = services
            .issues
            .create(&create)
            .await
            .map_err(failed("Could not file the issue"))?;
        let filed = run_references::IssueRef {
            project_id: scope.project_id,
            tracker: scope.tracker.0,
            host: Some(scope.host),
            scope: scope.scope,
            key: created.key.clone(),
        };
        self.note(ReferenceInput {
            title: input.title.clone(),
            url: Some(created.url.clone()),
            state: Some("open".to_owned()),
            ..issue_reference(&filed, None)
        })
        .await;
        Ok(created)
    }

    /// `pullRequests.list`. Its rows are `PullRequestListEntry`s.
    pub async fn pull_requests_list(&self, query: &PullRequestQuery) -> Answer<Vec<Value>> {
        let services = self.for_pull_requests()?;
        let mut input = Map::new();
        let project_id = services.project_id_of(&query.project).await?;
        input.insert("projectId".to_owned(), json!(project_id));
        let state = query.state.as_deref().unwrap_or("open");
        input.insert("state".to_owned(), json!(state));
        if let Some(text) = &query.query {
            input.insert("query".to_owned(), json!(text));
        }
        if let Some(limit) = query.limit {
            input.insert("limit".to_owned(), json!(limit));
        }
        let mut result = services
            .pull_requests
            .list(&Value::Object(input))
            .await
            .map_err(failed("Could not list pull requests"))?;
        let entries = match result["entries"].take() {
            Value::Array(entries) => entries,
            _ => Vec::new(),
        };
        match result["errors"].get(0) {
            Some(problem) if entries.is_empty() => Err(failed("Could not list pull requests")(
                problem["message"].as_str().unwrap_or_default(),
            )),
            _ => Ok(entries),
        }
    }

    /// `pullRequests.read`: a `PullRequestDetail`.
    pub async fn pull_requests_read(&self, pull_request: &PullRequestAddress) -> Answer<Value> {
        if let Some(remote) = &self.remote {
            let read = remote.call("pullRequestsRead", json!(pull_request)).await;
            let (detail, touched) = read.map_err(|reason| WorkflowForgeError { reason })?;
            for reference in touched {
                self.note(reference).await;
            }
            return Ok(detail);
        }
        let services = self.for_pull_requests()?;
        let r#ref = services.pull_request_ref(pull_request).await?;
        // Fresh, not a held copy: checks that passed before a push must not end a wait after it.
        let input = pull_request_input(&r#ref, json!({ "allowStale": false }));
        let detail = services
            .pull_requests
            .detail(&input)
            .await
            .map_err(failed("Could not read the pull request"))?;
        let text = |key: &str| detail[key].as_str().map(str::to_owned);
        let seen = PullRequestSeen {
            title: text("title"),
            url: text("url"),
            state: text("state"),
        };
        self.pull_request_touched(services, &r#ref, &seen).await;
        Ok(detail)
    }

    /// `pullRequests.comment`.
    pub async fn pull_requests_comment(
        &self,
        pull_request: &PullRequestAddress,
        body: &str,
    ) -> Answer<()> {
        let services = self.for_pull_requests()?;
        let r#ref = services.pull_request_ref(pull_request).await?;
        let input = pull_request_input(&r#ref, json!({ "body": body }));
        services
            .pull_requests
            .comment(&input)
            .await
            .map_err(failed("Could not comment on the pull request"))?;
        let seen = seen_of_pull_request(pull_request);
        self.pull_request_touched(services, &r#ref, &seen).await;
        Ok(())
    }

    /// `pullRequests.act`: `action` is a `PullRequestAction` and `merge_method` a
    /// `PullRequestMergeMethod`.
    pub async fn pull_requests_act(
        &self,
        pull_request: &PullRequestAddress,
        action: &str,
        merge_method: Option<&str>,
    ) -> Answer<()> {
        let services = self.for_pull_requests()?;
        let r#ref = services.pull_request_ref(pull_request).await?;
        let mut input = pull_request_input(&r#ref, json!({ "action": action }));
        if let Some(merge_method) = merge_method {
            input["mergeMethod"] = json!(merge_method);
        }
        services
            .pull_requests
            .run_action(&input)
            .await
            .map_err(failed(&format!("Could not {action} the pull request")))?;
        let seen = seen_of_pull_request(pull_request);
        self.pull_request_touched(services, &r#ref, &seen).await;
        Ok(())
    }
}
