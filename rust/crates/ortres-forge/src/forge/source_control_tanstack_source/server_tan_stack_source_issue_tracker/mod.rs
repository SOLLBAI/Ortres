#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

//! Port of `packages/source-control-tanstack-source/src/server/TanStackSourceIssueTracker.ts`.
//! `make` is `TanStackSourceIssueTracker::make`. The span annotations are not ported.

use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use reqwest::{Method, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::{
    TanStackSourceApi, TanStackSourceApiFailure, TanStackSourceApiRequest,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_hosts::{
    tan_stack_source_host, tan_stack_source_repository_path,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_json::completed_status::{
    iso, pull_url, to_actor,
};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_listing::{
    ListedRow, Listed, read_merged,
};
use crate::forge::source_control_tanstack_source::shared_definition::KIND;
use crate::server_issue_tracker::{
    IssueActor, IssueAssigneeCandidate, IssueCandidates, IssueCapabilities, IssueComment,
    IssueCommentQuery, IssueCommentsPage, IssueCommentsQuery, IssueCreateQuery, IssueCreateResult,
    IssueEvent, IssueEventKind, IssueInvolvement, IssueInvolvementFilter, IssueLabel, IssueLabelCandidate,
    IssueLinkedPullRequest, IssueListQuery, IssueListState, IssueScopeTarget, IssueSetStateQuery,
    IssueState, IssueStateCategory, IssueTarget, IssueTrackerApi, IssueTrackerError,
    IssueTrackerErrorReason, IssueTrackerKind, IssueUpdateQuery, IssueViewerPermissions,
    PullRequestState, TrackerIssueDetail, TrackerIssuePage, TrackerIssueSummary,
};

type Outcome<A> = Result<A, IssueTrackerError>;

static TRACKER_KIND: LazyLock<IssueTrackerKind> =
    LazyLock::new(|| IssueTrackerKind(KIND.to_owned()));

const CAPABILITIES: IssueCapabilities = IssueCapabilities {
    create: true,
    edit: true,
    comment: true,
    labels: true,
    assignees: true,
    // Source documents no REST route for reactions.
    reactions: false,
    templates: false,
    linked_pull_requests: true,
    events: true,
    search: true,
};

const PAGE_LIMIT: usize = 5;

fn open_state() -> IssueState {
    IssueState {
        category: IssueStateCategory::Open,
        name: "Open".to_owned(),
        close_reason: None,
    }
}

fn closed_state() -> IssueState {
    IssueState {
        category: IssueStateCategory::Closed,
        name: "Closed".to_owned(),
        close_reason: None,
    }
}

/// `EVENT_KINDS`.
fn event_kind(event: &str) -> Option<IssueEventKind> {
    Some(match event {
        "closed" => IssueEventKind::Closed,
        "reopened" => IssueEventKind::Reopened,
        "labeled" => IssueEventKind::Labeled,
        "unlabeled" => IssueEventKind::Unlabeled,
        "assigned" => IssueEventKind::Assigned,
        "unassigned" => IssueEventKind::Unassigned,
        "renamed" => IssueEventKind::Renamed,
        "linked_from" | "referenced" => IssueEventKind::Referenced,
        _ => return None,
    })
}

/// `Schema.optional` without `NullOr`: the key may be missing but not `null`.
fn not_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Assignee {
    Login(String),
    User { username: String },
}

impl Assignee {
    fn login(&self) -> &str {
        match self {
            Self::Login(login) => login,
            Self::User { username } => username,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueRow {
    number: i64,
    title: String,
    state: String,
    #[serde(deserialize_with = "Option::deserialize")]
    author: Option<String>,
    #[serde(default, deserialize_with = "not_null")]
    labels: Option<Vec<String>>,
    #[serde(default, deserialize_with = "not_null")]
    assignees: Option<Vec<Assignee>>,
    #[serde(default, deserialize_with = "not_null")]
    comments: Option<i64>,
    created_at: f64,
    #[serde(default, deserialize_with = "not_null")]
    moderation: Option<String>,
}

impl Listed for IssueRow {
    fn listed(&self) -> ListedRow {
        ListedRow {
            created_at: self.created_at as u64,
            number: u64::try_from(self.number).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct IssueRows {
    items: Vec<IssueRow>,
    #[serde(deserialize_with = "Option::deserialize")]
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TimelineEntry {
    #[serde(default, deserialize_with = "not_null")]
    id: Option<i64>,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default, deserialize_with = "not_null")]
    event: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    actor: Option<String>,
    at: f64,
    #[serde(default, deserialize_with = "not_null")]
    moderation: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FixedBy {
    number: i64,
    title: String,
    state: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueDetail {
    #[serde(flatten)]
    row: IssueRow,
    #[serde(default, deserialize_with = "not_null")]
    kind: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    body: Option<String>,
    #[serde(default, deserialize_with = "not_null")]
    locked: Option<bool>,
    timeline: Vec<TimelineEntry>,
    #[serde(deserialize_with = "Option::deserialize")]
    next: Option<String>,
    #[serde(default, deserialize_with = "not_null")]
    fixed_by: Option<Vec<FixedBy>>,
}

#[derive(Debug, Deserialize)]
struct Created {
    number: i64,
}

/// `Json.SourceUser`.
#[derive(Debug, Deserialize)]
struct SourceUser {
    username: String,
}

/// One row of `Json.SourceLabels`.
#[derive(Debug, Deserialize)]
struct SourceLabel {
    name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    color: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

fn issue_url(host: &str, scope: &str, number: &str) -> String {
    format!("https://{host}/@{scope}/issues/{number}")
}

fn pull_state(state: &str) -> PullRequestState {
    match state {
        "merged" => PullRequestState::Merged,
        "closed" => PullRequestState::Closed,
        _ => PullRequestState::Open,
    }
}

/// `new URLSearchParams(params)`.
fn search_params(params: &[(&str, &str)]) -> String {
    let url = Url::parse_with_params("https://localhost/", params);
    url.ok()
        .and_then(|url| url.query().map(str::to_owned))
        .unwrap_or_default()
}

fn failure(operation: &str, detail: &str, cause: Option<String>) -> IssueTrackerError {
    IssueTrackerError {
        tracker: TRACKER_KIND.clone(),
        operation: operation.to_owned(),
        reason: IssueTrackerErrorReason::Failed,
        detail: detail.to_owned(),
        retry_at: None,
        cause,
    }
}

fn unreadable(operation: &str, cause: String) -> IssueTrackerError {
    failure(
        operation,
        "TanStack Source returned an unreadable response.",
        Some(cause),
    )
}

/// The repository's API path.
fn base(operation: &str, host: &str, scope: &str) -> Outcome<String> {
    tan_stack_source_host(host)
        .and_then(|_| tan_stack_source_repository_path(scope))
        .map(|repository| format!("/repos/{repository}"))
        .ok_or_else(|| {
            failure(
                operation,
                "TanStack Source issues live in owner/name repositories.",
                None,
            )
        })
}

/// The key is checked here because it becomes a path segment of the request.
fn issue_path(operation: &str, input: &IssueTarget) -> Outcome<String> {
    let number = !input.key.is_empty()
        && !input.key.starts_with('0')
        && input.key.bytes().all(|byte| byte.is_ascii_digit());
    if !number {
        return Err(failure(
            operation,
            "TanStack Source issue keys are numbers.",
            None,
        ));
    }
    let path = base(operation, &input.host, &input.scope)?;
    Ok(format!("{path}/issues/{}", input.key))
}

fn date(operation: &str, millis: f64) -> Outcome<String> {
    iso(millis).ok_or_else(|| unreadable(operation, format!("invalid time {millis}")))
}

fn issue_actor(login: Option<&str>, host: &str) -> Option<IssueActor> {
    to_actor(login, host).map(|actor| IssueActor {
        is_bot: actor.is_bot,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    })
}

fn count(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

fn to_summary(
    operation: &str,
    issue: &IssueRow,
    host: &str,
    scope: &str,
    updated_at: f64,
) -> Outcome<TrackerIssueSummary> {
    let number = issue.number.to_string();
    let title = js_trim(&issue.title);
    Ok(TrackerIssueSummary {
        display_key: format!("#{number}"),
        title: if title.is_empty() {
            format!("#{number}")
        } else {
            title.to_owned()
        },
        url: issue_url(host, scope, &number),
        author: issue_actor(issue.author.as_deref(), host),
        state: if issue.state == "closed" {
            closed_state()
        } else {
            open_state()
        },
        created_at: date(operation, issue.created_at)?,
        updated_at: date(operation, updated_at.max(issue.created_at))?,
        // Source reports no close time.
        closed_at: None,
        assignees: (issue.assignees.iter().flatten())
            .filter_map(|assignee| issue_actor(Some(assignee.login()), host))
            .collect(),
        labels: (issue.labels.iter().flatten())
            .map(|name| IssueLabel {
                name: name.clone(),
                color: None,
                description: None,
            })
            .collect(),
        comment_count: count(issue.comments.unwrap_or(0)),
        key: number,
    })
}

fn visible(moderation: Option<&str>) -> bool {
    moderation.is_none_or(|moderation| moderation == "visible")
}

fn to_conversation(
    operation: &str,
    detail: &IssueDetail,
    input: &IssueTarget,
) -> Outcome<(Vec<IssueComment>, Vec<IssueEvent>)> {
    let mut comments = Vec::new();
    let mut events = Vec::new();
    for (index, entry) in detail.timeline.iter().enumerate() {
        if !visible(entry.moderation.as_deref()) {
            continue;
        }
        if let Some(event) = &entry.event {
            if let Some(kind) = event_kind(event) {
                events.push(IssueEvent {
                    id: format!("{}:{}:{index}", input.key, entry.at),
                    kind,
                    actor: issue_actor(entry.actor.as_deref(), &input.host),
                    created_at: date(operation, entry.at)?,
                    detail: None,
                    reference: None,
                });
            }
            continue;
        }
        let Some(id) = entry.id else {
            continue;
        };
        comments.push(IssueComment {
            id: id.to_string(),
            author: issue_actor(entry.author.as_deref(), &input.host),
            body: entry.comment.clone().unwrap_or_default(),
            created_at: date(operation, entry.at)?,
            url: Some(format!(
                "{}#comment-{id}",
                issue_url(&input.host, &input.scope, &input.key)
            )),
            reactions: None,
        });
    }
    Ok((comments, events))
}

pub struct TanStackSourceIssueTracker {
    api: Arc<TanStackSourceApi>,
}

impl TanStackSourceIssueTracker {
    pub fn make(api: Arc<TanStackSourceApi>) -> Self {
        Self { api }
    }

    async fn send(
        &self,
        operation: &str,
        host: &str,
        method: Option<Method>,
        path: String,
        body: Option<Value>,
    ) -> Outcome<String> {
        let request = TanStackSourceApiRequest {
            host: host.to_owned(),
            operation: operation.to_owned(),
            method,
            path,
            body,
            accept: None,
        };
        self.api.request(request).await.map_err(|error| {
            let cause = serde_json::to_string(&error).ok();
            IssueTrackerError {
                tracker: TRACKER_KIND.clone(),
                operation: operation.to_owned(),
                // A refused write is the request's, not a reason to switch the tracker off.
                reason: match error.reason {
                    TanStackSourceApiFailure::MissingTool => IssueTrackerErrorReason::MissingTool,
                    TanStackSourceApiFailure::Unauthenticated => {
                        IssueTrackerErrorReason::Unauthenticated
                    }
                    TanStackSourceApiFailure::RateLimited => IssueTrackerErrorReason::RateLimited,
                    TanStackSourceApiFailure::NotFound => IssueTrackerErrorReason::NotFound,
                    TanStackSourceApiFailure::Forbidden | TanStackSourceApiFailure::Failed => {
                        IssueTrackerErrorReason::Failed
                    }
                },
                detail: error.detail,
                retry_at: error.retry_at,
                cause,
            }
        })
    }

    async fn read<T: DeserializeOwned>(
        &self,
        operation: &str,
        host: &str,
        path: String,
    ) -> Outcome<T> {
        let raw = self.send(operation, host, None, path, None).await?;
        serde_json::from_str(&raw).map_err(|cause| unreadable(operation, cause.to_string()))
    }

    async fn write(
        &self,
        operation: &str,
        host: &str,
        method: Method,
        path: String,
        body: Value,
    ) -> Outcome<()> {
        self.send(operation, host, Some(method), path, Some(body))
            .await
            .map(drop)
    }

    async fn viewer(&self, host: &str) -> Outcome<String> {
        let user: SourceUser = self.read("getViewer", host, "/user".to_owned()).await?;
        Ok(user.username)
    }

    async fn list(&self, input: &IssueListQuery) -> Outcome<TrackerIssuePage> {
        const OPERATION: &str = "listIssues";
        let at = &input.target;
        let path = base(OPERATION, &at.host, &at.scope)?;
        let involvement = input.involvement.involvement();
        let mut query: Vec<(&str, &str)> = Vec::new();
        let text = input.query.as_deref().map_or("", js_trim);
        if !text.is_empty() {
            query.push(("query", text));
        }
        // Source narrows by one label; the rest are matched below.
        let labels = input.labels.as_deref().unwrap_or_default();
        let more_labels = labels.get(1..).unwrap_or_default();
        query.extend(labels.first().map(|label| ("label", label.as_str())));
        // An explicit assignee narrows on Source; being assigned too is checked on the rows.
        match &input.assignee {
            Some(assignee) => query.push(("assignee", assignee)),
            None if involvement == IssueInvolvement::Assigned => query.push(("assignee", "@me")),
            None => {}
        }
        if involvement == IssueInvolvement::Authored {
            query.push(("author", "@me"));
        }
        if involvement == IssueInvolvement::Mentioned {
            query.push(("mention", "@me"));
        }
        let viewer = match &input.involvement {
            IssueInvolvementFilter::All => None,
            IssueInvolvementFilter::Assigned { viewer }
            | IssueInvolvementFilter::Authored { viewer }
            | IssueInvolvementFilter::Mentioned { viewer } => Some(viewer.to_lowercase()),
        };
        let states: &[&str] = match input.state {
            IssueListState::All => &["open", "closed"],
            IssueListState::Open => &["open"],
            IssueListState::Closed => &["closed"],
        };
        let read_page = |state: String, page: Option<String>| {
            let mut params = query.clone();
            params.push(("state", &state));
            params.extend(page.as_deref().map(|page| ("cursor", page)));
            let path = format!("{path}/issues?{}", search_params(&params));
            async move {
                let rows: IssueRows = self.read(OPERATION, &at.host, path).await?;
                Ok::<_, IssueTrackerError>((rows.items, rows.next))
            }
        };
        let keep = |issue: &IssueRow| {
            visible(issue.moderation.as_deref())
                && more_labels
                    .iter()
                    .all(|name| issue.labels.iter().flatten().any(|label| label == name))
                && (involvement != IssueInvolvement::Assigned
                    || input.assignee.is_none()
                    || (issue.assignees.iter().flatten())
                        .any(|assignee| Some(assignee.login().to_lowercase()) == viewer))
        };
        let limit = usize::try_from(input.limit).unwrap_or(usize::MAX).max(1);
        let (items, next_cursor) = read_merged(
            states,
            input.cursor.as_deref(),
            limit,
            PAGE_LIMIT,
            read_page,
            keep,
        )
        .await?;
        let items = items
            .iter()
            .map(|issue| to_summary(OPERATION, issue, &at.host, &at.scope, issue.created_at))
            .collect::<Outcome<_>>()?;
        Ok(TrackerIssuePage { items, next_cursor })
    }

    async fn read_detail(&self, operation: &str, input: &IssueTarget) -> Outcome<IssueDetail> {
        let path = issue_path(operation, input)?;
        self.read(operation, &input.host, path).await
    }

    async fn detail(&self, input: &IssueTarget) -> Outcome<TrackerIssueDetail> {
        const OPERATION: &str = "getIssue";
        let (detail, viewer) = futures::try_join!(self.read_detail(OPERATION, input), async {
            Ok(self.viewer(&input.host).await.ok())
        })?;
        if detail.kind.as_deref() == Some("pull") {
            return Err(failure(
                OPERATION,
                &format!("#{} is a pull request, not an issue.", input.key),
                None,
            ));
        }
        let (comments, events) = to_conversation(OPERATION, &detail, input)?;
        let latest = (detail.timeline.iter()).fold(0_f64, |newest, entry| newest.max(entry.at));
        let mut summary = to_summary(OPERATION, &detail.row, &input.host, &input.scope, latest)?;
        summary.comment_count = match detail.row.comments {
            Some(total) => count(total),
            None => u32::try_from(comments.len()).unwrap_or(u32::MAX),
        };
        let signed_in = viewer.is_some();
        let linked_pull_requests = (detail.fixed_by.iter().flatten())
            .map(|pull| {
                let number = u32::try_from(pull.number)
                    .map_err(|cause| unreadable(OPERATION, cause.to_string()))?;
                let title = js_trim(&pull.title);
                Ok(IssueLinkedPullRequest {
                    repository: input.scope.clone(),
                    number,
                    title: if title.is_empty() {
                        format!("#{number}")
                    } else {
                        title.to_owned()
                    },
                    url: pull_url(&input.host, &input.scope, pull.number),
                    state: pull_state(&pull.state),
                    is_draft: false,
                    closes_issue: true,
                })
            })
            .collect::<Outcome<_>>()?;
        Ok(TrackerIssueDetail {
            summary,
            body: detail.body.unwrap_or_default(),
            viewer,
            viewer_permissions: IssueViewerPermissions {
                set_state: signed_in,
                comment: signed_in && detail.locked != Some(true),
                edit: signed_in,
                labels: signed_in,
                assignees: signed_in,
            },
            states: vec![open_state(), closed_state()],
            reactions: None,
            comments,
            comments_cursor: detail.next,
            events,
            linked_pull_requests,
        })
    }

    async fn comments_page(&self, input: &IssueCommentsQuery) -> Outcome<IssueCommentsPage> {
        const OPERATION: &str = "getComments";
        let at = &input.target;
        let path = issue_path(OPERATION, at)?;
        let path = format!("{path}?{}", search_params(&[("cursor", &input.cursor)]));
        let detail: IssueDetail = self.read(OPERATION, &at.host, path).await?;
        let (comments, _) = to_conversation(OPERATION, &detail, at)?;
        Ok(IssueCommentsPage {
            comments,
            next_cursor: detail.next,
        })
    }

    /// `create`.
    async fn file(&self, input: &IssueCreateQuery) -> Outcome<IssueCreateResult> {
        const OPERATION: &str = "create";
        let at = &input.target;
        let path = base(OPERATION, &at.host, &at.scope)?;
        let mut body = Map::from_iter([("title".to_owned(), json!(input.title))]);
        if !js_trim(&input.body).is_empty() {
            body.insert("body".to_owned(), json!(input.body));
        }
        let raw = self
            .send(
                OPERATION,
                &at.host,
                Some(Method::POST),
                format!("{path}/issues"),
                Some(body.into()),
            )
            .await?;
        let created: Created =
            serde_json::from_str(&raw).map_err(|cause| unreadable(OPERATION, cause.to_string()))?;
        let key = created.number.to_string();
        // Source takes labels and assignees on their own routes.
        if !input.labels.is_empty() {
            let path = format!("{path}/issues/{key}/labels");
            let body = json!({ "labels": input.labels });
            self.write(OPERATION, &at.host, Method::PUT, path, body)
                .await?;
        }
        if !input.assignees.is_empty() {
            let path = format!("{path}/issues/{key}/assignees");
            let body = json!({ "assignees": input.assignees });
            self.write(OPERATION, &at.host, Method::PUT, path, body)
                .await?;
        }
        Ok(IssueCreateResult {
            display_key: format!("#{key}"),
            url: issue_url(&at.host, &at.scope, &key),
            key,
        })
    }

    async fn post_comment(&self, input: &IssueCommentQuery) -> Outcome<()> {
        const OPERATION: &str = "comment";
        let at = &input.target;
        let path = format!("{}/comments", issue_path(OPERATION, at)?);
        let body = json!({ "body": input.body });
        self.write(OPERATION, &at.host, Method::POST, path, body)
            .await
    }

    /// `update`.
    async fn rewrite(&self, input: &IssueUpdateQuery) -> Outcome<()> {
        const OPERATION: &str = "update";
        let at = &input.target;
        let path = issue_path(OPERATION, at)?;
        if input.title.is_some() || input.body.is_some() {
            let mut body = Map::new();
            body.extend((input.title.as_ref()).map(|title| ("title".to_owned(), json!(title))));
            body.extend((input.body.as_ref()).map(|body| ("body".to_owned(), json!(body))));
            self.write(
                OPERATION,
                &at.host,
                Method::PATCH,
                path.clone(),
                body.into(),
            )
            .await?;
        }
        if let Some(labels) = &input.labels {
            let path = format!("{path}/labels");
            let body = json!({ "labels": labels });
            self.write(OPERATION, &at.host, Method::PUT, path, body)
                .await?;
        }
        if let Some(assignees) = &input.assignees {
            let path = format!("{path}/assignees");
            let body = json!({ "assignees": assignees });
            self.write(OPERATION, &at.host, Method::PUT, path, body)
                .await?;
        }
        Ok(())
    }

    /// `setState`.
    async fn move_to(&self, input: &IssueSetStateQuery) -> Outcome<()> {
        const OPERATION: &str = "setState";
        let at = &input.target;
        let state = match input.state.as_str() {
            "Open" => "open",
            "Closed" => "closed",
            other => {
                return Err(failure(
                    OPERATION,
                    &format!("TanStack Source issues have no \"{other}\" state."),
                    None,
                ));
            }
        };
        let path = issue_path(OPERATION, at)?;
        let body = json!({ "state": state });
        self.write(OPERATION, &at.host, Method::PATCH, path, body)
            .await
    }

    async fn candidates(&self, input: &IssueScopeTarget) -> Outcome<IssueCandidates> {
        const OPERATION: &str = "listCandidates";
        let path = base(OPERATION, &input.host, &input.scope)?;
        let (labels, viewer) = futures::try_join!(
            self.read::<Vec<SourceLabel>>(OPERATION, &input.host, format!("{path}/labels")),
            async { Ok(self.viewer(&input.host).await.ok()) }
        )?;
        let assignees = issue_actor(viewer.as_deref(), &input.host)
            .map(|actor| IssueAssigneeCandidate {
                id: actor.login.clone(),
                actor,
            })
            .into_iter()
            .collect();
        Ok(IssueCandidates {
            labels: labels
                .into_iter()
                .map(|label| IssueLabelCandidate {
                    name: label.name,
                    color: label.color,
                    description: label.description,
                })
                .collect(),
            // Source lists no collaborators, so only the viewer is offered.
            assignees,
            truncated: true,
        })
    }
}

impl IssueTrackerApi for TanStackSourceIssueTracker {
    fn kind(&self) -> &IssueTrackerKind {
        &TRACKER_KIND
    }

    fn capabilities(&self) -> &IssueCapabilities {
        &CAPABILITIES
    }

    fn get_viewer<'a>(&'a self, _cwd: &'a str, host: &'a str) -> BoxFuture<'a, Outcome<String>> {
        Box::pin(self.viewer(host))
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Outcome<TrackerIssuePage>> {
        Box::pin(self.list(input))
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Outcome<TrackerIssueDetail>> {
        Box::pin(self.detail(input))
    }

    fn get_comments<'a>(
        &'a self,
        input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Outcome<IssueCommentsPage>> {
        Box::pin(self.comments_page(input))
    }

    fn create<'a>(
        &'a self,
        input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Outcome<IssueCreateResult>>> {
        Some(Box::pin(self.file(input)))
    }

    fn comment<'a>(&'a self, input: &'a IssueCommentQuery) -> Option<BoxFuture<'a, Outcome<()>>> {
        Some(Box::pin(self.post_comment(input)))
    }

    fn update<'a>(&'a self, input: &'a IssueUpdateQuery) -> Option<BoxFuture<'a, Outcome<()>>> {
        Some(Box::pin(self.rewrite(input)))
    }

    fn set_state<'a>(
        &'a self,
        input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Outcome<()>>> {
        Some(Box::pin(self.move_to(input)))
    }

    fn list_candidates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Outcome<IssueCandidates>>> {
        Some(Box::pin(self.candidates(input)))
    }
}

#[cfg(test)]
mod tests;
