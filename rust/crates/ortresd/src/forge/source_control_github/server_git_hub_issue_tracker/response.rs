#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/source-control-github/src/server/GitHubIssueTracker.ts`, lines 465-597:
//! the writes after `comment`, the repository reads, and the `IssueTrackerApi` surface.

use std::sync::LazyLock;

use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::issues_graphql;
use super::{
    CAPABILITIES, GitHubIssueTracker, KIND, RepositoryName, RepositoryResult, fail, invalid, issue,
    not_found, repository, same_names,
};
use crate::forge::source_control_core::server_source_control_rate_limit::is_interactive;
use crate::forge::source_control_github::server_git_hub_issue_json::to_issue_detail::{
    IssueCandidatesRepository, IssueTemplatesRepository, decode_issue_metadata_json,
    to_issue_candidates,
};
use crate::forge::source_control_github::server_git_hub_issue_json::{
    issue_states, planning_statuses_of, to_planning_state,
};
use crate::forge::source_control_github::server_git_hub_issue_templates::read_issue_templates;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestContext;
use crate::forge::source_control_github::server_git_hub_rest::GitHubRestInput;
use crate::server_git_hub_pull_request_json::git_hub_reaction_content;
use crate::server_issue_tracker::{
    BoxFuture, IssueCandidates, IssueCapabilities, IssueCommentQuery, IssueCommentsPage,
    IssueCommentsQuery, IssueCreateQuery, IssueCreateResult, IssueListQuery, IssueReactionContent,
    IssueReactionQuery, IssueScopeTarget, IssueSetStateQuery, IssueStateCategory, IssueTarget,
    IssueTemplateList, IssueTrackerApi, IssueTrackerError, IssueTrackerKind, IssueUpdateQuery,
    TrackerIssueDetail, TrackerIssueLink, TrackerIssuePage,
};
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestReactionContent;

static TRACKER_KIND: LazyLock<IssueTrackerKind> =
    LazyLock::new(|| IssueTrackerKind(KIND.to_string()));

#[derive(Deserialize)]
struct IssueId {
    id: String,
}

#[derive(Deserialize)]
struct ScopedIssue {
    issue: Option<IssueId>,
}

#[derive(Deserialize)]
struct CommentNode {
    #[serde(rename = "__typename")]
    typename: String,
    issue: Option<IssueId>,
}

#[derive(Deserialize)]
struct CommentScope {
    repository: Option<ScopedIssue>,
    node: Option<CommentNode>,
}

fn reaction_content(content: IssueReactionContent) -> PullRequestReactionContent {
    match content {
        IssueReactionContent::ThumbsUp => PullRequestReactionContent::ThumbsUp,
        IssueReactionContent::ThumbsDown => PullRequestReactionContent::ThumbsDown,
        IssueReactionContent::Laugh => PullRequestReactionContent::Laugh,
        IssueReactionContent::Hooray => PullRequestReactionContent::Hooray,
        IssueReactionContent::Confused => PullRequestReactionContent::Confused,
        IssueReactionContent::Heart => PullRequestReactionContent::Heart,
        IssueReactionContent::Rocket => PullRequestReactionContent::Rocket,
        IssueReactionContent::Eyes => PullRequestReactionContent::Eyes,
    }
}

impl GitHubIssueTracker {
    pub async fn update(
        &self,
        context: &GitHubRequestContext,
        input: &IssueUpdateQuery,
    ) -> Result<(), IssueTrackerError> {
        let verified = self
            .verified_issue(context, &input.target, "update")
            .await?;
        let mut body = Map::new();
        if let Some(title) = &input.title {
            body.insert("title".into(), json!(title));
        }
        if let Some(text) = &input.body {
            body.insert("body".into(), json!(text));
        }
        if let Some(labels) = &input.labels {
            body.insert("labels".into(), json!(labels));
        }
        if let Some(assignees) = &input.assignees {
            body.insert("assignees".into(), json!(assignees));
        }
        let request = GitHubRestInput {
            host: input.target.host.clone(),
            operation: "update".to_string(),
            method: Some(Method::PATCH),
            path: verified.target.path,
            body: Some(Value::Object(body)),
            ..GitHubRestInput::default()
        };
        let response = self
            .api
            .rest(context, request)
            .await
            .map_err(|error| fail("update", error))?;
        // Without triage access GitHub drops labels and assignees and still answers with success.
        if let Ok(applied) = decode_issue_metadata_json(&response.body) {
            let dropped = |wanted: &Option<Vec<String>>, applied: &[String]| {
                wanted
                    .as_ref()
                    .is_some_and(|wanted| !same_names(wanted, applied))
            };
            if dropped(&input.labels, &applied.labels)
                || dropped(&input.assignees, &applied.assignees)
            {
                return Err(invalid(
                    "update",
                    "GitHub did not apply the labels or assignees. Changing them needs triage \
                     access to the repository.",
                ));
            }
        }
        Ok(())
    }

    pub async fn set_state(
        &self,
        context: &GitHubRequestContext,
        input: &IssueSetStateQuery,
    ) -> Result<(), IssueTrackerError> {
        const OPERATION: &str = "setState";
        let host = &input.target.host;
        let verified = self
            .verified_issue(context, &input.target, OPERATION)
            .await?;
        let read = self
            .issue_statuses(context, host, &verified.target, OPERATION)
            .await?;
        let statuses = planning_statuses_of(
            read.as_ref()
                .and_then(|read| read.planning_statuses.as_ref()),
        );
        let status = statuses.iter().find(|status| status.name == input.state);
        // Closing as a duplicate through a status needs the original issue, which nothing here
        // names; closing it over REST leaves GitHub to pick the duplicate status.
        if let Some(status) = status
            && to_planning_state(status).close_reason.as_deref() != Some("duplicate")
        {
            let _: Value = self
                .graphql(
                    context,
                    host,
                    OPERATION,
                    &issues_graphql::SET_ISSUE_STATUS,
                    json!({ "issueId": verified.id, "statusId": status.id }),
                )
                .await?;
            return Ok(());
        }
        if status.is_none() && !statuses.is_empty() {
            return Err(invalid(
                OPERATION,
                &format!("This repository has no \"{}\" issue status.", input.state),
            ));
        }
        let wanted = match status {
            Some(status) => Some(to_planning_state(status)),
            None => issue_states()
                .into_iter()
                .find(|candidate| candidate.name == input.state),
        };
        let Some(wanted) = wanted else {
            return Err(invalid(
                OPERATION,
                &format!("A GitHub issue has no \"{}\" state.", input.state),
            ));
        };
        let reason = wanted
            .close_reason
            .as_ref()
            .map(|reason| reason.replacen('-', "_", 1));
        // GitHub ignores `state_reason` unless the state changes, and would answer with success.
        if let Some(reason) = &reason
            && verified.state == "CLOSED"
            && verified
                .state_reason
                .as_deref()
                .map(str::to_lowercase)
                .as_ref()
                != Some(reason)
        {
            return Err(invalid(
                OPERATION,
                "GitHub cannot change why a closed issue was closed. Reopen it, then close it \
                 again.",
            ));
        }
        let state = match wanted.category {
            IssueStateCategory::Open => "open",
            IssueStateCategory::Closed => "closed",
        };
        let mut body = json!({ "state": state });
        if let Some(reason) = reason {
            body["state_reason"] = json!(reason);
        }
        let request = GitHubRestInput {
            host: host.clone(),
            operation: OPERATION.to_string(),
            method: Some(Method::PATCH),
            path: verified.target.path,
            body: Some(body),
            ..GitHubRestInput::default()
        };
        self.api
            .rest(context, request)
            .await
            .map(|_| ())
            .map_err(|error| fail(OPERATION, error))
    }

    pub async fn set_reaction(
        &self,
        context: &GitHubRequestContext,
        input: &IssueReactionQuery,
    ) -> Result<(), IssueTrackerError> {
        const OPERATION: &str = "setReaction";
        let host = &input.target.host;
        let subject_id = match &input.subject_id {
            None => {
                self.verified_issue(context, &input.target, OPERATION)
                    .await?
                    .id
            }
            Some(subject_id) => {
                let target = issue(&input.target.scope, &input.target.key, OPERATION)?;
                let mut variables = target.variables();
                variables["commentId"] = json!(subject_id);
                // Node ids are global: prove the comment belongs to this issue before writing.
                let result: CommentScope = self
                    .graphql(
                        context,
                        host,
                        OPERATION,
                        &issues_graphql::ISSUE_COMMENT_SCOPE,
                        variables,
                    )
                    .await?;
                let expected = result
                    .repository
                    .and_then(|repository| repository.issue)
                    .map(|found| found.id);
                let owner = result
                    .node
                    .filter(|node| node.typename == "IssueComment")
                    .and_then(|node| node.issue)
                    .map(|found| found.id);
                if expected.is_none() || expected != owner {
                    return Err(invalid(
                        OPERATION,
                        "The comment does not belong to the selected issue.",
                    ));
                }
                subject_id.clone()
            }
        };
        let content = git_hub_reaction_content(reaction_content(input.content));
        let document = if input.reacted {
            &issues_graphql::ADD_REACTION
        } else {
            &issues_graphql::REMOVE_REACTION
        };
        let _: Value = self
            .graphql(
                context,
                host,
                OPERATION,
                document,
                json!({ "subjectId": subject_id, "content": content }),
            )
            .await?;
        Ok(())
    }

    pub async fn list_templates(
        &self,
        context: &GitHubRequestContext,
        input: &IssueScopeTarget,
    ) -> Result<IssueTemplateList, IssueTrackerError> {
        const OPERATION: &str = "listTemplates";
        let RepositoryName { owner, name } = repository(&input.scope, OPERATION)?;
        let result: RepositoryResult<IssueTemplatesRepository> = self
            .graphql(
                context,
                &input.host,
                OPERATION,
                &issues_graphql::ISSUE_TEMPLATES,
                json!({ "owner": owner, "name": name }),
            )
            .await?;
        let found = result.repository.ok_or_else(|| not_found(OPERATION))?;
        let read = read_issue_templates(&found)?;
        Ok(IssueTemplateList {
            templates: read.templates,
            external_templates: None,
            blank_issues_enabled: read.blank_issues_enabled,
        })
    }

    pub async fn list_candidates(
        &self,
        context: &GitHubRequestContext,
        input: &IssueScopeTarget,
    ) -> Result<IssueCandidates, IssueTrackerError> {
        const OPERATION: &str = "listCandidates";
        let RepositoryName { owner, name } = repository(&input.scope, OPERATION)?;
        let result: RepositoryResult<IssueCandidatesRepository> = self
            .graphql(
                context,
                &input.host,
                OPERATION,
                &issues_graphql::ISSUE_CANDIDATES,
                json!({ "owner": owner, "name": name }),
            )
            .await?;
        let found = result.repository.ok_or_else(|| not_found(OPERATION))?;
        Ok(to_issue_candidates(&found))
    }
}

/// The `SourceControlRateLimit` references the TypeScript reads from the calling fiber.
fn request_context() -> GitHubRequestContext {
    GitHubRequestContext {
        interactive: is_interactive(),
        ..GitHubRequestContext::default()
    }
}

impl IssueTrackerApi for GitHubIssueTracker {
    fn kind(&self) -> &IssueTrackerKind {
        &TRACKER_KIND
    }

    fn capabilities(&self) -> &IssueCapabilities {
        &CAPABILITIES
    }

    fn get_viewer<'a>(
        &'a self,
        _cwd: &'a str,
        host: &'a str,
    ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
        Box::pin(async move { self.get_viewer(&request_context(), host).await })
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
        Box::pin(async move { self.list_issues(&request_context(), input).await })
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
        Box::pin(async move { self.get_issue(&request_context(), input).await })
    }

    fn get_issue_link<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> Option<BoxFuture<'a, Result<TrackerIssueLink, IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.get_issue_link(&request_context(), input).await
        }))
    }

    fn get_comments<'a>(
        &'a self,
        input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
        Box::pin(async move { self.get_comments(&request_context(), input).await })
    }

    fn create<'a>(
        &'a self,
        input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Result<IssueCreateResult, IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.create(&request_context(), input).await
        }))
    }

    fn comment<'a>(
        &'a self,
        input: &'a IssueCommentQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.comment(&request_context(), input).await
        }))
    }

    fn update<'a>(
        &'a self,
        input: &'a IssueUpdateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.update(&request_context(), input).await
        }))
    }

    fn set_state<'a>(
        &'a self,
        input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.set_state(&request_context(), input).await
        }))
    }

    fn set_reaction<'a>(
        &'a self,
        input: &'a IssueReactionQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.set_reaction(&request_context(), input).await
        }))
    }

    fn list_templates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueTemplateList, IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.list_templates(&request_context(), input).await
        }))
    }

    fn list_candidates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueCandidates, IssueTrackerError>>> {
        Some(Box::pin(async move {
            self.list_candidates(&request_context(), input).await
        }))
    }
}
