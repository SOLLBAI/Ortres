//! Port of `packages/source-control-forgejo/src/server/ForgejoIssueTracker.ts`, lines 1-475.
//!
//! Forgejo's issue tracker over `ForgejoCli.api`, which resolves the server and login from the
//! checkout's remote. Issues are read 50 at a time and announced in a `Link` header the CLI
//! surfaces on stderr, so a list cursor keeps the page and the issues already handed out on it.
//! Comments are not paged by the server; their cursor names the oldest comment already shown.
#![allow(dead_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};

use futures::{StreamExt, TryStreamExt};
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::forge::source_control_core::server_pull_request_utils::parse_js_iso_timestamp;
use crate::forge::source_control_forgejo::server_forgejo_cli::{
    ForgejoApiInput, ForgejoCliError, ForgejoRepositoryInput,
};
use crate::server_forgejo_issue_json::{
    ForgejoIssue, ForgejoIssueRepository, ForgejoTimelineEntry, ISSUE_STATES, forgejo_issue,
    forgejo_issue_comment, forgejo_issue_event,
};
use crate::server_forgejo_pull_request_json::{
    ForgejoComment, ForgejoLabel, ForgejoReaction, ForgejoUser, forgejo_reactions,
};
use crate::server_issue_tracker::{
    IssueCapabilities, IssueCommentsPage, IssueInvolvementFilter, IssueLinkedPullRequest,
    IssueListQuery, IssueListSort, IssueListState, IssueReaction, IssueScopeTarget, IssueTarget,
    IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind, IssueViewerPermissions,
    PullRequestState, TrackerIssueDetail, TrackerIssuePage,
};
use crate::server_source_control_host::SourceControlProcessOutput;

pub type ApiFuture =
    Pin<Box<dyn Future<Output = Result<SourceControlProcessOutput, ForgejoCliError>> + Send>>;
/// `ForgejoCli.api`.
pub type Api = Arc<dyn Fn(ForgejoApiInput) -> ApiFuture + Send + Sync>;

mod page;

const KIND: &str = "forgejo";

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

/// Forgejo's own ceiling on a page, which a self-hosted server may lower.
pub(super) const PAGE_SIZE: usize = 50;
/// Keeps the cursor below one host page's worth of keys, and far inside the 4096-char wire cap.
const MAX_CURSOR_KEYS: usize = PAGE_SIZE - 1;
/// How many pages of a listing with no cursor of its own are read before giving up on the rest.
pub(super) const MAX_PAGES: u32 = 10;

static LINK_HEADER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?imR)^link:\s*(.*)$").ok());
static ISSUES_CURSOR: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^([1-9][0-9]{0,6})(?::([0-9]{1,9})(?::([1-9][0-9]{0,14}(?:,[1-9][0-9]{0,14})*))?)?$",
    )
    .ok()
});

/// `INVOLVEMENT_PARAM`, with the viewer it compares against.
fn involvement_param(involvement: &IssueInvolvementFilter) -> Option<(&'static str, &str)> {
    match involvement {
        IssueInvolvementFilter::All => None,
        IssueInvolvementFilter::Assigned { viewer } => Some(("assigned_by", viewer)),
        IssueInvolvementFilter::Authored { viewer } => Some(("created_by", viewer)),
        IssueInvolvementFilter::Mentioned { viewer } => Some(("mentioned_by", viewer)),
    }
}

pub(super) fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `URLSearchParams.toString`.
pub(super) fn search_params(params: &[(&str, String)]) -> String {
    let encode = |value: &str| {
        value
            .bytes()
            .map(|byte| match byte {
                b' ' => "+".to_string(),
                _ if byte.is_ascii_alphanumeric() || b"*-._".contains(&byte) => {
                    (byte as char).to_string()
                }
                _ => format!("%{byte:02X}"),
            })
            .collect::<String>()
    };
    params
        .iter()
        .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `URLSearchParams.set`.
pub(super) fn set_param<'a>(params: &mut Vec<(&'a str, String)>, name: &'a str, value: &str) {
    match params.iter_mut().find(|(existing, _)| *existing == name) {
        Some(param) => param.1 = value.to_string(),
        None => params.push((name, value.to_string())),
    }
}

pub(super) fn repo_path(scope: &str) -> String {
    let segments: Vec<String> = scope.split('/').map(encode_uri_component).collect();
    format!("repos/{}", segments.join("/"))
}

pub(super) fn issue_path(scope: &str, number: u32) -> String {
    format!("{}/issues/{number}", repo_path(scope))
}

/// `/^[1-9]\d*$/`.
fn is_number(key: &str) -> bool {
    !key.starts_with('0') && !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_number(key: &str) -> Option<u32> {
    is_number(key).then(|| key.parse().ok()).flatten()
}

fn parse_page(cursor: Option<&str>) -> Option<u32> {
    let Some(cursor) = cursor else {
        return Some(1);
    };
    (is_number(cursor) && cursor.len() <= 7)
        .then(|| cursor.parse().ok())
        .flatten()
}

/// The oldest comment a page showed; the next page is the comments strictly before it in the
/// server's order (creation time, then id), deleted or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CommentKey {
    at: i64,
    id: i64,
}

pub(super) fn parse_comments_cursor(cursor: &str) -> Option<CommentKey> {
    let (at, id) = cursor.split_once('.')?;
    let valid_at = at == "0"
        || at
            .strip_prefix('-')
            .unwrap_or(at)
            .chars()
            .next()
            .is_some_and(|first| ('1'..='9').contains(&first));
    let digits = |value: &str| {
        value.len() <= 16 && value.chars().all(|character| character.is_ascii_digit())
    };
    if !valid_at || !digits(at.trim_start_matches('-')) {
        return None;
    }
    if !digits(id) || id.starts_with('0') {
        return None;
    }
    let at = at.parse::<i64>().ok()?;
    let id = id.parse::<i64>().ok()?;
    Some(CommentKey { at, id })
}

pub(super) fn comment_key(comment: &ForgejoComment) -> CommentKey {
    let at = parse_js_iso_timestamp(&comment.created_at)
        .map(|timestamp| timestamp.as_millisecond())
        .unwrap_or(0);
    CommentKey { at, id: comment.id }
}

fn is_before(a: CommentKey, b: CommentKey) -> bool {
    a.at < b.at || (a.at == b.at && a.id < b.id)
}

/// `page:rows-before-it` may end with issue keys already returned on this page. A bare page is legacy.
struct IssuesCursor {
    page: u32,
    seen: u64,
    emitted_keys: Vec<String>,
}

fn parse_issues_cursor(cursor: Option<&str>) -> Option<IssuesCursor> {
    let Some(cursor) = cursor else {
        return Some(IssuesCursor {
            page: 1,
            seen: 0,
            emitted_keys: Vec::new(),
        });
    };
    let captures = ISSUES_CURSOR.as_ref()?.captures(cursor)?;
    let page: u32 = captures.get(1)?.as_str().parse().ok()?;
    let seen = match captures.get(2) {
        Some(seen) => seen.as_str().parse::<u64>().ok()?,
        None => u64::from(page.checked_sub(1)?).checked_mul(PAGE_SIZE as u64)?,
    };
    let mut emitted_keys: Vec<String> = Vec::new();
    if let Some(keys) = captures.get(3) {
        for key in keys.as_str().split(',') {
            if emitted_keys.iter().any(|emitted| emitted.as_str() == key) {
                return None;
            }
            emitted_keys.push(key.to_string());
        }
        if emitted_keys.len() > MAX_CURSOR_KEYS {
            return None;
        }
    }
    Some(IssuesCursor {
        page,
        seen,
        emitted_keys,
    })
}

fn reason_for(error: &ForgejoCliError) -> IssueTrackerErrorReason {
    match error.reason.as_deref() {
        Some("missing-cli") => IssueTrackerErrorReason::MissingTool,
        Some("authentication") => IssueTrackerErrorReason::Unauthenticated,
        Some("rate-limit") => IssueTrackerErrorReason::RateLimited,
        Some("not-found") => IssueTrackerErrorReason::NotFound,
        _ => IssueTrackerErrorReason::Failed,
    }
}

/// What the signed-in account may do. Forgejo reports push access on the repository, and an
/// issue's author may edit and close their own; an archived repository takes everything away, and
/// a locked issue takes commenting away from anyone without push.
fn permissions(
    repository: &ForgejoIssueRepository,
    issue: &ForgejoIssue,
    viewer: &str,
) -> IssueViewerPermissions {
    let active = !repository.archived.unwrap_or(false);
    let can_write = repository.permissions.as_ref().is_some_and(|p| p.push);
    let can_edit = can_write || issue.user.as_ref().is_some_and(|user| user.login == viewer);
    IssueViewerPermissions {
        set_state: active && can_edit,
        comment: active && (!issue.is_locked.unwrap_or(false) || can_write),
        edit: active && can_edit,
        labels: active && can_write,
        assignees: active && can_write,
    }
}

pub(super) fn reactions_of(reactions: &[ForgejoReaction], viewer: &str) -> Vec<IssueReaction> {
    forgejo_reactions(reactions, viewer)
        .into_iter()
        .filter_map(|reaction| {
            Some(IssueReaction {
                content: serde_json::from_value(Value::String(reaction.content)).ok()?,
                count: u32::try_from(reaction.count).unwrap_or(u32::MAX),
                actors: reaction.actors,
                viewer_has_reacted: reaction.viewer_has_reacted,
            })
        })
        .collect()
}

pub(super) fn refused(operation: &str, detail: &str, cause: Option<String>) -> IssueTrackerError {
    IssueTrackerError {
        tracker: IssueTrackerKind(KIND.to_string()),
        operation: operation.to_string(),
        reason: IssueTrackerErrorReason::Failed,
        detail: detail.to_string(),
        retry_at: None,
        cause,
    }
}

pub(super) fn not_found(operation: &str) -> IssueTrackerError {
    IssueTrackerError {
        reason: IssueTrackerErrorReason::NotFound,
        ..refused(
            operation,
            "Forgejo could not find the requested issue.",
            None,
        )
    }
}

/// `Omit<ForgejoApiInput, "cwd" | "repository" | "host">`.
#[derive(Debug, Clone, Default)]
pub(super) struct Request {
    pub(super) path: String,
    pub(super) method: Option<&'static str>,
    pub(super) body: Option<Value>,
}

impl Request {
    pub(super) fn get(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }
}

pub(super) struct Page<A> {
    pub(super) rows: Vec<A>,
    pub(super) next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PullSummary {
    number: u32,
    title: String,
    html_url: String,
    state: String,
    merged: bool,
    draft: Option<bool>,
}

/// The `IssueTrackerApi` that `make` builds.
pub struct ForgejoIssueTracker {
    api: Api,
}

impl ForgejoIssueTracker {
    /// `make`.
    pub fn make(api: Api) -> Self {
        Self { api }
    }

    pub(super) async fn request(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        input: Request,
    ) -> Result<SourceControlProcessOutput, IssueTrackerError> {
        (self.api)(ForgejoApiInput {
            base: ForgejoRepositoryInput {
                cwd: target.cwd.clone(),
                repository: Some(target.scope.clone()),
                reference: None,
                host: Some(target.host.clone()),
            },
            path: input.path,
            method: input.method.map(str::to_string),
            body: input.body,
        })
        .await
        .map_err(|error| IssueTrackerError {
            reason: reason_for(&error),
            ..refused(operation, &error.detail, Some(error.to_string()))
        })
    }

    pub(super) async fn read<A: DeserializeOwned>(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        input: Request,
    ) -> Result<A, IssueTrackerError> {
        let result = self.request(target, operation, input).await?;
        if result.stdout_truncated {
            return Err(refused(
                operation,
                "Forgejo response exceeded the output limit.",
                None,
            ));
        }
        serde_json::from_str(&result.stdout).map_err(|cause| {
            refused(
                operation,
                "Forgejo returned an invalid response.",
                Some(cause.to_string()),
            )
        })
    }

    pub(super) async fn read_array<A: DeserializeOwned>(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        path: String,
    ) -> Result<Vec<A>, IssueTrackerError> {
        let rows: Option<Vec<A>> = self.read(target, operation, Request::get(path)).await?;
        Ok(rows.unwrap_or_default())
    }

    /// One page of a listing, and whether Forgejo's `Link` header announced another.
    pub(super) async fn read_page<A: DeserializeOwned>(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        path: &str,
        page: u32,
    ) -> Result<Page<A>, IssueTrackerError> {
        let separator = if path.contains('?') { "&" } else { "?" };
        let request = Request::get(format!("{path}{separator}limit={PAGE_SIZE}&page={page}"));
        let result = self.request(target, operation, request).await?;
        let rows: Option<Vec<A>> = serde_json::from_str(&result.stdout).map_err(|cause| {
            refused(
                operation,
                "Forgejo returned an invalid response.",
                Some(cause.to_string()),
            )
        })?;
        let rows = rows.unwrap_or_default();
        let links = LINK_HEADER
            .as_ref()
            .and_then(|regex| regex.captures(&result.stderr))
            .and_then(|captures| captures.get(1))
            .map(|links| links.as_str().to_ascii_lowercase());
        let more = !rows.is_empty()
            && links.is_none_or(|links| links.contains("rel=next") || links.contains("rel=\"next"));
        Ok(Page {
            next_cursor: more.then(|| (page + 1).to_string()),
            rows,
        })
    }

    pub(super) async fn write(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        input: Request,
    ) -> Result<(), IssueTrackerError> {
        self.request(target, operation, input).await.map(|_| ())
    }

    async fn viewer_of(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
    ) -> Result<String, IssueTrackerError> {
        let user: ForgejoUser = self.read(target, operation, Request::get("user")).await?;
        Ok(user.login)
    }

    pub(super) async fn get_repository(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
    ) -> Result<ForgejoIssueRepository, IssueTrackerError> {
        let request = Request::get(repo_path(&target.scope));
        self.read(target, operation, request).await
    }

    /// The issue as the API addresses it, or a not-found for a key that names no number.
    pub(super) fn issue_target(
        &self,
        operation: &str,
        input: &IssueTarget,
    ) -> Result<(u32, String), IssueTrackerError> {
        let number = parse_number(&input.key).ok_or_else(|| not_found(operation))?;
        Ok((number, issue_path(&input.scope, number)))
    }

    async fn read_issue(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        path: String,
    ) -> Result<ForgejoIssue, IssueTrackerError> {
        let issue: ForgejoIssue = self.read(target, operation, Request::get(path)).await?;
        // The issues API answers for a pull request's number too; that is not an issue here.
        if issue.pull_request.is_some() {
            return Err(not_found(operation));
        }
        Ok(issue)
    }

    /// Every page of a listing the caller gets no cursor for, up to `MAX_PAGES`.
    pub(super) async fn read_every_page<A: DeserializeOwned>(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        path: &str,
    ) -> Result<Vec<A>, IssueTrackerError> {
        let mut rows = Vec::new();
        for page in 1..=MAX_PAGES {
            let next = self.read_page(target, operation, path, page).await?;
            rows.extend(next.rows);
            if next.next_cursor.is_none() {
                break;
            }
        }
        Ok(rows)
    }

    /// Labels are written by id, so names are resolved against the repository's own, page by page
    /// until each is found. A name the repository lacks refuses the write rather than dropping it.
    pub(super) async fn label_ids(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        names: &[String],
    ) -> Result<Vec<i64>, IssueTrackerError> {
        let wanted = names.iter().collect::<std::collections::HashSet<_>>().len();
        let path = format!("{}/labels", repo_path(&target.scope));
        let mut ids: Vec<(String, i64)> = Vec::new();
        for page in 1..=MAX_PAGES {
            if ids.len() >= wanted {
                break;
            }
            let next: Page<ForgejoLabel> = self.read_page(target, operation, &path, page).await?;
            for label in next.rows {
                if !names.contains(&label.name) {
                    continue;
                }
                match ids.iter_mut().find(|(name, _)| *name == label.name) {
                    Some(found) => found.1 = label.id,
                    None => ids.push((label.name, label.id)),
                }
            }
            if next.next_cursor.is_none() {
                break;
            }
        }
        if ids.len() < wanted {
            return Err(refused(
                operation,
                "Forgejo found no label by one of the names given.",
                None,
            ));
        }
        Ok(ids.into_iter().map(|(_, id)| id).collect())
    }

    /// `/comments` takes no page and answers with every comment, oldest first, so the pages are cut
    /// here from the newest backwards.
    pub(super) async fn comments_page(
        &self,
        target: &IssueScopeTarget,
        operation: &str,
        path: &str,
        before: Option<CommentKey>,
        viewer: &str,
    ) -> Result<IssueCommentsPage, IssueTrackerError> {
        let rows: Vec<ForgejoComment> = self
            .read_array(target, operation, format!("{path}/comments"))
            .await?;
        let boundary = before.and_then(|before| rows.iter().position(|row| row.id == before.id));
        // The server's order is stored seconds, then id. `created_at` carries a minute-precision
        // offset that can misorder historical rows, so it is compared only once the boundary
        // comment has been deleted.
        let earlier: Vec<&ForgejoComment> = match before {
            None => rows.iter().collect(),
            Some(before) => match boundary {
                Some(boundary) => rows[..boundary].iter().collect(),
                None => rows
                    .iter()
                    .filter(|row| is_before(comment_key(row), before))
                    .collect(),
            },
        };
        let selected: Vec<&ForgejoComment> = earlier
            .iter()
            .rev()
            .take(PAGE_SIZE)
            .rev()
            .copied()
            .collect();
        let next_cursor = selected
            .first()
            .filter(|_| earlier.len() > selected.len())
            .map(|oldest| {
                let key = comment_key(oldest);
                format!("{}.{}", key.at, key.id)
            });
        let pending: Vec<_> = selected
            .iter()
            .map(|comment| async move {
                let reactions_path = format!(
                    "{}/issues/comments/{}/reactions",
                    repo_path(&target.scope),
                    comment.id
                );
                let reactions: Vec<ForgejoReaction> =
                    self.read_array(target, operation, reactions_path).await?;
                let mut mapped = forgejo_issue_comment(comment);
                mapped.reactions = Some(reactions_of(&reactions, viewer));
                Ok::<_, IssueTrackerError>(mapped)
            })
            .collect();
        let comments = futures::stream::iter(pending)
            .buffered(4)
            .try_collect()
            .await?;
        Ok(IssueCommentsPage {
            comments,
            next_cursor,
        })
    }

    /// Pull requests the timeline shows citing this issue, each read once for its state.
    async fn linked_pull_requests(
        &self,
        target: &IssueScopeTarget,
        timeline: &[ForgejoTimelineEntry],
    ) -> Result<Vec<IssueLinkedPullRequest>, IssueTrackerError> {
        // A reference may come from another repository, which is where that pull request is read.
        let mut cited: Vec<(String, i64)> = Vec::new();
        for entry in timeline {
            let Some(reference) = entry
                .ref_issue
                .as_ref()
                .filter(|reference| entry.r#type == "pull_ref" && reference.pull_request.is_some())
            else {
                continue;
            };
            let named = reference
                .repository
                .as_ref()
                .map(|repository| &repository.full_name);
            // The scope may carry the server's mount path in front of the same repository.
            let repository = match named {
                Some(named) if !target.scope.ends_with(&format!("/{named}")) => named.clone(),
                _ => target.scope.clone(),
            };
            let link = (repository, reference.number);
            if !cited.contains(&link) {
                cited.push(link);
            }
        }
        let pending: Vec<_> = cited
            .into_iter()
            .map(|(repository, number)| async move {
                let path = format!("{}/pulls/{number}", repo_path(&repository));
                let pull: PullSummary =
                    match self.read(target, "getIssue", Request::get(path)).await {
                        Ok(pull) => pull,
                        Err(error) if error.reason == IssueTrackerErrorReason::NotFound => {
                            return Ok(None);
                        }
                        Err(error) => return Err(error),
                    };
                Ok(Some(IssueLinkedPullRequest {
                    repository,
                    number: pull.number,
                    title: pull.title,
                    url: pull.html_url,
                    state: if pull.merged {
                        PullRequestState::Merged
                    } else if pull.state == "closed" {
                        PullRequestState::Closed
                    } else {
                        PullRequestState::Open
                    },
                    is_draft: pull.draft.unwrap_or(false),
                    // Forgejo's timeline cites the pull request without saying whether it closes the issue.
                    closes_issue: false,
                }))
            })
            .collect();
        let links: Vec<Option<IssueLinkedPullRequest>> = futures::stream::iter(pending)
            .buffered(2)
            .try_collect()
            .await?;
        Ok(links.into_iter().flatten().collect())
    }

    pub async fn get_viewer(&self, cwd: &str, host: &str) -> Result<String, IssueTrackerError> {
        let target = IssueScopeTarget {
            cwd: cwd.to_string(),
            host: host.to_string(),
            scope: String::new(),
        };
        self.viewer_of(&target, "getViewer").await
    }

    pub async fn list_issues(
        &self,
        input: &IssueListQuery,
    ) -> Result<TrackerIssuePage, IssueTrackerError> {
        let Some(cursor) = parse_issues_cursor(input.cursor.as_deref()) else {
            return Err(refused(
                "listIssues",
                "The cursor was not one Forgejo handed out.",
                None,
            ));
        };
        let state = match input.state {
            IssueListState::All => "all",
            IssueListState::Open => "open",
            IssueListState::Closed => "closed",
        };
        let sort = match input.sort {
            IssueListSort::Created => "latest",
            IssueListSort::Updated => "recentupdate",
        };
        let mut params: Vec<(&str, String)> = vec![
            ("type", "issues".to_string()),
            ("state", state.to_string()),
            ("sort", sort.to_string()),
        ];
        let labels = input.labels.as_deref().unwrap_or_default();
        if !labels.is_empty() {
            set_param(&mut params, "labels", &labels.join(","));
        }
        let text = js_trim(input.query.as_deref().unwrap_or(""));
        if !text.is_empty() {
            set_param(&mut params, "q", text);
        }
        if let Some((name, viewer)) = involvement_param(&input.involvement) {
            set_param(&mut params, name, viewer);
        }
        if let Some(assignee) = &input.assignee {
            set_param(&mut params, "assigned_by", assignee);
        }
        // `assigned_by` names one person, so "assigned to me" is kept here beside a named assignee.
        let also_assigned_to = match &input.involvement {
            IssueInvolvementFilter::Assigned { viewer } if input.assignee.is_some() => {
                Some(viewer.to_lowercase())
            }
            _ => None,
        };
        let path = format!(
            "{}/issues?{}",
            repo_path(&input.target.scope),
            search_params(&params)
        );
        let result: Page<ForgejoIssue> = self
            .read_page(&input.target, "listIssues", &path, cursor.page)
            .await?;
        let matches: Vec<_> = result
            .rows
            .iter()
            .filter(|issue| issue.pull_request.is_none())
            .map(forgejo_issue)
            // Forgejo documents `labels` as matching any of them; every one is what was asked.
            .filter(|issue| {
                !cursor.emitted_keys.iter().any(|key| key == &issue.key)
                    && labels
                        .iter()
                        .all(|label| issue.labels.iter().any(|carried| carried.name == *label))
                    && also_assigned_to.as_ref().is_none_or(|viewer| {
                        issue
                            .assignees
                            .iter()
                            .any(|actor| actor.login.to_lowercase() == *viewer)
                    })
            })
            .collect();
        let limit = (input.limit.max(1) as usize).min(PAGE_SIZE);
        if matches.len() > limit {
            let items: Vec<_> = matches.into_iter().take(limit).collect();
            let mut emitted_keys = cursor.emitted_keys;
            for issue in &items {
                if !emitted_keys.iter().any(|key| key == &issue.key) {
                    emitted_keys.push(issue.key.clone());
                }
            }
            if emitted_keys.len() > MAX_CURSOR_KEYS {
                let excess = emitted_keys.len() - MAX_CURSOR_KEYS;
                emitted_keys.drain(..excess);
            }
            return Ok(TrackerIssuePage {
                items,
                next_cursor: Some(format!(
                    "{}:{}:{}",
                    cursor.page,
                    cursor.seen,
                    emitted_keys.join(",")
                )),
            });
        }
        let next_cursor = result
            .next_cursor
            .map(|next| format!("{next}:{}", cursor.seen + result.rows.len() as u64));
        Ok(TrackerIssuePage {
            items: matches,
            next_cursor,
        })
    }

    pub async fn get_issue(
        &self,
        input: &IssueTarget,
    ) -> Result<TrackerIssueDetail, IssueTrackerError> {
        let (_, path) = self.issue_target("getIssue", input)?;
        let target = IssueScopeTarget {
            cwd: input.cwd.clone(),
            host: input.host.clone(),
            scope: input.scope.clone(),
        };
        let timeline_path = format!("{path}/timeline");
        let (issue, repository, viewer) = tokio::try_join!(
            self.read_issue(&target, "getIssue", path.clone()),
            self.get_repository(&target, "getIssue"),
            self.viewer_of(&target, "getIssue"),
        )?;
        let (timeline, reactions) = tokio::try_join!(
            self.read_every_page::<ForgejoTimelineEntry>(&target, "getIssue", &timeline_path),
            self.read_array::<ForgejoReaction>(&target, "getIssue", format!("{path}/reactions")),
        )?;
        let (conversation, links) = tokio::try_join!(
            self.comments_page(&target, "getIssue", &path, None, &viewer),
            self.linked_pull_requests(&target, &timeline),
        )?;
        Ok(TrackerIssueDetail {
            summary: forgejo_issue(&issue),
            body: issue.body.clone().unwrap_or_default(),
            viewer_permissions: permissions(&repository, &issue, &viewer),
            states: ISSUE_STATES.clone(),
            reactions: Some(reactions_of(&reactions, &viewer)),
            comments: conversation.comments,
            comments_cursor: conversation.next_cursor,
            events: timeline.iter().filter_map(forgejo_issue_event).collect(),
            linked_pull_requests: links,
            viewer: Some(viewer),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::server_issue_tracker::{IssueEventKind, IssueReactionContent};
    use serde_json::json;
    use std::sync::Mutex;

    fn issue() -> Value {
        json!({
            "number": 42, "title": "Composer loses focus", "body": "Typing drops focus.",
            "html_url": "https://forgejo.test:3000/acme/web/issues/42",
            "user": { "login": "octocat", "full_name": "Octo Cat", "avatar_url": "" },
            "state": "open", "created_at": "2026-07-01T00:00:00+02:00",
            "updated_at": "2026-07-03T00:00:00Z", "closed_at": null,
            "assignees": [{ "login": "theo" }],
            "labels": [{ "id": 3, "name": "bug", "color": "d73a4a" }],
            "comments": 1, "is_locked": true,
        })
    }

    fn pull_ref(id: u32, repository: Option<&str>, merged: bool, at: &str) -> Value {
        let mut reference = json!({
            "number": 50, "html_url": "https://forgejo.test:3000/x/pulls/50",
            "pull_request": { "merged": merged },
        });
        if let Some(repository) = repository {
            reference["repository"] = json!({ "full_name": repository });
        }
        json!({ "id": id, "type": "pull_ref", "user": { "login": "theo" },
                "created_at": at, "ref_issue": reference })
    }

    /// Every endpoint the detail read touches, answered by path.
    fn answer(path: &str) -> Value {
        match path.split('?').next().unwrap() {
            "user" => json!({ "login": "julius" }),
            "repos/acme/web" => {
                json!({ "full_name": "acme/web", "permissions": { "push": false, "admin": false } })
            }
            "repos/acme/web/issues/42" => issue(),
            "repos/acme/web/issues/42/timeline" if path.ends_with("page=2") => {
                json!([pull_ref(5, Some("acme/api"), true, "2026-07-02T03:00:00Z")])
            }
            "repos/acme/web/issues/42/timeline" if !path.ends_with("page=1") => json!([]),
            "repos/acme/web/issues/42/timeline" => json!([
                { "id": 1, "type": "label", "body": "1", "user": { "login": "theo" },
                  "created_at": "2026-07-01T01:00:00Z", "label": { "id": 3, "name": "bug" } },
                { "id": 2, "type": "comment", "body": "Repro attached.",
                  "user": { "login": "julius" }, "created_at": "2026-07-02T00:00:00Z" },
                pull_ref(3, None, false, "2026-07-02T01:00:00Z"),
                { "id": 4, "type": "milestone", "user": { "login": "theo" },
                  "created_at": "2026-07-02T02:00:00Z" },
            ]),
            "repos/acme/web/issues/42/reactions" => {
                json!([{ "content": "eyes", "user": { "login": "theo" } }])
            }
            "repos/acme/web/issues/42/comments" => json!([{
                "id": 7, "body": "Repro attached.", "user": { "login": "julius" },
                "created_at": "2026-07-02T00:00:00Z",
                "html_url": "https://forgejo.test:3000/acme/web/issues/42#issuecomment-7",
            }]),
            "repos/acme/web/issues/comments/7/reactions" => json!([
                { "content": "+1", "user": { "login": "julius" } },
                { "content": "+1", "user": { "login": "theo" } },
            ]),
            "repos/acme/api/pulls/50" => json!({
                "number": 50, "title": "fix(api): accept the pasted payload",
                "html_url": "https://forgejo.test:3000/acme/api/pulls/50",
                "state": "closed", "merged": true,
            }),
            "repos/acme/web/pulls/50" => json!({
                "number": 50, "title": "fix(web): keep composer focus",
                "html_url": "https://forgejo.test:3000/acme/web/pulls/50",
                "state": "open", "merged": false, "draft": true,
            }),
            other => panic!("unexpected path {other}"),
        }
    }

    fn tracker(
        respond: impl Fn(&ForgejoApiInput) -> Value + Send + Sync + 'static,
    ) -> ForgejoIssueTracker {
        ForgejoIssueTracker::make(Arc::new(move |input| {
            let stdout = respond(&input).to_string();
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }))
    }

    fn scope() -> IssueScopeTarget {
        IssueScopeTarget {
            cwd: "/w".into(),
            host: "forgejo.test:3000".into(),
            scope: "acme/web".into(),
        }
    }

    #[tokio::test]
    async fn joins_the_issue_timeline_and_conversation() {
        let api = tracker(|input| {
            assert_eq!(input.base.host.as_deref(), Some("forgejo.test:3000"));
            answer(&input.path)
        });
        let target = IssueTarget {
            cwd: "/w".into(),
            host: "forgejo.test:3000".into(),
            scope: "acme/web".into(),
            key: "42".into(),
        };
        let issue = api.get_issue(&target).await.unwrap();
        assert_eq!(issue.summary.key, "42");
        assert_eq!(issue.summary.display_key, "#42");
        assert_eq!(issue.summary.state.name, "Open");
        let states: Vec<_> = issue.states.iter().map(|state| &*state.name).collect();
        assert_eq!(states, ["Open", "Closed"]);
        let author = issue.summary.author.unwrap();
        assert_eq!(author.login, "octocat");
        assert_eq!(author.name.as_deref(), Some("Octo Cat"));
        assert_eq!(author.avatar_url, None);
        assert_eq!(issue.summary.created_at, "2026-06-30T22:00:00.000Z");
        assert_eq!(issue.summary.labels[0].name, "bug");
        assert_eq!(issue.viewer.as_deref(), Some("julius"));
        let allowed = issue.viewer_permissions;
        assert!(!allowed.set_state && !allowed.comment && !allowed.edit);
        assert!(!allowed.labels && !allowed.assignees);
        let reaction = &issue.reactions.unwrap()[0];
        assert_eq!(reaction.content, IssueReactionContent::Eyes);
        assert_eq!(reaction.actors, ["theo"]);
        assert!(!reaction.viewer_has_reacted);
        assert_eq!(issue.comments_cursor, None);
        assert_eq!(issue.comments.len(), 1);
        let comment = &issue.comments[0];
        assert_eq!(comment.id, "7");
        assert_eq!(comment.created_at, "2026-07-02T00:00:00.000Z");
        let thumbs = &comment.reactions.as_ref().unwrap()[0];
        assert_eq!(thumbs.content, IssueReactionContent::ThumbsUp);
        assert_eq!((thumbs.count, thumbs.viewer_has_reacted), (2, true));
        assert_eq!(thumbs.actors, ["theo"]);
        let events: Vec<_> = issue
            .events
            .iter()
            .map(|event| (event.kind, event.detail.as_deref().unwrap()))
            .collect();
        assert_eq!(
            events,
            [
                (IssueEventKind::Labeled, "bug"),
                (IssueEventKind::Referenced, "#50"),
                (IssueEventKind::Referenced, "#50"),
            ]
        );
        let links: Vec<_> = issue
            .linked_pull_requests
            .iter()
            .map(|link| (&*link.repository, link.state, link.is_draft))
            .collect();
        assert_eq!(
            links,
            [
                ("acme/web", PullRequestState::Open, true),
                ("acme/api", PullRequestState::Merged, false),
            ]
        );
    }

    #[tokio::test]
    async fn lists_issues_by_page_without_pull_request_rows() {
        let paths: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = paths.clone();
        let api = tracker(move |input| {
            recorded.lock().unwrap().push(input.path.clone());
            let mut pull = issue();
            pull["number"] = json!(43);
            pull["pull_request"] = json!({ "merged": false });
            json!([issue(), pull])
        });
        let query = IssueListQuery {
            target: scope(),
            involvement: IssueInvolvementFilter::Authored {
                viewer: "julius".into(),
            },
            state: IssueListState::Open,
            limit: 50,
            query: None,
            labels: None,
            assignee: None,
            sort: IssueListSort::Updated,
            cursor: Some("2".into()),
            refresh: None,
        };
        let page = api.list_issues(&query).await.unwrap();
        let filtered = api
            .list_issues(&IssueListQuery {
                involvement: IssueInvolvementFilter::All,
                labels: Some(vec!["bug".into(), "p1".into()]),
                assignee: Some("theo".into()),
                sort: IssueListSort::Created,
                cursor: None,
                ..query.clone()
            })
            .await
            .unwrap();
        assert!(filtered.items.is_empty());
        let mine = |viewer: &str| IssueListQuery {
            involvement: IssueInvolvementFilter::Assigned {
                viewer: viewer.into(),
            },
            assignee: Some("theo".into()),
            sort: IssueListSort::Created,
            cursor: None,
            ..query.clone()
        };
        assert!(
            api.list_issues(&mine("julius"))
                .await
                .unwrap()
                .items
                .is_empty()
        );
        let theirs = api.list_issues(&mine("Theo")).await.unwrap().items;
        assert_eq!(theirs.len(), 1);
        assert_eq!(theirs[0].key, "42");
        assert_eq!(
            *paths.lock().unwrap(),
            [
                "repos/acme/web/issues?type=issues&state=open&sort=recentupdate&created_by=julius&limit=50&page=2",
                "repos/acme/web/issues?type=issues&state=open&sort=latest&labels=bug%2Cp1&assigned_by=theo&limit=50&page=1",
                "repos/acme/web/issues?type=issues&state=open&sort=latest&assigned_by=theo&limit=50&page=1",
                "repos/acme/web/issues?type=issues&state=open&sort=latest&assigned_by=theo&limit=50&page=1",
            ]
        );
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].key, "42");
        assert_eq!(page.next_cursor.as_deref(), Some("3:52"));
    }

    #[tokio::test]
    async fn honours_the_limit_and_continues_inside_each_host_page() {
        let paths: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = paths.clone();
        let api = ForgejoIssueTracker::make(Arc::new(move |input| {
            recorded.lock().unwrap().push(input.path.clone());
            let page = if input.path.ends_with("page=2") { 2 } else { 1 };
            let numbers: Vec<i64> = if page == 1 {
                (6..=55).rev().collect()
            } else {
                (1..=5).rev().collect()
            };
            let rows: Vec<Value> = numbers
                .into_iter()
                .map(|number| {
                    let mut row = issue();
                    row["number"] = json!(number);
                    row
                })
                .collect();
            let stdout = json!(rows).to_string();
            let stderr = if page == 1 {
                "link: <https://forgejo.test:3000/api/v1/repos/acme/web/issues?page=2>; rel=\"next\"\n"
            } else {
                "link: <https://forgejo.test:3000/api/v1/repos/acme/web/issues?page=1>; rel=\"prev\"\n"
            };
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: stderr.to_owned(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }));
        let base = IssueListQuery {
            target: scope(),
            involvement: IssueInvolvementFilter::All,
            state: IssueListState::Open,
            limit: 5,
            query: None,
            labels: None,
            assignee: None,
            sort: IssueListSort::Updated,
            cursor: None,
            refresh: None,
        };
        let mut cursor = None;
        let mut seen: Vec<String> = Vec::new();
        let mut sizes: Vec<usize> = Vec::new();
        loop {
            let page = api
                .list_issues(&IssueListQuery {
                    cursor: cursor.clone(),
                    ..base.clone()
                })
                .await
                .unwrap();
            sizes.push(page.items.len());
            seen.extend(page.items.iter().map(|item| item.key.clone()));
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let expected: Vec<String> = (1..=55).rev().map(|number| number.to_string()).collect();
        assert_eq!(seen, expected);
        assert_eq!(sizes, vec![5; 11]);
        let paths = paths.lock().unwrap();
        assert_eq!(
            paths.iter().filter(|path| path.ends_with("page=1")).count(),
            10
        );
        assert_eq!(
            paths.iter().filter(|path| path.ends_with("page=2")).count(),
            1
        );
    }

    #[tokio::test]
    async fn resumes_after_a_returned_issue_closes_without_skipping_the_next() {
        let open: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(vec![42, 41, 40, 39]));
        let rows = open.clone();
        let api = tracker(move |input| {
            if input.path.ends_with("page=2") {
                return json!([]);
            }
            let numbers = rows.lock().unwrap().clone();
            json!(
                numbers
                    .into_iter()
                    .map(|number| {
                        let mut row = issue();
                        row["number"] = json!(number);
                        row
                    })
                    .collect::<Vec<_>>()
            )
        });
        let base = IssueListQuery {
            target: scope(),
            involvement: IssueInvolvementFilter::All,
            state: IssueListState::Open,
            limit: 2,
            query: None,
            labels: None,
            assignee: None,
            sort: IssueListSort::Updated,
            cursor: None,
            refresh: None,
        };
        let first = api.list_issues(&base).await.unwrap();
        let keys = |page: &TrackerIssuePage| {
            page.items
                .iter()
                .map(|item| item.key.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&first), ["42", "41"]);
        let cursor = first.next_cursor.unwrap();
        open.lock().unwrap().retain(|number| *number != 42);
        let second = api
            .list_issues(&IssueListQuery {
                limit: 10,
                cursor: Some(cursor),
                ..base.clone()
            })
            .await
            .unwrap();
        assert_eq!(keys(&second), ["40", "39"]);
        let third = api
            .list_issues(&IssueListQuery {
                limit: 10,
                cursor: second.next_cursor,
                ..base.clone()
            })
            .await
            .unwrap();
        assert!(third.items.is_empty());
        assert_eq!(third.next_cursor, None);
    }

    #[tokio::test]
    async fn keeps_deduplicating_a_returned_issue_across_close_and_reopen() {
        let open: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(vec![42, 41, 40]));
        let rows = open.clone();
        let api = tracker(move |input| {
            if input.path.ends_with("page=2") {
                return json!([]);
            }
            let numbers = rows.lock().unwrap().clone();
            json!(
                numbers
                    .into_iter()
                    .map(|number| {
                        let mut row = issue();
                        row["number"] = json!(number);
                        row
                    })
                    .collect::<Vec<_>>()
            )
        });
        let base = IssueListQuery {
            target: scope(),
            involvement: IssueInvolvementFilter::All,
            state: IssueListState::Open,
            limit: 1,
            query: None,
            labels: None,
            assignee: None,
            sort: IssueListSort::Updated,
            cursor: None,
            refresh: None,
        };
        let keys = |page: &TrackerIssuePage| {
            page.items
                .iter()
                .map(|item| item.key.clone())
                .collect::<Vec<_>>()
        };
        let mut seen = Vec::new();
        let first = api.list_issues(&base).await.unwrap();
        seen.extend(keys(&first));
        assert_eq!(first.next_cursor.as_deref(), Some("1:0:42"));

        open.lock().unwrap().retain(|number| *number != 42);
        let second = api
            .list_issues(&IssueListQuery {
                cursor: first.next_cursor,
                ..base.clone()
            })
            .await
            .unwrap();
        seen.extend(keys(&second));
        assert_eq!(second.next_cursor.as_deref(), Some("1:0:42,41"));

        open.lock().unwrap().insert(0, 42);
        let third = api
            .list_issues(&IssueListQuery {
                cursor: second.next_cursor,
                ..base.clone()
            })
            .await
            .unwrap();
        seen.extend(keys(&third));
        let fourth = api
            .list_issues(&IssueListQuery {
                cursor: third.next_cursor,
                ..base.clone()
            })
            .await
            .unwrap();
        seen.extend(keys(&fourth));

        assert_eq!(seen, ["42", "41", "40"]);
        assert!(fourth.items.is_empty());
        assert_eq!(fourth.next_cursor, None);
    }

    #[tokio::test]
    async fn host_pagination_can_repeat_and_miss_rows_updated_across_the_boundary() {
        let ordered: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new((1..=100).rev().collect()));
        let rows = ordered.clone();
        let api = ForgejoIssueTracker::make(Arc::new(move |input| {
            let page = if input.path.ends_with("page=2") { 2 } else { 1 };
            let start = (page as usize - 1) * PAGE_SIZE;
            let numbers: Vec<i64> = rows
                .lock()
                .unwrap()
                .iter()
                .skip(start)
                .take(PAGE_SIZE)
                .copied()
                .collect();
            let stdout = json!(
                numbers
                    .into_iter()
                    .map(|number| {
                        let mut row = issue();
                        row["number"] = json!(number);
                        row
                    })
                    .collect::<Vec<_>>()
            )
            .to_string();
            let stderr = if page == 1 {
                "link: <https://forgejo.test:3000/api/v1/repos/acme/web/issues?page=2>; rel=\"next\"\n"
            } else {
                "link: <https://forgejo.test:3000/api/v1/repos/acme/web/issues?page=1>; rel=\"prev\"\n"
            };
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: stderr.to_owned(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }));
        let base = IssueListQuery {
            target: scope(),
            involvement: IssueInvolvementFilter::All,
            state: IssueListState::Open,
            limit: PAGE_SIZE as u32,
            query: None,
            labels: None,
            assignee: None,
            sort: IssueListSort::Updated,
            cursor: None,
            refresh: None,
        };
        let first = api.list_issues(&base).await.unwrap();
        assert_eq!(first.items.len(), PAGE_SIZE);
        assert_eq!(
            first.items.first().map(|item| item.key.as_str()),
            Some("100")
        );
        assert_eq!(first.items.last().map(|item| item.key.as_str()), Some("51"));
        assert_eq!(first.next_cursor.as_deref(), Some("2:50"));

        // Updating #50 moves it onto the already-read first page and pushes #51 onto page two.
        ordered.lock().unwrap().retain(|number| *number != 50);
        ordered.lock().unwrap().insert(0, 50);
        let second = api
            .list_issues(&IssueListQuery {
                cursor: first.next_cursor,
                ..base.clone()
            })
            .await
            .unwrap();
        let keys: Vec<_> = second.items.iter().map(|item| item.key.as_str()).collect();
        assert_eq!(second.items.len(), PAGE_SIZE);
        assert_eq!(keys.first(), Some(&"51"));
        assert_eq!(keys.last(), Some(&"1"));
        assert!(!first.items.iter().any(|item| item.key == "50"));
        assert!(!second.items.iter().any(|item| item.key == "50"));
        assert_eq!(second.next_cursor, None);
    }

    #[tokio::test]
    async fn keeps_the_largest_issue_key_cursor_inside_the_wire_budget() {
        const WIRE_CURSOR_LIMIT: usize = 4_096;
        let numbers: Vec<i64> = (0..PAGE_SIZE as i64)
            .map(|offset| 999_999_999_999_999 - offset)
            .collect();
        let page_numbers = numbers.clone();
        let api = tracker(move |input| {
            if input.path.ends_with("page=2") {
                return json!([]);
            }
            json!(
                page_numbers
                    .iter()
                    .map(|number| {
                        let mut row = issue();
                        row["number"] = json!(number);
                        row
                    })
                    .collect::<Vec<_>>()
            )
        });
        let base = IssueListQuery {
            target: scope(),
            involvement: IssueInvolvementFilter::All,
            state: IssueListState::Open,
            limit: 1,
            query: None,
            labels: None,
            assignee: None,
            sort: IssueListSort::Updated,
            cursor: None,
            refresh: None,
        };
        let mut cursor = None;
        let mut keys = Vec::new();
        let mut longest = 0;
        loop {
            let page = api
                .list_issues(&IssueListQuery {
                    cursor,
                    ..base.clone()
                })
                .await
                .unwrap();
            keys.extend(page.items.into_iter().map(|item| item.key));
            let Some(next) = page.next_cursor else {
                break;
            };
            assert!(next.len() <= WIRE_CURSOR_LIMIT);
            longest = longest.max(next.len());
            cursor = Some(next);
        }
        assert_eq!(keys.len(), PAGE_SIZE);
        assert_eq!(keys.first().map(String::as_str), Some("999999999999999"));
        assert_eq!(keys.last().map(String::as_str), Some("999999999999950"));
        assert!(longest <= WIRE_CURSOR_LIMIT);
    }

    #[test]
    fn accepts_legacy_page_cursors_and_rejects_duplicate_or_oversized_key_lists() {
        let bare = parse_issues_cursor(Some("2")).unwrap();
        assert_eq!((bare.page, bare.seen), (2, 50));
        assert!(bare.emitted_keys.is_empty());
        let seen_only = parse_issues_cursor(Some("2:17")).unwrap();
        assert_eq!((seen_only.page, seen_only.seen), (2, 17));
        assert!(seen_only.emitted_keys.is_empty());
        let with_keys = parse_issues_cursor(Some("2:17:42,41")).unwrap();
        assert_eq!((with_keys.page, with_keys.seen), (2, 17));
        assert_eq!(with_keys.emitted_keys, ["42", "41"]);
        assert!(parse_issues_cursor(Some("2:17:42,42")).is_none());
        let too_many = format!(
            "1:0:{}",
            (1..=PAGE_SIZE)
                .map(|key| key.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(parse_issues_cursor(Some(&too_many)).is_none());
    }
}
