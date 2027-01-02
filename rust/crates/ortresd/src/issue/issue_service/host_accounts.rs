#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/issue/IssueService.ts`, lines 461-1014: reads and writes of one
//! issue, a project's own scope, and resolving a link to the account that serves it.

use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use reqwest::Url;
use serde::{Deserialize, Serialize};

use super::{IssueError, IssueOperationReason, IssueScopeRef, IssueService, ProjectFilter};
use super::{SupportedProject, to_issue_error};
use crate::forge::source_control_core::server_issue_tracker_host::scoped_issue_tracker_account;
use crate::forge::source_control_core::server_source_control_rate_limit::interactively;
use crate::forge::source_control_core::shared_definition::IssueLink;
use crate::server_issue_tracker::{
    IssueCandidates, IssueCapabilities, IssueCommentQuery, IssueCommentsPage, IssueCommentsQuery,
    IssueCreateQuery, IssueCreateResult, IssueReactionContent, IssueReactionQuery,
    IssueSetStateQuery, IssueTarget, IssueTemplateList, IssueTrackerAccountId, IssueTrackerKind,
    IssueUpdateQuery, StandaloneIssueTrackerApi, TrackerIssueDetail, TrackerIssueLink,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueRef {
    pub project_id: String,
    pub tracker: IssueTrackerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub scope: String,
    pub key: String,
}

/// `IssueScopeRef` as a caller names it, where the host may be left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueScopeInput {
    pub project_id: String,
    pub tracker: IssueTrackerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub scope: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueCommentsPageInput {
    #[serde(flatten)]
    pub issue: IssueRef,
    pub cursor: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueCreateInput {
    #[serde(flatten)]
    pub scope: IssueScopeInput,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueCommentInput {
    #[serde(flatten)]
    pub issue: IssueRef,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueLabelChanges {
    pub add: Vec<String>,
    pub remove: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IssueAssigneeChange {
    pub id: String,
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueAssigneeChanges {
    pub add: Vec<IssueAssigneeChange>,
    pub remove: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueUpdateInput {
    #[serde(flatten)]
    pub issue: IssueRef,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub assignees: Option<Vec<String>>,
    #[serde(default)]
    pub label_changes: Option<IssueLabelChanges>,
    #[serde(default)]
    pub assignee_changes: Option<IssueAssigneeChanges>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IssueSetStateInput {
    #[serde(flatten)]
    pub issue: IssueRef,
    pub state: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueReactionInput {
    #[serde(flatten)]
    pub issue: IssueRef,
    #[serde(default)]
    pub subject_id: Option<String>,
    pub content: IssueReactionContent,
    pub reacted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDetail {
    #[serde(flatten)]
    pub issue: TrackerIssueDetail,
    pub tracker: IssueTrackerKind,
    pub host: String,
    pub scope: String,
    pub project_id: String,
    pub project_title: String,
    pub writable: bool,
    pub capabilities: IssueCapabilities,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedIssueUrl {
    pub project_id: String,
    pub tracker: IssueTrackerKind,
    pub host: String,
    pub scope: String,
    pub key: String,
    pub writable: bool,
    /// Present for a standalone link, which is read to verify its workspace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<Box<IssueDetail>>,
}

struct StandaloneLink {
    api: Arc<dyn StandaloneIssueTrackerApi>,
    link: IssueLink,
    workspace: String,
    base_url: Option<String>,
}

fn read_only(operation: &str) -> IssueError {
    IssueError::Operation {
        operation: operation.to_string(),
        detail: "This issue belongs to a repository outside the selected project and cannot be \
                 changed from here."
            .to_string(),
        reason: Some(IssueOperationReason::ReadOnly),
        retry_at: None,
        cause: None,
    }
}

fn unsupported(operation: &str, what: &str) -> IssueError {
    IssueError::operation(operation, format!("This tracker does not support {what}."))
}

fn to_detail(project: &SupportedProject, writable: bool, issue: TrackerIssueDetail) -> IssueDetail {
    IssueDetail {
        issue,
        tracker: project.tracker.clone(),
        host: project.host.clone(),
        scope: project.scope.clone(),
        project_id: project.project.id.clone(),
        project_title: project.project.title.clone(),
        writable,
        capabilities: project.api.capabilities().clone(),
    }
}

fn target_of(project: &SupportedProject, key: &str) -> IssueTarget {
    IssueTarget {
        cwd: project.project.workspace_root.clone(),
        host: project.host.clone(),
        scope: project.scope.clone(),
        key: key.to_string(),
    }
}

/// `new URL(value).host`: the hostname, with its port unless that is the scheme's own.
fn authority_of(url: &Url) -> String {
    let hostname = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{hostname}:{port}"),
        None => hostname.to_string(),
    }
    .to_lowercase()
}

impl IssueService {
    async fn serving(&self, input: &IssueRef) -> Result<(SupportedProject, bool), IssueError> {
        self.require_project(
            &input.project_id,
            &input.tracker,
            input.host.as_deref(),
            &input.scope,
        )
        .await
    }

    async fn serving_scope(
        &self,
        input: &IssueScopeInput,
    ) -> Result<(SupportedProject, bool), IssueError> {
        self.require_project(
            &input.project_id,
            &input.tracker,
            input.host.as_deref(),
            &input.scope,
        )
        .await
    }

    async fn writable(
        &self,
        input: &IssueRef,
        operation: &str,
    ) -> Result<SupportedProject, IssueError> {
        let (project, writable) = self.serving(input).await?;
        if writable {
            Ok(project)
        } else {
            Err(read_only(operation))
        }
    }

    pub async fn detail(&self, input: &IssueRef) -> Result<IssueDetail, IssueError> {
        let (project, writable) = self.serving(input).await?;
        let issue = project
            .api
            .get_issue(&target_of(&project, &input.key))
            .await
            .map_err(|error| to_issue_error("detail", error))?;
        Ok(to_detail(&project, writable, issue))
    }

    pub async fn link_metadata(&self, input: &IssueRef) -> Result<TrackerIssueLink, IssueError> {
        let (project, _) = self.serving(input).await?;
        let target = target_of(&project, &input.key);
        let link = match project.api.get_issue_link(&target) {
            Some(read) => read.await,
            None => project
                .api
                .get_issue(&target)
                .await
                .map(|issue| TrackerIssueLink {
                    title: issue.summary.title,
                    url: issue.summary.url,
                    display_key: issue.summary.display_key,
                }),
        };
        link.map_err(|error| to_issue_error("detail", error))
    }

    pub async fn comments(
        &self,
        input: &IssueCommentsPageInput,
    ) -> Result<IssueCommentsPage, IssueError> {
        let (project, _) = self.serving(&input.issue).await?;
        let query = IssueCommentsQuery {
            target: target_of(&project, &input.issue.key),
            cursor: input.cursor.clone(),
        };
        project
            .api
            .get_comments(&query)
            .await
            .map_err(|error| to_issue_error("comments", error))
    }

    pub async fn templates(
        &self,
        input: &IssueScopeInput,
    ) -> Result<IssueTemplateList, IssueError> {
        let (project, _) = self.serving_scope(input).await?;
        let target = project.scope_target();
        let read = project
            .api
            .list_templates(&target)
            .filter(|_| project.api.capabilities().templates)
            .ok_or_else(|| unsupported("templates", "issue templates"))?;
        read.await
            .map_err(|error| to_issue_error("templates", error))
    }

    pub async fn candidates(&self, input: &IssueScopeInput) -> Result<IssueCandidates, IssueError> {
        interactively(async {
            let (project, _) = self.serving_scope(input).await?;
            let target = project.scope_target();
            let capabilities = project.api.capabilities();
            let read = project
                .api
                .list_candidates(&target)
                .filter(|_| capabilities.labels || capabilities.assignees)
                .ok_or_else(|| unsupported("candidates", "labels or assignees"))?;
            read.await
                .map_err(|error| to_issue_error("candidates", error))
        })
        .await
    }

    pub async fn create(&self, input: &IssueCreateInput) -> Result<IssueCreateResult, IssueError> {
        interactively(async {
            let (project, writable) = self.serving_scope(&input.scope).await?;
            if !writable {
                return Err(read_only("create"));
            }
            let query = IssueCreateQuery {
                target: project.scope_target(),
                title: input.title.clone(),
                body: input.body.clone(),
                labels: input.labels.clone(),
                assignees: input.assignees.clone(),
            };
            let write = project
                .api
                .create(&query)
                .filter(|_| project.api.capabilities().create)
                .ok_or_else(|| unsupported("create", "filing issues"))?;
            write.await.map_err(|error| to_issue_error("create", error))
        })
        .await
    }

    pub async fn comment(&self, input: &IssueCommentInput) -> Result<(), IssueError> {
        interactively(async {
            let project = self.writable(&input.issue, "comment").await?;
            if js_trim(&input.body).is_empty() {
                return Err(IssueError::operation(
                    "comment",
                    "A comment needs some text.",
                ));
            }
            let query = IssueCommentQuery {
                target: target_of(&project, &input.issue.key),
                body: input.body.clone(),
            };
            let write = project
                .api
                .comment(&query)
                .filter(|_| project.api.capabilities().comment)
                .ok_or_else(|| unsupported("comment", "comments"))?;
            write
                .await
                .map_err(|error| to_issue_error("comment", error))
        })
        .await
    }

    pub async fn update(&self, input: &IssueUpdateInput) -> Result<(), IssueError> {
        interactively(async {
            let project = self.writable(&input.issue, "update").await?;
            let capabilities = project.api.capabilities();
            let target = target_of(&project, &input.issue.key);
            let wants_words = input.title.is_some() || input.body.is_some();
            let wants_labels = input.labels.is_some() || input.label_changes.is_some();
            let wants_assignees = input.assignees.is_some() || input.assignee_changes.is_some();
            if !wants_words && !wants_labels && !wants_assignees {
                return Err(IssueError::operation("update", "Nothing to change."));
            }
            if wants_words && !capabilities.edit {
                return Err(unsupported("update", "editing the title or body"));
            }
            if wants_labels && !capabilities.labels {
                return Err(unsupported("update", "labels"));
            }
            if wants_assignees && !capabilities.assignees {
                return Err(unsupported("update", "assignees"));
            }
            let held = if input.label_changes.is_some() || input.assignee_changes.is_some() {
                Some(
                    project
                        .api
                        .get_issue(&target)
                        .await
                        .map_err(|error| to_issue_error("update", error))?,
                )
            } else {
                None
            };
            let labels = match &input.label_changes {
                None => input.labels.clone(),
                Some(changes) => {
                    let held_names: Vec<&str> = held
                        .as_ref()
                        .map(|issue| {
                            issue
                                .summary
                                .labels
                                .iter()
                                .map(|label| label.name.as_str())
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut labels: Vec<String> = held_names
                        .iter()
                        .copied()
                        .filter(|name| {
                            !changes
                                .remove
                                .iter()
                                .any(|removed| removed.as_str() == *name)
                        })
                        .map(str::to_owned)
                        .collect();
                    for name in &changes.add {
                        if !held_names.contains(&name.as_str()) {
                            labels.push(name.clone());
                        }
                    }
                    Some(labels)
                }
            };
            let (assignees, held_assignees) = match &input.assignee_changes {
                None => (input.assignees.clone(), None),
                Some(changes) => {
                    let held_logins: Vec<&str> = held
                        .as_ref()
                        .map(|issue| {
                            issue
                                .summary
                                .assignees
                                .iter()
                                .map(|actor| actor.login.as_str())
                                .collect()
                        })
                        .unwrap_or_default();
                    let same_login =
                        |left: &str, right: &str| left.to_lowercase() == right.to_lowercase();
                    let kept: Vec<String> = held_logins
                        .iter()
                        .copied()
                        .filter(|login| {
                            !changes
                                .remove
                                .iter()
                                .any(|removed| same_login(removed.as_str(), *login))
                                && !changes
                                    .add
                                    .iter()
                                    .any(|person| same_login(&person.login, *login))
                        })
                        .map(str::to_owned)
                        .collect();
                    let held_count = kept.len();
                    let mut assignees = kept;
                    assignees.extend(changes.add.iter().map(|person| person.id.clone()));
                    (Some(assignees), Some(held_count))
                }
            };
            let query = IssueUpdateQuery {
                target,
                title: input.title.clone(),
                body: input.body.clone(),
                labels,
                assignees,
                held_assignees,
            };
            let Some(write) = project.api.update(&query) else {
                return Err(unsupported("update", "edits"));
            };
            write.await.map_err(|error| to_issue_error("update", error))
        })
        .await
    }

    pub async fn set_state(&self, input: &IssueSetStateInput) -> Result<(), IssueError> {
        interactively(async {
            let project = self.writable(&input.issue, "setState").await?;
            let query = IssueSetStateQuery {
                target: target_of(&project, &input.issue.key),
                state: input.state.clone(),
            };
            let write = project
                .api
                .set_state(&query)
                .ok_or_else(|| unsupported("setState", "changing an issue's state"))?;
            write
                .await
                .map_err(|error| to_issue_error("setState", error))
        })
        .await
    }

    pub async fn react(&self, input: &IssueReactionInput) -> Result<(), IssueError> {
        interactively(async {
            let project = self.writable(&input.issue, "react").await?;
            let query = IssueReactionQuery {
                target: target_of(&project, &input.issue.key),
                subject_id: input.subject_id.clone(),
                content: input.content,
                reacted: input.reacted,
            };
            let write = project
                .api
                .set_reaction(&query)
                .filter(|_| project.api.capabilities().reactions)
                .ok_or_else(|| unsupported("react", "reactions"))?;
            write.await.map_err(|error| to_issue_error("react", error))
        })
        .await
    }

    /// The tracker and container a project's own issues live in: the bound `scope` when named,
    /// else the one `key`'s prefix names, else the project's default.
    pub async fn project_scope(
        &self,
        project_id: &str,
        key: Option<&str>,
        scope: Option<&str>,
    ) -> Result<IssueScopeRef, IssueError> {
        let (supported, _) = self
            .list_projects(ProjectFilter::project(project_id))
            .await?;
        if supported.is_empty() {
            return Err(IssueError::unsupported_tracker());
        }
        let named = scope.map(|scope| js_trim(scope).to_lowercase());
        let prefix = key.map(str::to_lowercase);
        let own = match &named {
            None => supported
                .iter()
                .find(|candidate| {
                    prefix.as_ref().is_some_and(|prefix| {
                        prefix.starts_with(&format!("{}-", candidate.scope.to_lowercase()))
                    })
                })
                .or_else(|| supported.first()),
            Some(named) => supported
                .iter()
                .find(|candidate| &candidate.scope.to_lowercase() == named),
        };
        let Some(own) = own else {
            let mut scopes: Vec<&str> = Vec::new();
            for candidate in &supported {
                if !scopes.contains(&candidate.scope.as_str()) {
                    scopes.push(&candidate.scope);
                }
            }
            return Err(IssueError::not_found(
                "scope",
                format!(
                    "This project does not track {}. Use one of: {}.",
                    scope.map(js_trim).unwrap_or_default(),
                    scopes.join(", ")
                ),
            ));
        };
        Ok(IssueScopeRef {
            project_id: project_id.to_string(),
            tracker: own.tracker.clone(),
            host: own.host.clone(),
            scope: own.scope.clone(),
        })
    }

    /// A host whose hostname does not name it, such as GitHub Enterprise Server, is vouched for by
    /// a project on it.
    async fn parse_on_project_host(
        &self,
        value: &str,
    ) -> Result<Option<(IssueTrackerKind, IssueLink)>, IssueError> {
        let Ok(url) = Url::parse(value) else {
            return Ok(None);
        };
        let authority = authority_of(&url);
        let (supported, _) = self
            .list_projects(ProjectFilter {
                project_id: None,
                exclude_project_ids: None,
                host: url.host_str(),
                authority: Some(&authority),
            })
            .await?;
        Ok(supported.iter().find_map(|project| {
            self.definitions
                .parse_issue_url(value, Some(&project.tracker.0))
                .map(|parsed| {
                    (
                        IssueTrackerKind(parsed.definition.definition().kind.to_string()),
                        parsed.link,
                    )
                })
        }))
    }

    async fn find_standalone_issue_url(&self, value: &str) -> Option<StandaloneLink> {
        let url = Url::parse(value).ok()?;
        let mut saved_accounts = None;
        for api in self.registry.standalone() {
            if api.resolve_base_url().is_none() {
                if let Some(parsed) = api.parse_issue_url(url.as_str(), None) {
                    return Some(StandaloneLink {
                        api: Arc::clone(api),
                        link: parsed.link,
                        workspace: parsed.workspace,
                        base_url: None,
                    });
                }
                continue;
            }
            let accounts = saved_accounts
                .get_or_insert_with(|| self.bindings.list_accounts().unwrap_or_default());
            let account_ids = std::iter::once(None).chain(
                accounts
                    .iter()
                    .filter(|account| account.tracker == api.kind().0)
                    .map(|account| Some(IssueTrackerAccountId(account.account_id.clone()))),
            );
            for account_id in account_ids.collect::<Vec<_>>() {
                let Some(read) = api.resolve_base_url() else {
                    continue;
                };
                let Ok(Some(base_url)) = scoped_issue_tracker_account(account_id, read).await
                else {
                    continue;
                };
                if let Some(parsed) = api.parse_issue_url(url.as_str(), Some(&base_url)) {
                    return Some(StandaloneLink {
                        api: Arc::clone(api),
                        link: parsed.link,
                        workspace: parsed.workspace,
                        base_url: Some(base_url),
                    });
                }
            }
        }
        None
    }

    /// Resolve through a matching project, preferring `preferred_project_id`; other scopes are
    /// read-only. Standalone links must match the workspace in the issue's canonical URL from the
    /// connected tracker; that read comes back as `issue`, so callers need not read it again.
    pub async fn resolve_url(
        &self,
        url: &str,
        preferred_project_id: Option<&str>,
    ) -> Result<ResolvedIssueUrl, IssueError> {
        let recognized = self.definitions.parse_issue_url(url, None).map(|parsed| {
            (
                IssueTrackerKind(parsed.definition.definition().kind.to_string()),
                parsed.link,
            )
        });
        let standalone = match recognized {
            Some(_) => None,
            None => self.find_standalone_issue_url(url).await,
        };
        let git_host = match (recognized, &standalone) {
            (Some(found), _) => Some(found),
            (None, Some(_)) => None,
            (None, None) => self.parse_on_project_host(url).await?,
        };
        let scope_alias = git_host
            .as_ref()
            .and_then(|(_, link)| link.scope_alias.clone());
        let parsed = git_host.or_else(|| {
            standalone
                .as_ref()
                .map(|found| (found.api.kind().clone(), found.link.clone()))
        });
        let not_recognised =
            || IssueError::not_found("resolveUrl", "This is not a recognised issue URL.");
        let (tracker, link) = parsed.ok_or_else(not_recognised)?;
        // A link names its server's port; a binding does only when its remote or web URL did.
        let authority = authority_of(&Url::parse(url).map_err(|_| not_recognised())?);
        let (supported, _) = self
            .list_projects(ProjectFilter {
                project_id: None,
                exclude_project_ids: None,
                host: Some(&link.host),
                authority: Some(&authority),
            })
            .await?;
        let mut on_tracker: Vec<&SupportedProject> = supported
            .iter()
            .filter(|project| project.tracker == tracker)
            .collect();
        if on_tracker.iter().any(|project| project.host == authority) {
            on_tracker.retain(|project| project.host == authority);
        }
        let prefer_first = |projects: &[&'_ SupportedProject]| -> Option<SupportedProject> {
            projects
                .iter()
                .find(|project| Some(project.project.id.as_str()) == preferred_project_id)
                .or_else(|| projects.first())
                .map(|project| (**project).clone())
        };
        let scope = link.scope.to_lowercase();
        let serve = |candidates: &[&SupportedProject]| -> Option<(SupportedProject, bool)> {
            let matching = |wanted: &str| {
                let matches: Vec<&SupportedProject> = candidates
                    .iter()
                    .copied()
                    .filter(|project| project.scope.to_lowercase() == wanted)
                    .collect();
                prefer_first(&matches)
            };
            let own = if scope.is_empty() {
                prefer_first(candidates)
            } else {
                matching(&scope).or_else(|| scope_alias.as_deref().and_then(matching))
            };
            match own {
                Some(own) => Some((own, true)),
                None => {
                    let mut lender = prefer_first(candidates)?;
                    if !link.scope.is_empty() {
                        lender.scope = link.scope.clone();
                    }
                    Some((lender, false))
                }
            }
        };
        let resolved = |served: &SupportedProject, writable, issue| ResolvedIssueUrl {
            project_id: served.project.id.clone(),
            tracker: served.tracker.clone(),
            host: served.host.clone(),
            scope: served.scope.clone(),
            key: link.key.clone(),
            writable,
            issue,
        };
        let Some(standalone) = standalone else {
            let Some((served, writable)) = serve(&on_tracker) else {
                return Err(IssueError::operation(
                    "resolveUrl",
                    format!(
                        "No project in Ortres is on {host}. Add any {host} project to read its \
                         issues.",
                        host = link.host
                    ),
                ));
            };
            return Ok(resolved(&served, writable, None));
        };
        // Team keys repeat across workspaces, and each account reaches one: try the accounts in
        // preference order, and keep the one whose canonical issue URL names the link's workspace.
        // The exact team before a fallback, as `serve` and the client resolver pick it.
        let exact: Vec<&SupportedProject> = on_tracker
            .iter()
            .copied()
            .filter(|project| scope.is_empty() || project.scope.to_lowercase() == scope)
            .collect();
        let preferred = |projects: &[&'_ SupportedProject]| {
            projects
                .iter()
                .filter(|project| Some(project.project.id.as_str()) == preferred_project_id)
                .chain(projects)
                .map(|project| project.account_id.clone())
                .collect::<Vec<_>>()
        };
        let mut accounts: Vec<Option<IssueTrackerAccountId>> = Vec::new();
        for account in preferred(&exact).into_iter().chain(preferred(&on_tracker)) {
            if !accounts.contains(&account) {
                accounts.push(account);
            }
        }
        if accounts.is_empty() {
            return Err(IssueError::unsupported_tracker());
        }
        let mut failure: Option<IssueError> = None;
        for account in accounts {
            let candidates: Vec<&SupportedProject> = on_tracker
                .iter()
                .copied()
                .filter(|project| project.account_id == account)
                .collect();
            let Some((served, writable)) = serve(&candidates) else {
                continue;
            };
            let read = match served.api.get_issue(&target_of(&served, &link.key)).await {
                Ok(read) => read,
                Err(error) => {
                    // Another workspace's account not having the key is a miss, not why the link
                    // failed.
                    if failure.as_ref().is_none_or(IssueError::is_not_found) {
                        failure = Some(to_issue_error("resolveUrl", error));
                    }
                    continue;
                }
            };
            let canonical = Url::parse(&read.summary.url).ok().and_then(|canonical| {
                standalone
                    .api
                    .parse_issue_url(canonical.as_str(), standalone.base_url.as_deref())
            });
            if canonical.is_some_and(|canonical| canonical.workspace == standalone.workspace) {
                let detail = to_detail(&served, writable, read);
                return Ok(resolved(&served, writable, Some(Box::new(detail))));
            }
        }
        Err(failure.unwrap_or_else(|| {
            IssueError::not_found(
                "resolveUrl",
                "This issue URL does not belong to the connected workspace.",
            )
        }))
    }
}
