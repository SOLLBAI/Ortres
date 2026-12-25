//! Port of `packages/issue-tracker-linear/src/server/LinearIssueTracker.ts` lines 311–649
//! (part 2 of 2): `involvementFilter`, the two errors and `make`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::{
    CAPABILITIES, CLOSED_STATE_TYPES, COMMENTS_PAGE, EMOJI_BY_CONTENT, TemplateOffer,
    VIEWER_PERMISSIONS, content_by_emoji, descriptor, in_workflow_order, parse_identifier,
    to_actor, to_comment, to_events, to_linked_pull_requests, to_reactions, to_state, to_summary,
    to_template, user_name,
};
use crate::forge::issue_tracker_linear::server_linear_api::{
    IssueFilter, KIND, LinearApi, LinearIssueDetail, LinearListIssuesInput, LinearTeamScope,
};
use crate::forge::issue_tracker_linear::shared_issue_url::parse_linear_issue_url;
use crate::server_issue_tracker::{
    BoxFuture, IssueAssigneeCandidate, IssueCandidates, IssueCapabilities, IssueCommentQuery,
    IssueCommentsPage, IssueCommentsQuery, IssueCreateQuery, IssueCreateResult,
    IssueInvolvementFilter, IssueLabelCandidate, IssueListQuery, IssueListSort, IssueListState,
    IssueReactionQuery, IssueScopeTarget, IssueSetStateQuery, IssueTarget, IssueTemplateList,
    IssueTrackerApi, IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind,
    IssueTrackerProbeResult, IssueTrackerScope, IssueUpdateQuery, ParsedIssueUrl,
    StandaloneIssueTrackerApi, StandaloneIssueTrackerDescriptor, TrackerIssueDetail,
    TrackerIssuePage,
};

static NUMBER_REFERENCE: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"^(?:([A-Za-z][A-Za-z0-9]*)-|#)?([0-9]+)$").ok());

fn involvement_filter(input: &IssueInvolvementFilter) -> IssueFilter {
    match input {
        IssueInvolvementFilter::Assigned { viewer } => {
            json!({ "assignee": { "displayName": { "eq": viewer } } })
        }
        IssueInvolvementFilter::Authored { viewer } => {
            json!({ "creator": { "displayName": { "eq": viewer } } })
        }
        IssueInvolvementFilter::Mentioned { viewer } => {
            json!({ "subscribers": { "some": { "displayName": { "eq": viewer } } } })
        }
        IssueInvolvementFilter::All => json!({}),
    }
}

fn error(operation: &str, reason: IssueTrackerErrorReason, detail: String) -> IssueTrackerError {
    IssueTrackerError {
        tracker: IssueTrackerKind(KIND.to_string()),
        operation: operation.to_string(),
        reason,
        detail,
        retry_at: None,
        cause: None,
    }
}

fn not_found(operation: &str) -> IssueTrackerError {
    error(
        operation,
        IssueTrackerErrorReason::NotFound,
        "Linear has no issue by that identifier, or this account cannot see it.".to_string(),
    )
}

fn failed(operation: &str, detail: String) -> IssueTrackerError {
    error(operation, IssueTrackerErrorReason::Failed, detail)
}

/// Part 1's shapes carry the wire names, so they cross into the port's types as JSON.
fn convert<T: DeserializeOwned>(
    operation: &str,
    value: impl Serialize,
) -> Result<T, IssueTrackerError> {
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|cause| failed(operation, cause.to_string()))
}

fn require_identifier(operation: &str, key: &str) -> Result<String, IssueTrackerError> {
    parse_identifier(key).ok_or_else(|| not_found(operation))
}

/// Names to label ids, within the team's and the workspace's labels.
fn label_ids(
    operation: &str,
    scope: &LinearTeamScope,
    names: &[String],
) -> Result<Vec<String>, IssueTrackerError> {
    names
        .iter()
        .map(|name| {
            let wanted = name.trim().to_lowercase();
            scope
                .team
                .labels
                .nodes
                .iter()
                .chain(&scope.workspace_labels)
                .find(|label| label.name.to_lowercase() == wanted)
                .map(|label| label.id.clone())
                .ok_or_else(|| {
                    failed(
                        operation,
                        format!("Linear has no label named \"{name}\" for this team."),
                    )
                })
        })
        .collect()
}

/// One assignee at most: Linear issues have a single assignee.
fn assignee_id(
    operation: &str,
    scope: &LinearTeamScope,
    assignees: &[String],
) -> Result<Option<String>, IssueTrackerError> {
    let Some((first, rest)) = assignees.split_first() else {
        return Ok(None);
    };
    if !rest.is_empty() {
        return Err(failed(
            operation,
            "A Linear issue has one assignee at most.".to_string(),
        ));
    }
    let wanted = first.to_lowercase();
    scope
        .team
        .members
        .nodes
        .iter()
        .find(|user| {
            user.id == *first
                || user.email.to_lowercase() == wanted
                || user.display_name.to_lowercase() == wanted
        })
        .map(|user| Some(user.id.clone()))
        .ok_or_else(|| {
            failed(
                operation,
                format!("\"{first}\" is not a member of this Linear team."),
            )
        })
}

fn list_filter(input: &IssueListQuery) -> IssueFilter {
    let team = input.target.scope.trim().to_uppercase();
    // A qualified issue number applies only to its own team. Text can match anywhere.
    let number = input.query.as_deref().and_then(|query| {
        let reference = NUMBER_REFERENCE.as_ref()?.captures(query.trim())?;
        if reference
            .get(1)
            .is_some_and(|named| named.as_str().to_uppercase() != team)
        {
            return None;
        }
        let digits = reference.get(2)?.as_str();
        digits
            .parse::<u64>()
            .map(Value::from)
            .ok()
            .or_else(|| digits.parse::<f64>().map(Value::from).ok())
    });
    // Each is its own clause: an assignee filter must narrow "assigned to me", not replace it.
    let mut clauses: Vec<Value> = Vec::new();
    if let Some(assignee) = &input.assignee {
        clauses.push(json!({ "assignee": { "displayName": { "eq": assignee } } }));
    }
    for name in input.labels.iter().flatten() {
        clauses.push(json!({ "labels": { "some": { "name": { "eq": name } } } }));
    }
    let mut filter = Map::new();
    filter.insert("team".to_string(), json!({ "key": { "eq": team } }));
    if let Value::Object(involvement) = involvement_filter(&input.involvement) {
        filter.extend(involvement);
    }
    if input.state != IssueListState::All {
        let operator = if input.state == IssueListState::Closed {
            "in"
        } else {
            "nin"
        };
        filter.insert(
            "state".to_string(),
            json!({ "type": { operator: CLOSED_STATE_TYPES } }),
        );
    }
    if !clauses.is_empty() {
        filter.insert("and".to_string(), Value::Array(clauses));
    }
    if let Some(query) = &input.query {
        let mut any = vec![
            json!({ "title": { "containsIgnoreCase": query } }),
            json!({ "description": { "containsIgnoreCase": query } }),
        ];
        if let Some(number) = number {
            any.push(json!({ "number": { "eq": number } }));
        }
        filter.insert("or".to_string(), Value::Array(any));
    }
    Value::Object(filter)
}

/// The `make` tracker over a `LinearApi`.
pub struct LinearIssueTracker {
    linear: Arc<dyn LinearApi>,
    kind: IssueTrackerKind,
    capabilities: IssueCapabilities,
    standalone: StandaloneIssueTrackerDescriptor,
}

pub fn make(linear: Arc<dyn LinearApi>) -> Result<LinearIssueTracker, IssueTrackerError> {
    Ok(LinearIssueTracker {
        linear,
        kind: IssueTrackerKind(KIND.to_string()),
        capabilities: convert("make", CAPABILITIES)?,
        standalone: convert("make", descriptor())?,
    })
}

impl LinearIssueTracker {
    /// The issue a write names, refused unless it sits in the bound team: an identifier from
    /// another team, or one that moved away, still resolves in Linear.
    async fn require_team_issue(
        &self,
        operation: &str,
        input: &IssueTarget,
    ) -> Result<LinearIssueDetail, IssueTrackerError> {
        let identifier = require_identifier(operation, &input.key)?;
        // One comment, not none: Linear refuses a page of zero.
        let Some(issue) = self.linear.get_issue(identifier, 1).await? else {
            return Err(not_found(operation));
        };
        let team = input.scope.trim().to_uppercase();
        if issue.team.key != team {
            return Err(failed(
                operation,
                format!(
                    "{} belongs to Linear team {}, not {team}.",
                    issue.issue.identifier, issue.team.key
                ),
            ));
        }
        Ok(issue)
    }

    async fn require_team(
        &self,
        operation: &str,
        scope: &str,
    ) -> Result<LinearTeamScope, IssueTrackerError> {
        self.linear
            .get_team(scope.trim().to_uppercase())
            .await?
            .ok_or_else(|| {
                failed(
                    operation,
                    format!("No Linear team has the key \"{scope}\"."),
                )
            })
    }

    async fn viewer_id(&self) -> Option<String> {
        self.linear
            .viewer(None)
            .await
            .ok()
            .map(|data| data.viewer.id)
    }

    async fn list_issues_page(
        &self,
        input: &IssueListQuery,
    ) -> Result<TrackerIssuePage, IssueTrackerError> {
        let page = self
            .linear
            .list_issues(LinearListIssuesInput {
                filter: list_filter(input),
                first: input.limit,
                after: input.cursor.clone(),
                order_by: if input.sort == IssueListSort::Created {
                    "createdAt"
                } else {
                    "updatedAt"
                },
            })
            .await?;
        Ok(TrackerIssuePage {
            items: page
                .nodes
                .iter()
                .map(|node| convert("listIssues", to_summary(node, 0)))
                .collect::<Result<_, _>>()?,
            next_cursor: page.next_cursor,
        })
    }

    async fn issue_detail(
        &self,
        input: &IssueTarget,
    ) -> Result<TrackerIssueDetail, IssueTrackerError> {
        let identifier = require_identifier("getIssue", &input.key)?;
        // One read of the viewer: the id matches reactions, the handle is what the client sees.
        // A missing issue interrupts it rather than waiting for it.
        let read = self.linear.get_issue(identifier, COMMENTS_PAGE as u32);
        let viewing = self.linear.viewer(None);
        tokio::pin!(read, viewing);
        let mut early = None;
        let issue = loop {
            tokio::select! {
                issue = &mut read => break issue,
                viewer = &mut viewing, if early.is_none() => early = Some(viewer.ok()),
            }
        };
        let issue = issue?.ok_or_else(|| not_found("getIssue"))?;
        let me = match early {
            Some(me) => me,
            None => viewing.await.ok(),
        }
        .map(|data| data.viewer);
        let viewer = me.as_ref().map(|me| me.id.as_str());

        let comment_count = issue.comments.nodes.len() as u64;
        let mut detail = serde_json::to_value(to_summary(&issue.issue, comment_count))
            .map_err(|cause| failed("getIssue", cause.to_string()))?;
        let comments: Vec<_> = issue
            .comments
            .nodes
            .iter()
            .map(|comment| to_comment(comment, viewer))
            .collect();
        let states: Vec<_> = in_workflow_order(&issue.team.states.nodes)
            .iter()
            .map(to_state)
            .collect();
        let rest = json!({
            "body": issue.description.clone().unwrap_or_default(),
            "viewer": me.as_ref().map(|me| to_actor(me).login),
            "viewerPermissions": VIEWER_PERMISSIONS,
            "states": states,
            "reactions": to_reactions(&issue.reactions, viewer),
            "comments": comments,
            "commentsCursor": if issue.comments.page_info.has_next_page {
                issue.comments.page_info.end_cursor.clone()
            } else {
                None
            },
            "events": to_events(&issue.history.nodes),
            "linkedPullRequests": to_linked_pull_requests(&issue.attachments.nodes),
        });
        if let (Value::Object(detail), Value::Object(rest)) = (&mut detail, rest) {
            detail.extend(rest);
        }
        convert("getIssue", detail)
    }

    async fn comments_page(
        &self,
        input: &IssueCommentsQuery,
    ) -> Result<IssueCommentsPage, IssueTrackerError> {
        let identifier = require_identifier("getComments", &input.target.key)?;
        let page = self
            .linear
            .get_comments(identifier, COMMENTS_PAGE as u32, input.cursor.clone())
            .await?;
        let viewer = if page
            .nodes
            .iter()
            .any(|comment| !comment.reactions.is_empty())
        {
            self.viewer_id().await
        } else {
            None
        };
        Ok(IssueCommentsPage {
            comments: page
                .nodes
                .iter()
                .map(|comment| convert("getComments", to_comment(comment, viewer.as_deref())))
                .collect::<Result<_, _>>()?,
            next_cursor: page.next_cursor,
        })
    }

    async fn create_issue(
        &self,
        input: &IssueCreateQuery,
    ) -> Result<IssueCreateResult, IssueTrackerError> {
        let scope = self.require_team("create", &input.target.scope).await?;
        let labels = label_ids("create", &scope, &input.labels)?;
        let assignee = assignee_id("create", &scope, &input.assignees)?;
        let mut issue = json!({
            "teamId": scope.team.id,
            "title": input.title,
            "description": input.body,
            "labelIds": labels,
        });
        if let Some(assignee) = assignee {
            issue["assigneeId"] = Value::String(assignee);
        }
        let created = self.linear.create_issue(issue).await?;
        Ok(IssueCreateResult {
            key: created.identifier.clone(),
            display_key: created.identifier,
            url: created.url,
        })
    }

    async fn add_comment(&self, input: &IssueCommentQuery) -> Result<(), IssueTrackerError> {
        let issue = self.require_team_issue("comment", &input.target).await?;
        self.linear
            .create_comment(json!({ "issueId": issue.issue.id, "body": input.body }))
            .await
    }

    async fn update_issue(&self, input: &IssueUpdateQuery) -> Result<(), IssueTrackerError> {
        let issue = self.require_team_issue("update", &input.target).await?;
        let scope = if input.labels.is_some() || input.assignees.is_some() {
            Some(self.require_team("update", &input.target.scope).await?)
        } else {
            None
        };
        let mut changes = Map::new();
        if let Some(title) = &input.title {
            changes.insert("title".to_string(), json!(title));
        }
        if let Some(body) = &input.body {
            changes.insert("description".to_string(), json!(body));
        }
        if let Some(scope) = &scope {
            if let Some(labels) = &input.labels {
                changes.insert(
                    "labelIds".to_string(),
                    json!(label_ids("update", scope, labels)?),
                );
            }
            if let Some(assignees) = &input.assignees {
                changes.insert(
                    "assigneeId".to_string(),
                    json!(assignee_id("update", scope, assignees)?),
                );
            }
        }
        self.linear
            .update_issue(issue.issue.identifier, Value::Object(changes))
            .await
    }

    async fn move_issue(&self, input: &IssueSetStateQuery) -> Result<(), IssueTrackerError> {
        let issue = self.require_team_issue("setState", &input.target).await?;
        let scope = self.require_team("setState", &input.target.scope).await?;
        let Some(wanted) = scope
            .team
            .states
            .nodes
            .iter()
            .find(|state| state.name == input.state)
        else {
            return Err(failed(
                "setState",
                format!("This team's workflow has no \"{}\" state.", input.state),
            ));
        };
        self.linear
            .update_issue(issue.issue.identifier, json!({ "stateId": wanted.id }))
            .await
    }

    async fn react(&self, input: &IssueReactionQuery) -> Result<(), IssueTrackerError> {
        let issue = self
            .require_team_issue("setReaction", &input.target)
            .await?;
        let content: String = convert("setReaction", input.content)?;
        let Some((_, emoji)) = EMOJI_BY_CONTENT.iter().find(|(known, _)| *known == content) else {
            return Err(failed("setReaction", content));
        };
        let (issue_id, comment_id) = match &input.subject_id {
            None => (Some(issue.issue.id.clone()), None),
            Some(subject) => (None, Some(subject.clone())),
        };
        // Comment ids are global: prove the comment belongs to this issue before writing.
        let subject = if input.subject_id.is_none() && input.reacted {
            None
        } else {
            Some(
                self.linear
                    .list_reactions(issue_id.clone(), comment_id.clone())
                    .await?,
            )
        };
        if subject
            .as_ref()
            .is_some_and(|subject| subject.issue_id.as_ref() != Some(&issue.issue.id))
        {
            return Err(failed(
                "setReaction",
                "The comment does not belong to the selected issue.".to_string(),
            ));
        }
        let Some(subject) = subject.filter(|_| !input.reacted) else {
            return self
                .linear
                .create_reaction(issue_id, comment_id, (*emoji).to_string())
                .await;
        };
        let viewer = self.viewer_id().await;
        let own = subject.reactions.into_iter().find(|reaction| {
            content_by_emoji(&reaction.emoji) == Some(content.as_str())
                && reaction
                    .user
                    .as_ref()
                    .is_some_and(|user| Some(&user.id) == viewer.as_ref())
        });
        if let Some(own) = own {
            self.linear.delete_reaction(own.id).await?;
        }
        Ok(())
    }

    async fn templates(
        &self,
        input: &IssueScopeTarget,
    ) -> Result<IssueTemplateList, IssueTrackerError> {
        let scope = self.require_team("listTemplates", &input.scope).await?;
        let label_names: HashMap<String, String> = scope
            .team
            .labels
            .nodes
            .iter()
            .chain(&scope.workspace_labels)
            .map(|label| (label.id.clone(), label.name.clone()))
            .collect();
        let mut templates = Vec::new();
        let mut external = Vec::new();
        for template in &scope.team.templates.nodes {
            if template.template_type != "issue" {
                continue;
            }
            match to_template(template, &scope.team.key, &label_names) {
                TemplateOffer::Template(offer) => {
                    templates.push(convert("listTemplates", offer)?);
                }
                TemplateOffer::Link(link) => external.push(convert("listTemplates", link)?),
            }
        }
        Ok(IssueTemplateList {
            templates,
            external_templates: Some(external),
            blank_issues_enabled: true,
        })
    }

    async fn candidates(
        &self,
        input: &IssueScopeTarget,
    ) -> Result<IssueCandidates, IssueTrackerError> {
        let scope = self.require_team("listCandidates", &input.scope).await?;
        Ok(IssueCandidates {
            labels: scope
                .team
                .labels
                .nodes
                .iter()
                .chain(&scope.workspace_labels)
                .map(|label| IssueLabelCandidate {
                    name: label.name.clone(),
                    color: Some(label.color.clone()),
                    description: label.description.clone(),
                })
                .collect(),
            assignees: scope
                .team
                .members
                .nodes
                .iter()
                .map(|user| {
                    Ok(IssueAssigneeCandidate {
                        actor: convert("listCandidates", to_actor(user))?,
                        id: user.id.clone(),
                    })
                })
                .collect::<Result<_, IssueTrackerError>>()?,
            truncated: scope.truncated,
        })
    }
}

impl IssueTrackerApi for LinearIssueTracker {
    fn kind(&self) -> &IssueTrackerKind {
        &self.kind
    }

    fn capabilities(&self) -> &IssueCapabilities {
        &self.capabilities
    }

    fn standalone(&self) -> Option<&StandaloneIssueTrackerDescriptor> {
        Some(&self.standalone)
    }

    // The id, not the display name: it is what the involvement filters compare against.
    fn get_viewer<'a>(
        &'a self,
        _cwd: &'a str,
        _host: &'a str,
    ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
        Box::pin(async move {
            let data = self.linear.viewer(None).await?;
            Ok(to_actor(&data.viewer).login)
        })
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
        Box::pin(self.list_issues_page(input))
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
        Box::pin(self.issue_detail(input))
    }

    fn get_comments<'a>(
        &'a self,
        input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
        Box::pin(self.comments_page(input))
    }

    fn create<'a>(
        &'a self,
        input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Result<IssueCreateResult, IssueTrackerError>>> {
        Some(Box::pin(self.create_issue(input)))
    }

    fn comment<'a>(
        &'a self,
        input: &'a IssueCommentQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.add_comment(input)))
    }

    fn update<'a>(
        &'a self,
        input: &'a IssueUpdateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.update_issue(input)))
    }

    fn set_state<'a>(
        &'a self,
        input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.move_issue(input)))
    }

    fn set_reaction<'a>(
        &'a self,
        input: &'a IssueReactionQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        Some(Box::pin(self.react(input)))
    }

    fn list_templates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueTemplateList, IssueTrackerError>>> {
        Some(Box::pin(self.templates(input)))
    }

    fn list_candidates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueCandidates, IssueTrackerError>>> {
        Some(Box::pin(self.candidates(input)))
    }
}

impl StandaloneIssueTrackerApi for LinearIssueTracker {
    fn parse_issue_url(&self, url: &str, _base_url: Option<&str>) -> Option<ParsedIssueUrl> {
        parse_linear_issue_url(url).and_then(|parsed| serde_json::from_value(parsed).ok())
    }

    fn probe_credential<'a>(
        &'a self,
        token: &'a str,
        _base_url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<IssueTrackerProbeResult, IssueTrackerError>> {
        Box::pin(async move {
            let data = self.linear.viewer(Some(token.to_string())).await?;
            Ok(IssueTrackerProbeResult {
                account: user_name(&data.viewer),
                host: None,
                base_url: None,
                workspace: Some(data.workspace),
                scopes: data
                    .teams
                    .into_iter()
                    .map(|team| IssueTrackerScope {
                        key: team.key,
                        name: team.name,
                    })
                    .collect(),
            })
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::forge::issue_tracker_linear::server_linear_api::{
        DEFAULT_API_URL, LinearApiConfig, LinearApiLive, LinearHttp, LinearHttpResponse,
    };
    use crate::forge::source_control_core::server_issue_tracker_host::{
        IssueTrackerHost, IssueTrackerHostCredentials,
    };
    use crate::server_issue_tracker::{IssueReactionContent, IssueStateCategory};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    fn user(id: &str, name: &str) -> Value {
        json!({
            "id": id,
            "name": name,
            "displayName": name,
            "email": format!("{name}@acme.test"),
            "avatarUrl": null,
        })
    }

    fn julius() -> Value {
        user("usr_julius", "julius")
    }

    fn theo() -> Value {
        user("usr_theo", "theo")
    }

    fn state(name: &str, state_type: &str, position: u32) -> Value {
        json!({
            "id": format!("st_{}", name.to_lowercase().replace(' ', "-")),
            "name": name,
            "type": state_type,
            "position": position,
        })
    }

    fn issue(identifier: &str, overrides: Value) -> Value {
        let (team, number) = identifier.split_once('-').unwrap();
        let mut issue = json!({
            "id": format!("iss_{identifier}"),
            "identifier": identifier,
            "number": number.parse::<u32>().unwrap(),
            "title": format!("Issue {identifier}"),
            "url": format!("https://linear.app/acme/issue/{identifier}"),
            "description": "body",
            "createdAt": "2026-07-01T00:00:00.000Z",
            "updatedAt": "2026-07-02T00:00:00.000Z",
            "completedAt": null,
            "canceledAt": null,
            "state": state("In Progress", "started", 0),
            "team": { "key": team, "states": { "nodes": [
                state("Canceled", "canceled", 3),
                state("Done", "completed", 2),
                state("In Progress", "started", 1),
                state("Todo", "unstarted", 0),
            ] } },
            "creator": julius(),
            "botActor": null,
            "assignee": theo(),
            "labels": { "nodes": [{ "id": "lbl_bug", "name": "Bug", "color": "#f00" }] },
        });
        for (key, value) in overrides.as_object().unwrap() {
            issue[key] = value.clone();
        }
        issue
    }

    fn bare_detail(identifier: &str) -> Value {
        issue(
            identifier,
            json!({
                "comments": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                "reactions": [],
                "attachments": { "nodes": [] },
                "history": { "nodes": [] },
            }),
        )
    }

    fn viewer_answer() -> Value {
        json!({ "viewer": julius(), "organization": { "urlKey": "acme" }, "teams": { "nodes": [] } })
    }

    type Requests = Arc<Mutex<Vec<(String, String, String)>>>;

    fn answered(status: u16, headers: &[(&str, &str)], body: Value) -> LinearHttpResponse {
        let mut all = HashMap::from([("content-type".to_string(), "application/json".to_string())]);
        for (name, value) in headers {
            all.insert((*name).to_string(), (*value).to_string());
        }
        LinearHttpResponse {
            status,
            headers: all,
            body: body.to_string(),
        }
    }

    fn data(value: Value) -> LinearHttpResponse {
        answered(200, &[], json!({ "data": value }))
    }

    fn unanswered(operation: &str) -> LinearHttpResponse {
        answered(
            400,
            &[],
            json!({ "errors": [{ "message": format!("No answer for {operation}") }] }),
        )
    }

    fn tracker_over(http: LinearHttp, stored: Option<&'static str>) -> LinearIssueTracker {
        let host = IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(move |_| async move {
                Ok(stored.map(str::to_string))
            }),
        };
        let config = LinearApiConfig {
            api_url: DEFAULT_API_URL.to_string(),
        };
        make(Arc::new(LinearApiLive::new(config, host, http))).unwrap()
    }

    /// Answers each GraphQL document by its operation name, the way Linear would.
    fn fake_linear<F>(answer: F, stored: Option<&'static str>) -> (LinearIssueTracker, Requests)
    where
        F: Fn(&str, &Value) -> LinearHttpResponse + Send + Sync + 'static,
    {
        let requests = Requests::default();
        let record = Arc::clone(&requests);
        let http: LinearHttp = Arc::new(move |request| {
            let query = request.body["query"].as_str().unwrap().to_string();
            let operation = query.split([' ', '(', '{']).nth(1).unwrap().to_string();
            record
                .lock()
                .unwrap()
                .push((request.authorization.clone(), operation.clone(), query));
            let response = answer(&operation, &request.body["variables"]);
            Box::pin(async move { Ok(response) })
        });
        (tracker_over(http, stored), requests)
    }

    fn scope_target(scope: &str) -> IssueScopeTarget {
        IssueScopeTarget {
            cwd: "/w/web".to_string(),
            host: "linear.app".to_string(),
            scope: scope.to_string(),
        }
    }

    fn target(key: &str) -> IssueTarget {
        IssueTarget {
            cwd: "/w/web".to_string(),
            host: "linear.app".to_string(),
            scope: "ENG".to_string(),
            key: key.to_string(),
        }
    }

    fn list_query(scope: &str) -> IssueListQuery {
        IssueListQuery {
            target: scope_target(scope),
            involvement: IssueInvolvementFilter::All,
            state: IssueListState::Open,
            limit: 50,
            query: None,
            labels: None,
            assignee: None,
            sort: IssueListSort::Updated,
            cursor: None,
            refresh: None,
        }
    }

    fn empty_page() -> Value {
        json!({ "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } })
    }

    #[tokio::test]
    async fn matches_an_issue_number_only_in_the_team_it_names() {
        let numbers = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&numbers);
        let (api, _) = fake_linear(
            move |operation, variables| {
                assert_eq!(operation, "T3Issues");
                let number = variables["filter"]["or"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find_map(|clause| clause["number"]["eq"].as_u64());
                seen.lock().unwrap().push(number);
                data(json!({ "issues": empty_page() }))
            },
            Some("lin_api_stored"),
        );
        for (scope, query) in [
            (" eng ", "eng-42"),
            ("OTHER", "ENG-42"),
            ("OTHER", "42"),
            ("OTHER", "#42"),
        ] {
            let input = IssueListQuery {
                query: Some(query.to_string()),
                state: IssueListState::All,
                ..list_query(scope)
            };
            api.list_issues(&input).await.unwrap();
        }
        assert_eq!(
            *numbers.lock().unwrap(),
            [Some(42), None, Some(42), Some(42)]
        );
    }

    struct SetOnDrop(Arc<AtomicBool>);

    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn cancels_the_viewer_read_when_the_issue_is_missing() {
        let started = Arc::new(Notify::new());
        let canceled = Arc::new(AtomicBool::new(false));
        let (viewer_started, viewer_canceled) = (Arc::clone(&started), Arc::clone(&canceled));
        let http: LinearHttp = Arc::new(move |request| {
            let viewer = request.body["query"].as_str().unwrap().contains("T3Viewer");
            let started = Arc::clone(&viewer_started);
            let canceled = Arc::clone(&viewer_canceled);
            Box::pin(async move {
                if viewer {
                    let _canceled = SetOnDrop(canceled);
                    started.notify_one();
                    return std::future::pending().await;
                }
                started.notified().await;
                Ok(answered(
                    200,
                    &[],
                    json!({ "errors": [{ "message": "Issue not found" }] }),
                ))
            })
        });
        let api = tracker_over(http, Some("lin_api_stored"));
        let error = api.get_issue(&target("ENG-1")).await.unwrap_err();
        assert_eq!(error.reason, IssueTrackerErrorReason::NotFound);
        assert!(canceled.load(Ordering::SeqCst));
    }

    #[test]
    fn parses_linear_issue_links_with_their_workspace_and_team() {
        let (api, _) = fake_linear(|operation, _| unanswered(operation), None);
        for suffix in ["", "/issue-title", "/old-title?view=all#comment"] {
            let parsed = api
                .parse_issue_url(
                    &format!("https://linear.app/acme/issue/ENG-1{suffix}"),
                    None,
                )
                .unwrap();
            assert_eq!(
                serde_json::to_value(parsed).unwrap(),
                json!({ "host": "linear.app", "workspace": "acme", "scope": "ENG", "key": "ENG-1" })
            );
        }
        let other = api
            .parse_issue_url("https://linear.app/other-workspace/issue/ENG-1", None)
            .unwrap();
        assert_eq!(other.workspace, "other-workspace");
        for url in [
            "http://linear.app/acme/issue/ENG-1",
            "https://example.com/acme/issue/ENG-1",
            "https://linear.app.example.com/acme/issue/ENG-1",
            "https://linear.app:444/acme/issue/ENG-1",
            "https://linear.app/acme/team/ENG-1",
            "https://linear.app//issue/ENG-1",
            "https://linear.app/acme/issue/",
            "https://linear.app/acme/issue/ENG-0",
            "https://linear.app/acme/issue/eng-1",
            "https://linear.app/acme/issue/ENG-1extra",
        ] {
            assert_eq!(api.parse_issue_url(url, None), None, "{url}");
        }
    }

    #[tokio::test]
    async fn lists_a_teams_issues_as_summaries_keyed_by_identifier() {
        let (api, requests) = fake_linear(
            |operation, variables| match operation {
                "T3Viewer" => data(viewer_answer()),
                "T3Issues" => {
                    let filter = &variables["filter"];
                    assert_eq!(filter["team"], json!({ "key": { "eq": "ENG" } }));
                    assert_eq!(
                        filter["state"],
                        json!({ "type": { "nin": ["completed", "canceled", "duplicate"] } })
                    );
                    // "Assigned to me" survives an assignee filter: both must hold.
                    assert_eq!(
                        filter["assignee"],
                        json!({ "displayName": { "eq": "julius" } })
                    );
                    assert_eq!(
                        filter["and"],
                        json!([
                            { "assignee": { "displayName": { "eq": "theo" } } },
                            { "labels": { "some": { "name": { "eq": "Bug" } } } },
                        ])
                    );
                    assert_eq!(variables["orderBy"], "createdAt");
                    data(json!({ "issues": {
                        "nodes": [
                            issue("ENG-2", json!({
                                "state": state("Done", "completed", 0),
                                "completedAt": "2026-07-03T00:00:00.000Z",
                            })),
                            issue("ENG-1", json!({})),
                        ],
                        "pageInfo": { "hasNextPage": true, "endCursor": "cur_2" },
                    } }))
                }
                _ => unanswered(operation),
            },
            Some("lin_api_stored"),
        );
        assert_eq!(api.kind().as_str(), "linear");
        let standalone = api.standalone().unwrap();
        assert_eq!(standalone.host, "linear.app");
        assert_eq!(standalone.scope_noun, "team");

        let input = IssueListQuery {
            involvement: IssueInvolvementFilter::Assigned {
                viewer: "julius".to_string(),
            },
            labels: Some(vec!["Bug".to_string()]),
            assignee: Some("theo".to_string()),
            sort: IssueListSort::Created,
            ..list_query("ENG")
        };
        let page = api.list_issues(&input).await.unwrap();
        assert_eq!(page.next_cursor.as_deref(), Some("cur_2"));
        let rows: Vec<Value> = page
            .items
            .iter()
            .map(|item| json!([item.key, item.display_key, item.state]))
            .collect();
        assert_eq!(
            rows,
            [
                json!(["ENG-2", "ENG-2", { "category": "closed", "name": "Done", "closeReason": "completed" }]),
                json!(["ENG-1", "ENG-1", { "category": "open", "name": "In Progress" }]),
            ]
        );
        // A listing carries no comment totals, whatever the row's position.
        assert_eq!(
            page.items
                .iter()
                .map(|item| item.comment_count)
                .collect::<Vec<_>>(),
            [0, 0]
        );
        let first = &page.items[0];
        assert_eq!(first.closed_at.as_deref(), Some("2026-07-03T00:00:00.000Z"));
        assert_eq!(first.author.as_ref().unwrap().login, "julius");
        assert_eq!(
            first.author.as_ref().unwrap().name.as_deref(),
            Some("julius")
        );
        assert_eq!(first.assignees[0].login, "theo");
        assert_eq!(first.labels[0].name, "Bug");
        assert_eq!(first.labels[0].color.as_deref(), Some("#f00"));
        {
            let requests = requests.lock().unwrap();
            // The stored key goes in as-is, not as a bearer token.
            assert_eq!(
                requests.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                ["lin_api_stored"]
            );
            // Rows never show a body, so the listing leaves descriptions to the detail query.
            let description = regex::Regex::new(r"\bdescription\b").unwrap();
            assert!(!description.is_match(&requests[0].2));
        }

        // Linear's reset header is an absolute time in epoch milliseconds.
        let (limited, _) = fake_linear(
            |_, _| {
                answered(
                    429,
                    &[("x-ratelimit-requests-reset", "4102444800000")],
                    json!({ "errors": [{ "message": "Rate limited" }] }),
                )
            },
            Some("lin_api_stored"),
        );
        let refused = limited.list_issues(&list_query("ENG")).await.unwrap_err();
        assert_eq!(refused.reason, IssueTrackerErrorReason::RateLimited);
        assert_eq!(refused.retry_at, Some(4_102_444_800_000.0));
    }

    #[tokio::test]
    async fn reacts_to_a_comment_only_when_it_belongs_to_the_issue() {
        let created = Arc::new(Mutex::new(Vec::new()));
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let (creates, deletes) = (Arc::clone(&created), Arc::clone(&deleted));
        let (api, _) = fake_linear(
            move |operation, variables| match operation {
                "T3Viewer" => data(viewer_answer()),
                "T3Issue" => {
                    // Linear refuses a page of zero comments.
                    assert!(variables["comments"].as_u64().unwrap() > 0);
                    data(json!({ "issue": bare_detail(variables["id"].as_str().unwrap()) }))
                }
                "T3CommentReactions" => {
                    let id = if variables["id"] == "cmt_own" {
                        "iss_ENG-1"
                    } else {
                        "iss_OPS-9"
                    };
                    data(json!({ "comment": {
                        "issue": { "id": id },
                        "reactions": [{ "id": "r1", "emoji": "+1", "user": julius() }],
                    } }))
                }
                "T3ReactionCreate" => {
                    creates.lock().unwrap().push(variables["input"].clone());
                    data(json!({ "reactionCreate": { "success": true } }))
                }
                "T3ReactionDelete" => {
                    deletes.lock().unwrap().push(variables["id"].clone());
                    data(json!({ "reactionDelete": { "success": true } }))
                }
                _ => unanswered(operation),
            },
            Some("lin_api_stored"),
        );
        let reaction = |subject: &str, reacted: bool| IssueReactionQuery {
            target: target("ENG-1"),
            subject_id: Some(subject.to_string()),
            content: IssueReactionContent::ThumbsUp,
            reacted,
        };
        for reacted in [true, false] {
            let input = reaction("cmt_other", reacted);
            let foreign = api.set_reaction(&input).unwrap().await.unwrap_err();
            assert_eq!(
                foreign.detail,
                "The comment does not belong to the selected issue."
            );
        }
        assert!(created.lock().unwrap().is_empty());
        assert!(deleted.lock().unwrap().is_empty());

        for reacted in [true, false] {
            let input = reaction("cmt_own", reacted);
            api.set_reaction(&input).unwrap().await.unwrap();
        }
        assert_eq!(
            *created.lock().unwrap(),
            [json!({ "commentId": "cmt_own", "emoji": "👍" })]
        );
        assert_eq!(*deleted.lock().unwrap(), [json!("r1")]);
    }

    fn comment(reactions: Value) -> Value {
        json!({
            "id": "cmt_1",
            "body": "hi",
            "createdAt": "2026-07-02T01:00:00.000Z",
            "url": "https://linear.app/acme/issue/ENG-7#comment-cmt_1",
            "user": theo(),
            "botActor": null,
            "reactions": reactions,
        })
    }

    #[tokio::test]
    async fn reads_the_viewer_only_for_comment_pages_with_reactions() {
        let (api, requests) = fake_linear(
            |operation, variables| match operation {
                "T3Comments" => {
                    let reactions = if variables["after"] == "reacted" {
                        json!([{ "id": "r1", "emoji": "+1", "user": julius() }])
                    } else {
                        json!([])
                    };
                    data(json!({ "issue": { "comments": {
                        "nodes": [comment(reactions)],
                        "pageInfo": { "hasNextPage": false, "endCursor": null },
                    } } }))
                }
                "T3Viewer" => data(viewer_answer()),
                _ => unanswered(operation),
            },
            Some("lin_api_stored"),
        );
        let viewer_reads = || {
            requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.1 == "T3Viewer")
                .count()
        };
        let page = |cursor: &str| IssueCommentsQuery {
            target: target("ENG-7"),
            cursor: cursor.to_string(),
        };
        let plain = api.get_comments(&page("plain")).await.unwrap();
        assert_eq!(plain.comments[0].reactions, Some(Vec::new()));
        assert_eq!(viewer_reads(), 0);
        let reacted = api.get_comments(&page("reacted")).await.unwrap();
        assert_eq!(
            serde_json::to_value(&reacted.comments[0].reactions).unwrap(),
            json!([{ "content": "thumbs-up", "count": 1, "actors": [], "viewerHasReacted": true }])
        );
        assert_eq!(viewer_reads(), 1);
    }

    #[tokio::test]
    async fn reads_an_issue_with_everything_hanging_off_it() {
        let (api, _) = fake_linear(
            |operation, _| match operation {
                "T3Viewer" => data(viewer_answer()),
                "T3Issue" => data(json!({ "issue": issue("ENG-7", json!({
                    "comments": {
                        "nodes": [comment(json!([{ "id": "r1", "emoji": "+1", "user": julius() }]))],
                        "pageInfo": { "hasNextPage": true, "endCursor": "cmt_cur" },
                    },
                    "reactions": [
                        { "id": "r2", "emoji": "🚀", "user": theo() },
                        { "id": "r3", "emoji": "rocket", "user": julius() },
                        { "id": "r4", "emoji": "🤷", "user": theo() },
                    ],
                    "attachments": { "nodes": [
                        {
                            "url": "https://github.com/acme/web/pull/12",
                            "title": "Fix it",
                            "sourceType": "github",
                            "metadata": { "status": "merged" },
                        },
                        { "url": "https://example.test/doc", "title": "Doc", "sourceType": null, "metadata": {} },
                    ] },
                    "history": { "nodes": [{
                        "id": "h1",
                        "createdAt": "2026-07-01T01:00:00.000Z",
                        // An integration acted: Linear names it beside an empty user.
                        "actor": null,
                        "botActor": { "name": "GitHub", "userDisplayName": null, "avatarUrl": null },
                        "fromState": state("Todo", "unstarted", 0),
                        "toState": state("Done", "completed", 0),
                        "fromAssignee": null,
                        "toAssignee": julius(),
                        "addedLabels": [{ "id": "lbl_bug", "name": "Bug", "color": "#f00" }],
                        "removedLabels": null,
                        "fromTitle": null,
                        "toTitle": null,
                    }] },
                })) })),
                _ => unanswered(operation),
            },
            Some("lin_api_stored"),
        );
        let detail = api.get_issue(&target("eng-7")).await.unwrap();
        assert_eq!(detail.viewer.as_deref(), Some("julius"));
        assert_eq!(detail.body, "body");
        let probe = api.probe_credential("token", None).await.unwrap();
        assert_eq!(probe.workspace.as_deref(), Some("acme"));
        // The team's own workflow, in Linear's order, with the category each state falls in.
        assert_eq!(
            detail
                .states
                .iter()
                .map(|state| (state.name.as_str(), state.category))
                .collect::<Vec<_>>(),
            [
                ("Todo", IssueStateCategory::Open),
                ("In Progress", IssueStateCategory::Open),
                ("Done", IssueStateCategory::Closed),
                ("Canceled", IssueStateCategory::Closed),
            ]
        );
        assert_eq!(detail.comments_cursor.as_deref(), Some("cmt_cur"));
        assert_eq!(
            serde_json::to_value(&detail.comments[0].reactions).unwrap(),
            json!([{ "content": "thumbs-up", "count": 1, "actors": [], "viewerHasReacted": true }])
        );
        // Grouped per emoji, the viewer left out of the names; an unknown emoji is dropped.
        assert_eq!(
            serde_json::to_value(&detail.reactions).unwrap(),
            json!([{ "content": "rocket", "count": 2, "actors": ["theo"], "viewerHasReacted": true }])
        );
        assert_eq!(
            serde_json::to_value(
                detail
                    .events
                    .iter()
                    .map(|event| (event.kind, event.detail.clone()))
                    .collect::<Vec<_>>()
            )
            .unwrap(),
            json!([
                ["closed", "Done"],
                ["labeled", "Bug"],
                ["assigned", "julius"]
            ])
        );
        assert_eq!(
            serde_json::to_value(&detail.events[0].actor).unwrap(),
            json!({ "isBot": true, "login": "GitHub", "name": "GitHub", "avatarUrl": null })
        );
        assert_eq!(detail.linked_pull_requests.len(), 1);
        let linked = serde_json::to_value(&detail.linked_pull_requests[0]).unwrap();
        assert_eq!(linked["repository"], "acme/web");
        assert_eq!(linked["number"], 12);
        assert_eq!(linked["state"], "merged");

        let missing = api.get_issue(&target("123")).await.unwrap_err();
        assert_eq!(missing.reason, IssueTrackerErrorReason::NotFound);
    }

    fn team_answer() -> Value {
        let no_more = json!({ "hasNextPage": false, "endCursor": null });
        json!({
            "teams": { "nodes": [{
                "id": "team_eng",
                "key": "ENG",
                "name": "Engineering",
                "states": {
                    "nodes": [
                        state("Canceled", "canceled", 3),
                        state("Done", "completed", 2),
                        state("Todo", "unstarted", 1),
                    ],
                    "pageInfo": no_more,
                },
                "labels": { "nodes": [], "pageInfo": no_more },
                "members": { "nodes": [], "pageInfo": no_more },
                "templates": { "nodes": [] },
            }] },
            "issueLabels": { "nodes": [], "pageInfo": no_more },
        })
    }

    #[tokio::test]
    async fn moves_issues_only_with_a_key_and_within_the_team() {
        let updates = Arc::new(Mutex::new(Vec::new()));
        let set_state = |key: &str, name: &str| IssueSetStateQuery {
            target: target(key),
            state: name.to_string(),
        };
        let (api, _) = fake_linear(
            |operation, _| match operation {
                "T3Team" => data(team_answer()),
                _ => unanswered(operation),
            },
            None,
        );
        let input = set_state("ENG-1", "Done");
        let unauthenticated = api.set_state(&input).unwrap().await.unwrap_err();
        assert_eq!(
            unauthenticated.reason,
            IssueTrackerErrorReason::Unauthenticated
        );

        let seen = Arc::clone(&updates);
        let (live, _) = fake_linear(
            move |operation, variables| match operation {
                "T3Team" => data(team_answer()),
                "T3Issue" => {
                    data(json!({ "issue": bare_detail(variables["id"].as_str().unwrap()) }))
                }
                "T3IssueUpdate" => {
                    seen.lock().unwrap().push(variables["input"].clone());
                    data(json!({ "issueUpdate": { "success": true } }))
                }
                _ => unanswered(operation),
            },
            Some("lin_api_stored"),
        );
        // An identifier from another team resolves in Linear, so the team is checked first.
        let input = set_state("OPS-3", "Done");
        let foreign = live.set_state(&input).unwrap().await.unwrap_err();
        assert!(foreign.detail.contains("OPS"));
        // A move names one of the team's own states.
        for name in ["Canceled", "Todo"] {
            let input = set_state("ENG-1", name);
            live.set_state(&input).unwrap().await.unwrap();
        }
        let input = set_state("ENG-1", "closed");
        let unknown = live.set_state(&input).unwrap().await.unwrap_err();
        assert!(unknown.detail.contains("no \"closed\" state"));
        assert_eq!(
            *updates.lock().unwrap(),
            [
                json!({ "stateId": "st_canceled" }),
                json!({ "stateId": "st_todo" }),
            ]
        );
    }
}
