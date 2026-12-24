//! Port of `packages/source-control-github/src/server/GitHubIssueTracker.ts`, lines 1-464.
//!
//! The writes that follow `comment` (and the `IssueTrackerApi` implementation, which needs them)
//! belong to the second part of the TypeScript file.
#![allow(dead_code)]
#![allow(clippy::result_large_err)]

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use ortres_shared::js_text::{is_js_space, js_trim};
use regex::Regex;
use reqwest::Method;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::forge::source_control_github::server_git_hub_app_sign_in::present;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
    GitHubGraphQlClient, GitHubGraphQlError, GitHubGraphQlTarget, GraphQlRequest,
};
use crate::forge::source_control_github::server_git_hub_issue_json::to_issue_detail::{
    CandidateConnection, IssueCommentsResult, IssueDetailResult, IssueSearchResult, ViewerUser,
    decode_created_issue_json, to_issue_comments, to_issue_detail, to_issue_search,
};
use crate::forge::source_control_github::server_git_hub_issue_json::{
    Actor, IssueStatusRead, Label, Nodes, Reference,
};
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::forge::source_control_github::server_git_hub_rest::{GitHubRest, GitHubRestInput};
use crate::server_issue_tracker::{
    IssueActor, IssueCapabilities, IssueCommentQuery, IssueCommentsPage, IssueCommentsQuery,
    IssueCreateQuery, IssueCreateResult, IssueInvolvementFilter, IssueLabel, IssueListQuery,
    IssueListSort, IssueListState, IssueTarget, IssueTrackerError, IssueTrackerErrorReason,
    IssueTrackerKind, TrackerIssueDetail, TrackerIssueLink, TrackerIssuePage,
};

pub mod issues_graphql;
#[cfg(test)]
mod tests;

use issues_graphql::Document;

const KIND: &str = "github";

pub const CAPABILITIES: IssueCapabilities = IssueCapabilities {
    create: true,
    edit: true,
    comment: true,
    labels: true,
    assignees: true,
    reactions: true,
    templates: true,
    linked_pull_requests: true,
    events: true,
    search: true,
};

/// Issue statuses are a github.com preview; Enterprise Server rejects a query that names them.
fn asks_statuses(host: &str) -> bool {
    host.to_lowercase() == "github.com"
}

static STATUS_FIELDS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i-u)planningStatus|viewerCanSetStatus|\bstatus\b").ok());

/// GitHub refused the status fields themselves, as it may for an account the preview skips.
pub(super) fn statuses_refused(error: &GitHubGraphQlError) -> bool {
    let GitHubGraphQlError::Api(GitHubApiError::Response(error)) = error else {
        return false;
    };
    error.github_errors.iter().flatten().any(|message| {
        STATUS_FIELDS
            .as_ref()
            .is_some_and(|fields| fields.is_match(message))
    })
}

static REPOSITORY: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9_.-]+$").ok());

/// Quoted, so no character in it can start a qualifier of its own.
fn quoted_term(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn search_terms(query: &str) -> impl Iterator<Item = String> + '_ {
    query
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .map(quoted_term)
}

/// `INVOLVEMENT_QUALIFIER`, with the viewer it compares against.
fn involvement_qualifier(involvement: &IssueInvolvementFilter) -> Option<(&'static str, &str)> {
    match involvement {
        IssueInvolvementFilter::All => None,
        IssueInvolvementFilter::Assigned { viewer } => Some(("assignee", viewer)),
        IssueInvolvementFilter::Authored { viewer } => Some(("author", viewer)),
        IssueInvolvementFilter::Mentioned { viewer } => Some(("mentions", viewer)),
    }
}

fn search_query(input: &IssueListQuery) -> String {
    let mut terms = vec![
        "is:issue".to_string(),
        format!("repo:{}", js_trim(&input.target.scope)),
    ];
    match input.state {
        IssueListState::All => {}
        IssueListState::Open => terms.push("is:open".to_string()),
        IssueListState::Closed => terms.push("is:closed".to_string()),
    }
    if let Some((qualifier, viewer)) = involvement_qualifier(&input.involvement) {
        terms.push(format!("{qualifier}:{viewer}"));
    }
    let labels = input.labels.iter().flatten();
    terms.extend(labels.map(|label| format!("label:{}", quoted_term(label))));
    if let Some(assignee) = &input.assignee {
        terms.push(format!("assignee:{}", quoted_term(assignee)));
    }
    let sort = match input.sort {
        IssueListSort::Updated => "updated",
        IssueListSort::Created => "created",
    };
    terms.push(format!("sort:{sort}-desc"));
    terms.extend(search_terms(input.query.as_deref().unwrap_or_default()));
    terms.join(" ")
}

fn reason_for(error: &GitHubGraphQlError) -> IssueTrackerErrorReason {
    match error.tag() {
        "GitHubCliMissingError" => IssueTrackerErrorReason::MissingTool,
        "GitHubNotSignedInError" | "GitHubHostDisabledError" | "GitHubApiAuthenticationError" => {
            IssueTrackerErrorReason::Unauthenticated
        }
        "GitHubApiRateLimitError" | "SourceControlRateLimitPausedError" => {
            IssueTrackerErrorReason::RateLimited
        }
        "GitHubApiNotFoundError" => IssueTrackerErrorReason::NotFound,
        _ => IssueTrackerErrorReason::Failed,
    }
}

/// `FAILURE_DETAIL`.
fn failure_detail(reason: IssueTrackerErrorReason) -> &'static str {
    match reason {
        IssueTrackerErrorReason::MissingTool => "GitHub CLI is not installed.",
        IssueTrackerErrorReason::Unauthenticated => {
            "GitHub authentication is unavailable. Sign in and retry."
        }
        IssueTrackerErrorReason::RateLimited => "GitHub API rate limit exceeded.",
        IssueTrackerErrorReason::NotFound => "GitHub could not find the requested issue.",
        IssueTrackerErrorReason::Failed => "The GitHub issue request failed.",
    }
}

pub(super) fn fail(operation: &str, error: impl Into<GitHubGraphQlError>) -> IssueTrackerError {
    let error = error.into();
    let reason = reason_for(&error);
    let retry_at = match &error {
        GitHubGraphQlError::Api(GitHubApiError::RateLimit(error)) => error.retry_at,
        GitHubGraphQlError::Api(GitHubApiError::RateLimitPaused(error)) => Some(error.retry_at),
        _ => None,
    };
    IssueTrackerError {
        reason,
        retry_at: retry_at.map(|at| at as f64),
        cause: Some(error.message()),
        ..invalid(
            operation,
            &match &error {
                GitHubGraphQlError::Client(_) => {
                    format!("GitHub returned an unreadable {operation} response.")
                }
                GitHubGraphQlError::Api(_) => failure_detail(reason).to_string(),
            },
        )
    }
}

pub(super) fn invalid(operation: &str, detail: &str) -> IssueTrackerError {
    IssueTrackerError {
        tracker: IssueTrackerKind(KIND.to_string()),
        operation: operation.to_string(),
        reason: IssueTrackerErrorReason::Failed,
        detail: detail.to_string(),
        retry_at: None,
        cause: None,
    }
}

pub(super) fn not_found(operation: &str) -> IssueTrackerError {
    IssueTrackerError {
        reason: IssueTrackerErrorReason::NotFound,
        ..invalid(operation, "GitHub could not find the requested issue.")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RepositoryName {
    pub(super) owner: String,
    pub(super) name: String,
}

pub(super) fn repository(
    scope: &str,
    operation: &str,
) -> Result<RepositoryName, IssueTrackerError> {
    REPOSITORY
        .as_ref()
        .filter(|regex| regex.is_match(scope) && !scope.ends_with("/.") && !scope.ends_with("/.."))
        .and_then(|_| scope.split_once('/'))
        .map(|(owner, name)| RepositoryName {
            owner: owner.to_string(),
            name: name.to_string(),
        })
        .ok_or_else(|| {
            invalid(
                operation,
                "A repository was named that GitHub cannot address.",
            )
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IssueAddress {
    pub(super) owner: String,
    pub(super) name: String,
    pub(super) number: u32,
    pub(super) path: String,
}

impl IssueAddress {
    pub(super) fn variables(&self) -> Value {
        json!({ "owner": self.owner, "name": self.name, "number": self.number })
    }
}

pub(super) fn issue(
    scope: &str,
    key: &str,
    operation: &str,
) -> Result<IssueAddress, IssueTrackerError> {
    let RepositoryName { owner, name } = repository(scope, operation)?;
    let number = Some(key)
        .filter(|key| !key.starts_with('0') && key.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|key| key.parse::<u32>().ok())
        .filter(|number| *number <= 2_147_483_647)
        .ok_or_else(|| not_found(operation))?;
    Ok(IssueAddress {
        path: format!("repos/{owner}/{name}/issues/{number}"),
        owner,
        name,
        number,
    })
}

/// As sets: GitHub applies a name asked for twice once.
pub(super) fn same_names(wanted: &[String], applied: &[String]) -> bool {
    let wanted: HashSet<String> = wanted
        .iter()
        .map(|name| js_trim(name).to_lowercase())
        .collect();
    wanted == applied.iter().cloned().collect()
}

/// `IssueNodeId`'s issue.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueNode {
    id: String,
    state: String,
    state_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VerifiedIssue {
    pub(super) target: IssueAddress,
    pub(super) id: String,
    pub(super) state: String,
    pub(super) state_reason: Option<String>,
}

#[derive(Deserialize)]
struct RepositoryIssue<T> {
    issue: Option<T>,
}

/// The answer to a query whose only root field is `repository`.
#[derive(Deserialize)]
pub(super) struct RepositoryResult<T> {
    pub(super) repository: Option<T>,
}

impl<T> RepositoryResult<RepositoryIssue<T>> {
    fn issue(self) -> Option<T> {
        self.repository.and_then(|repository| repository.issue)
    }
}

#[derive(Deserialize)]
struct IssueLinkMetadata {
    number: u32,
    title: String,
    url: String,
}

#[derive(Deserialize)]
struct IssueViewer {
    viewer: ViewerUser,
}

/// The connections `getIssue` reads to their end.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueConnections {
    labels: Option<CandidateConnection<Label>>,
    assignees: CandidateConnection<Actor>,
    closed_by_pull_requests_references: Option<CandidateConnection<Reference>>,
}

/// `IssueDetail.Result`, with the page positions `toIssueDetail` has no use for.
struct IssueDetailRead {
    result: IssueDetailResult,
    connections: Option<IssueConnections>,
}

impl<'de> Deserialize<'de> for IssueDetailRead {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let read: RepositoryResult<RepositoryIssue<IssueConnections>> =
            Deserialize::deserialize(&value).map_err(D::Error::custom)?;
        Ok(Self {
            connections: read.issue(),
            result: serde_json::from_value(value).map_err(D::Error::custom)?,
        })
    }
}

/// `IssueCollections`' issue: `@include` leaves out what was not asked for.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueCollections {
    labels: Option<CandidateConnection<Label>>,
    #[serde(default, deserialize_with = "present")]
    assignees: Option<CandidateConnection<Actor>>,
    closed_by_pull_requests_references: Option<CandidateConnection<Reference>>,
}

fn nodes_of<T>(connection: &mut CandidateConnection<T>) -> impl Iterator<Item = T> + use<T> {
    connection
        .nodes
        .take()
        .unwrap_or_default()
        .into_iter()
        .flatten()
}

/// Where a connection carries on: nowhere, or past a cursor GitHub must have named.
fn next_cursor<T>(connection: Option<&CandidateConnection<T>>) -> Result<Option<String>, ()> {
    match connection.map(|connection| &connection.page_info) {
        Some(page) if page.has_next_page => page.end_cursor.clone().map(Some).ok_or(()),
        _ => Ok(None),
    }
}

/// The tracker that `make` builds.
pub struct GitHubIssueTracker {
    pub(super) api: Arc<GitHubRest>,
    client: Arc<GitHubGraphQlClient>,
}

impl GitHubIssueTracker {
    /// `make`.
    pub fn make(api: Arc<GitHubRest>, client: Arc<GitHubGraphQlClient>) -> Self {
        Self { api, client }
    }

    pub(super) async fn call<A: DeserializeOwned>(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        operation: &str,
        document: &Document,
        variables: Value,
    ) -> Result<A, GitHubGraphQlError> {
        let target = GitHubGraphQlTarget {
            host: host.to_string(),
            operation: operation.to_string(),
            ..GitHubGraphQlTarget::default()
        };
        let request = GraphQlRequest {
            query: document.query.to_string(),
            operation_name: document.name.to_string(),
            variables,
        };
        self.client.call(context, &target, &request).await
    }

    pub(super) async fn graphql<A: DeserializeOwned>(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        operation: &str,
        document: &Document,
        variables: Value,
    ) -> Result<A, IssueTrackerError> {
        self.call(context, host, operation, document, variables)
            .await
            .map_err(|error| fail(operation, error))
    }

    pub(super) async fn verified_issue(
        &self,
        context: &GitHubRequestContext,
        input: &IssueTarget,
        operation: &str,
    ) -> Result<VerifiedIssue, IssueTrackerError> {
        let target = issue(&input.scope, &input.key, operation)?;
        // REST issue endpoints also accept pull requests; resolve an Issue before writing.
        let result: RepositoryResult<RepositoryIssue<IssueNode>> = self
            .graphql(
                context,
                &input.host,
                operation,
                &issues_graphql::ISSUE_NODE_ID,
                target.variables(),
            )
            .await?;
        let found = result.issue().ok_or_else(|| not_found(operation))?;
        Ok(VerifiedIssue {
            target,
            id: found.id,
            state: found.state,
            state_reason: found.state_reason,
        })
    }

    /// The repository's statuses and the issue's, or `None` on a host without them.
    pub(super) async fn issue_statuses(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        target: &IssueAddress,
        operation: &str,
    ) -> Result<Option<IssueStatusRead>, IssueTrackerError> {
        if !asks_statuses(host) {
            return Ok(None);
        }
        let result: Result<RepositoryResult<IssueStatusRead>, _> = self
            .call(
                context,
                host,
                operation,
                &issues_graphql::ISSUE_STATUSES,
                target.variables(),
            )
            .await;
        match result {
            Ok(result) => Ok(result.repository),
            Err(error) if statuses_refused(&error) => Ok(None),
            Err(error) => Err(fail(operation, error)),
        }
    }

    pub async fn get_viewer(
        &self,
        context: &GitHubRequestContext,
        host: &str,
    ) -> Result<String, IssueTrackerError> {
        let IssueViewer { viewer } = self
            .graphql(
                context,
                host,
                "getViewer",
                &issues_graphql::ISSUE_VIEWER,
                json!({}),
            )
            .await?;
        Ok(viewer.login)
    }

    pub async fn list_issues(
        &self,
        context: &GitHubRequestContext,
        input: &IssueListQuery,
    ) -> Result<TrackerIssuePage, IssueTrackerError> {
        repository(&input.target.scope, "listIssues")?;
        let host = &input.target.host;
        let mut variables = json!({ "q": search_query(input), "rows": input.limit.clamp(1, 100) });
        if let Some(cursor) = &input.cursor {
            variables["cursor"] = json!(cursor);
        }
        let search = |document: &'static Document| {
            self.call::<IssueSearchResult>(context, host, "listIssues", document, variables.clone())
        };
        let mut result = if asks_statuses(host) {
            search(&issues_graphql::ISSUE_SEARCH_WITH_STATUS).await
        } else {
            search(&issues_graphql::ISSUE_SEARCH).await
        };
        if asks_statuses(host) && result.as_ref().is_err_and(statuses_refused) {
            result = search(&issues_graphql::ISSUE_SEARCH).await;
        }
        let page = to_issue_search(&result.map_err(|error| fail("listIssues", error))?);
        Ok(TrackerIssuePage {
            items: page.items,
            next_cursor: page.next_cursor,
        })
    }

    pub async fn get_issue(
        &self,
        context: &GitHubRequestContext,
        input: &IssueTarget,
    ) -> Result<TrackerIssueDetail, IssueTrackerError> {
        const OPERATION: &str = "getIssue";
        let target = issue(&input.scope, &input.key, OPERATION)?;
        let (read, status_read) = tokio::try_join!(
            self.graphql::<IssueDetailRead>(
                context,
                &input.host,
                OPERATION,
                &issues_graphql::ISSUE_DETAIL,
                target.variables(),
            ),
            self.issue_statuses(context, &input.host, &target, OPERATION),
        )?;
        let IssueDetailRead {
            mut result,
            connections: Some(connections),
        } = read
        else {
            return Err(not_found(OPERATION));
        };
        // Editing replaces labels and assignees, and a closing reference can sit past the first
        // page. Finish their pages before handing the issue to a client.
        let IssueConnections {
            mut labels,
            assignees,
            closed_by_pull_requests_references: mut closing,
        } = connections;
        let mut assignees = Some(assignees);
        let mut seen = HashSet::new();
        let mut more_labels = Vec::new();
        let mut more_assignees = Vec::new();
        let has_closing = closing.is_some();
        let mut all_closing: Vec<Option<Reference>> = closing
            .as_mut()
            .map(|closing| nodes_of(closing).map(Some).collect())
            .unwrap_or_default();
        loop {
            let cursors = next_cursor(labels.as_ref())
                .and_then(|labels| Ok((labels, next_cursor(assignees.as_ref())?)))
                .and_then(|(labels, assignees)| {
                    Ok((labels, assignees, next_cursor(closing.as_ref())?))
                });
            if matches!(cursors, Ok((None, None, None))) {
                break;
            }
            let incomplete = || {
                invalid(
                    OPERATION,
                    "GitHub did not return complete issue labels, assignees or linked pull requests.",
                )
            };
            let cursors = cursors.map_err(|()| incomplete())?;
            if !seen.insert(cursors.clone()) {
                return Err(incomplete());
            }
            let (labels_cursor, assignees_cursor, closing_cursor) = cursors;
            let mut variables = target.variables();
            variables["labelsCursor"] = json!(labels_cursor);
            variables["assigneesCursor"] = json!(assignees_cursor);
            variables["closingPullRequestsCursor"] = json!(closing_cursor);
            variables["withLabels"] = json!(labels_cursor.is_some());
            variables["withAssignees"] = json!(assignees_cursor.is_some());
            variables["withClosingPullRequests"] = json!(closing_cursor.is_some());
            let page: RepositoryResult<RepositoryIssue<IssueCollections>> = self
                .graphql(
                    context,
                    &input.host,
                    OPERATION,
                    &issues_graphql::ISSUE_COLLECTIONS,
                    variables,
                )
                .await?;
            let next = page.issue().ok_or_else(|| not_found(OPERATION))?;
            if labels_cursor.is_some() {
                let mut page = next.labels.ok_or_else(|| {
                    invalid(OPERATION, "GitHub did not return complete issue labels.")
                })?;
                more_labels.extend(nodes_of(&mut page).map(|node| IssueLabel {
                    name: node.name,
                    color: node.color,
                    description: None,
                }));
                labels = Some(page);
            }
            if assignees_cursor.is_some() {
                let mut page = next.assignees.ok_or_else(|| {
                    invalid(OPERATION, "GitHub did not return complete issue assignees.")
                })?;
                more_assignees.extend(nodes_of(&mut page).map(|node| IssueActor {
                    is_bot: None,
                    login: node.login,
                    name: node.name,
                    avatar_url: node.avatar_url,
                }));
                assignees = Some(page);
            }
            if closing_cursor.is_some() {
                let mut page = next.closed_by_pull_requests_references.ok_or_else(|| {
                    invalid(
                        OPERATION,
                        "GitHub did not return complete linked pull requests.",
                    )
                })?;
                all_closing.extend(nodes_of(&mut page).map(Some));
                closing = Some(page);
            }
        }
        if let Some(issue) = result
            .repository
            .as_mut()
            .and_then(|repository| repository.issue.as_mut())
        {
            issue.closed_by_pull_requests_references = has_closing.then_some(Nodes {
                nodes: Some(all_closing),
            });
        }
        let mut detail =
            to_issue_detail(&result, status_read.as_ref()).ok_or_else(|| not_found(OPERATION))?;
        detail.summary.labels.extend(more_labels);
        detail.summary.assignees.extend(more_assignees);
        Ok(detail)
    }

    pub async fn get_issue_link(
        &self,
        context: &GitHubRequestContext,
        input: &IssueTarget,
    ) -> Result<TrackerIssueLink, IssueTrackerError> {
        let target = issue(&input.scope, &input.key, "getIssue")?;
        let result: RepositoryResult<RepositoryIssue<IssueLinkMetadata>> = self
            .graphql(
                context,
                &input.host,
                "getIssue",
                &issues_graphql::ISSUE_LINK_METADATA,
                target.variables(),
            )
            .await?;
        let found = result.issue().ok_or_else(|| not_found("getIssue"))?;
        Ok(TrackerIssueLink {
            display_key: format!("#{}", found.number),
            title: found.title,
            url: found.url,
        })
    }

    pub async fn get_comments(
        &self,
        context: &GitHubRequestContext,
        input: &IssueCommentsQuery,
    ) -> Result<IssueCommentsPage, IssueTrackerError> {
        let target = issue(&input.target.scope, &input.target.key, "getComments")?;
        let mut variables = target.variables();
        variables["cursor"] = json!(input.cursor);
        let result: IssueCommentsResult = self
            .graphql(
                context,
                &input.target.host,
                "getComments",
                &issues_graphql::ISSUE_COMMENTS,
                variables,
            )
            .await?;
        let found = result
            .repository
            .as_ref()
            .is_some_and(|it| it.issue.is_some());
        if !found {
            return Err(not_found("getComments"));
        }
        Ok(to_issue_comments(&result))
    }

    pub async fn create(
        &self,
        context: &GitHubRequestContext,
        input: &IssueCreateQuery,
    ) -> Result<IssueCreateResult, IssueTrackerError> {
        let RepositoryName { owner, name } = repository(&input.target.scope, "create")?;
        let request = GitHubRestInput {
            host: input.target.host.clone(),
            operation: "create".to_string(),
            method: Some(Method::POST),
            path: format!("repos/{owner}/{name}/issues"),
            body: Some(json!({
                "title": input.title,
                "body": input.body,
                "labels": input.labels,
                "assignees": input.assignees,
            })),
            ..GitHubRestInput::default()
        };
        let response = self
            .api
            .rest(context, request)
            .await
            .map_err(|error| fail("create", error))?;
        let created =
            decode_created_issue_json(&response.body).map_err(|cause| IssueTrackerError {
                cause: Some(cause),
                ..invalid("create", "GitHub returned an unreadable create response.")
            })?;
        Ok(IssueCreateResult {
            key: created.number.to_string(),
            display_key: format!("#{}", created.number),
            url: created.url,
        })
    }

    pub async fn comment(
        &self,
        context: &GitHubRequestContext,
        input: &IssueCommentQuery,
    ) -> Result<(), IssueTrackerError> {
        let verified = self
            .verified_issue(context, &input.target, "comment")
            .await?;
        let request = GitHubRestInput {
            host: input.target.host.clone(),
            operation: "comment".to_string(),
            method: Some(Method::POST),
            path: format!("{}/comments", verified.target.path),
            body: Some(json!({ "body": input.body })),
            ..GitHubRestInput::default()
        };
        self.api
            .rest(context, request)
            .await
            .map(|_| ())
            .map_err(|error| fail("comment", error))
    }
}
