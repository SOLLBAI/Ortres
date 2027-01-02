#![allow(dead_code)]
//! Port of `packages/source-control-gitlab/src/server/GitLabIssueTracker.ts`: GitLab's issue
//! tracker over `glab api`. GitLab pages by offset, so every cursor is a page number. Notes,
//! label events, linked merge requests and awards are separate endpoints, joined into the detail.

use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_merge_request_list_batch::decode_viewer_json;
use std::future::Future;
use std::sync::{Arc, LazyLock};

use futures::{StreamExt, TryStreamExt};
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::decode_label_events_json::{
    ISSUE_AWARD_EMOJI_GRAPHQL_QUERY, decode_label_events_page_json,
    decode_linked_merge_requests_json, decode_project_labels_json, decode_project_members_json,
    decode_template_entries_json, decode_template_json,
};
use crate::decode_state_events_json::decode_state_events_json;
use crate::forge::source_control_gitlab::server_git_lab_cli::GitLabCliError;
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::{
    ExecuteInput, GitLabCli, encode_uri_component,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_revert_target::git_lab_award_name;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::to_reactions::{
    award_reactions, decode_award_emoji_json, decode_award_list_json, decode_own_award_id_json,
};
use crate::server_git_lab_issue_json::{
    PAGE_SIZE, decode_created_issue_json, decode_issue_detail_list_json, decode_issue_list_json,
    decode_issue_notes_json, decode_user_ids_json, issue_states, with_mention_reference,
};
use crate::server_issue_tracker::{
    BoxFuture, IssueCandidates, IssueCapabilities, IssueComment, IssueCommentQuery,
    IssueCommentsPage, IssueCommentsQuery, IssueCreateQuery, IssueCreateResult,
    IssueInvolvementFilter, IssueListQuery, IssueListSort, IssueListState, IssueReaction,
    IssueReactionQuery, IssueScopeTarget, IssueSetStateQuery, IssueTarget, IssueTemplateList,
    IssueTrackerApi, IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind,
    IssueUpdateQuery, IssueViewerPermissions, TrackerIssueDetail, TrackerIssuePage,
};

const KIND: &str = "gitlab";
/// How many pages of system notes the timeline reads before giving up on the rest.
const MAX_ACTIVITY_PAGES: usize = 20;

fn capabilities() -> IssueCapabilities {
    IssueCapabilities {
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
    }
}

/// Everything granted. GitLab's REST API reports the viewer's role on the project but never whether
/// they opened this issue, and an issue's author may close, reopen and edit it whatever their role.
/// Withholding those controls from the one person entitled to them is the worse mistake, so they
/// are offered and GitLab explains any refusal itself.
const VIEWER_PERMISSIONS: IssueViewerPermissions = IssueViewerPermissions {
    set_state: true,
    comment: true,
    edit: true,
    labels: true,
    assignees: true,
};

/// How many of a scope's templates are read in full; each one is a request of its own.
const TEMPLATE_LIMIT: usize = 20;

fn encode_body(body: &Value) -> String {
    body.to_string()
}

/// The REST API addresses a project by its URL-encoded full path.
fn project_path(scope: &str) -> String {
    encode_uri_component(js_trim(scope))
}

static NUMBER: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^[1-9][0-9]*$").ok());
static PAGE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^[1-9][0-9]{0,6}$").ok());
static COMMENTS_CURSOR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^([1-9][0-9]{0,6})(?::([^\n\r\x{2028}\x{2029}]{1,512}))?$").ok());
static HEADERS_END: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\r?\n\r?\n").ok());
static NEXT_PAGE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?im)^x-next-page:[ \t]*([1-9][0-9]{0,6})?[ \t]*\r?$").ok());

fn matches(pattern: &LazyLock<Option<Regex>>, value: &str) -> bool {
    pattern.as_ref().is_some_and(|regex| regex.is_match(value))
}

/// An issue key is its iid; anything else names no GitLab issue.
fn parse_number(key: &str) -> Option<u64> {
    if !matches(&NUMBER, key) {
        return None;
    }
    key.parse().ok()
}

/// A page cursor this tracker handed out, or `None` for anything it could not have issued.
fn parse_page(cursor: Option<&str>) -> Option<u64> {
    let Some(cursor) = cursor else {
        return Some(1);
    };
    if !matches(&PAGE, cursor) {
        return None;
    }
    cursor.parse().ok()
}

#[derive(Debug, PartialEq)]
struct CommentsCursor {
    page: u64,
    awards: Option<String>,
}

/// A comments cursor: the next REST page of notes and, after a colon, where GraphQL's awards for
/// that page start. The two page alike, so a page of comments is joined with its own awards.
fn parse_comments_cursor(cursor: &str) -> Option<CommentsCursor> {
    let found = COMMENTS_CURSOR.as_ref()?.captures(cursor)?;
    Some(CommentsCursor {
        page: found.get(1)?.as_str().parse().ok()?,
        awards: found.get(2).map(|awards| awards.as_str().to_owned()),
    })
}

fn comments_cursor(notes_next: Option<&str>, awards_next: Option<&str>) -> Option<String> {
    let notes_next = notes_next?;
    Some(match awards_next {
        None => notes_next.to_owned(),
        Some(awards_next) => format!("{notes_next}:{awards_next}"),
    })
}

struct PagedResponse<'a> {
    body: &'a str,
    /// `None` when no header says; `Some(None)` when the header says there is no next page.
    next_page: Option<Option<u64>>,
}

/// `glab api --include` output split into the body and GitLab's next page. GitLab can return a
/// short page when it hides notes the viewer may not see, so only `X-Next-Page` says whether more
/// exists; without headers a full page is taken as the sign.
fn split_paged_response(raw: &str) -> PagedResponse<'_> {
    if !raw.starts_with("HTTP/") {
        return PagedResponse {
            body: raw,
            next_page: None,
        };
    }
    let end = HEADERS_END.as_ref().and_then(|regex| regex.find(raw));
    let headers = end.map_or(raw, |end| &raw[..end.start()]);
    let body = end.map_or("", |end| &raw[end.end()..]);
    let next = NEXT_PAGE.as_ref().and_then(|regex| regex.captures(headers));
    PagedResponse {
        body,
        next_page: next.map(|next| next.get(1).and_then(|page| page.as_str().parse().ok())),
    }
}

fn query(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{key}={}", encode_uri_component(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn involvement_params<'a>(
    involvement: &'a IssueInvolvementFilter,
    assignee: Option<&str>,
) -> Vec<(&'static str, &'a str)> {
    match involvement {
        IssueInvolvementFilter::Authored { viewer } => vec![("author_username", viewer)],
        // A named assignee takes the one assignee parameter GitLab reads; `listIssues` keeps the
        // viewer by dropping rows.
        IssueInvolvementFilter::Assigned { viewer } => match assignee {
            None => vec![("assignee_username", viewer)],
            Some(_) => Vec::new(),
        },
        // GitLab's `my_reaction_emoji` and `iteration` filters aside, nothing narrows to mentions,
        // so the listing stays as wide as `all` rather than guessing.
        IssueInvolvementFilter::Mentioned { .. } | IssueInvolvementFilter::All => Vec::new(),
    }
}

fn reason_for(error: &GitLabCliError) -> IssueTrackerErrorReason {
    match error {
        GitLabCliError::Unavailable(_) => IssueTrackerErrorReason::MissingTool,
        GitLabCliError::Authentication(_) => IssueTrackerErrorReason::Unauthenticated,
        GitLabCliError::RateLimit(_) => IssueTrackerErrorReason::RateLimited,
        _ => IssueTrackerErrorReason::Failed,
    }
}

fn tracker_error(
    operation: &str,
    reason: IssueTrackerErrorReason,
    detail: String,
    cause: Option<String>,
) -> IssueTrackerError {
    IssueTrackerError {
        tracker: IssueTrackerKind(KIND.to_owned()),
        operation: operation.to_owned(),
        reason,
        detail,
        retry_at: None,
        cause,
    }
}

fn fail(operation: &str, error: &GitLabCliError) -> IssueTrackerError {
    tracker_error(
        operation,
        reason_for(error),
        error.detail(),
        Some(error.message()),
    )
}

fn unreadable(operation: &str, cause: String) -> IssueTrackerError {
    tracker_error(
        operation,
        IssueTrackerErrorReason::Failed,
        format!("GitLab returned an unreadable {operation} response."),
        Some(cause),
    )
}

fn not_found(operation: &str) -> IssueTrackerError {
    tracker_error(
        operation,
        IssueTrackerErrorReason::NotFound,
        "GitLab could not find the requested issue.".to_owned(),
        None,
    )
}

fn refused(operation: &str, detail: impl Into<String>) -> IssueTrackerError {
    tracker_error(
        operation,
        IssueTrackerErrorReason::Failed,
        detail.into(),
        None,
    )
}

/// Between a decoder's JSON and the contract type, which share their field names.
fn typed<T: DeserializeOwned>(
    operation: &str,
    value: impl Serialize,
) -> Result<T, IssueTrackerError> {
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|cause| unreadable(operation, cause.to_string()))
}

#[derive(Clone, Copy)]
struct Target<'a> {
    cwd: &'a str,
    host: &'a str,
}

impl<'a> Target<'a> {
    fn of_issue(input: &'a IssueTarget) -> Self {
        Self {
            cwd: &input.cwd,
            host: &input.host,
        }
    }

    fn of_scope(input: &'a IssueScopeTarget) -> Self {
        Self {
            cwd: &input.cwd,
            host: &input.host,
        }
    }
}

#[derive(Default)]
struct Request<'a> {
    path: &'a str,
    method: Option<&'a str>,
    body: Option<Value>,
    include_headers: bool,
}

impl<'a> Request<'a> {
    fn get(path: &'a str) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }
}

struct NotesPage {
    comments: Vec<IssueComment>,
    events: Vec<Value>,
    next_cursor: Option<String>,
}

struct IssuePath {
    number: u64,
    path: String,
}

/// The issue as REST addresses it, or a not-found for a key that names no iid.
fn issue_path(input: &IssueTarget, operation: &str) -> Result<IssuePath, IssueTrackerError> {
    let number = parse_number(&input.key).ok_or_else(|| not_found(operation))?;
    Ok(IssuePath {
        number,
        path: format!("projects/{}/issues/{number}", project_path(&input.scope)),
    })
}

fn paged(path: &str, page: u64) -> String {
    format!(
        "{path}?{}",
        query(&[
            ("per_page", &PAGE_SIZE.to_string()),
            ("page", &page.to_string()),
        ])
    )
}

/// Effect's `concurrency` option: a permit per request in flight.
async fn limited<T>(permits: &Semaphore, request: impl Future<Output = T>) -> T {
    let _permit = permits.acquire().await;
    request.await
}

pub struct GitLabIssueTracker {
    gitlab: Arc<GitLabCli>,
    kind: IssueTrackerKind,
    capabilities: IssueCapabilities,
}

/// `make`.
pub fn make(gitlab: Arc<GitLabCli>) -> GitLabIssueTracker {
    GitLabIssueTracker {
        gitlab,
        kind: IssueTrackerKind(KIND.to_owned()),
        capabilities: capabilities(),
    }
}

impl GitLabIssueTracker {
    async fn api(
        &self,
        target: Target<'_>,
        operation: &str,
        request: Request<'_>,
    ) -> Result<String, IssueTrackerError> {
        let mut args = vec!["api".to_owned(), request.path.to_owned()];
        if request.include_headers {
            args.push("--include".to_owned());
        }
        if let Some(method) = request.method {
            args.extend(["--method", method].map(str::to_owned));
        }
        // A JSON body from stdin: argv is visible in process listings, and `glab api --input`
        // sends no Content-Type of its own, which GitLab answers with HTTP 415.
        if request.body.is_some() {
            args.extend(
                ["--input", "-", "--header", "Content-Type: application/json"].map(str::to_owned),
            );
        }
        let input = ExecuteInput {
            cwd: target.cwd.to_owned(),
            host: Some(target.host.to_owned()),
            args,
            stdin: request.body.as_ref().map(encode_body),
            ..ExecuteInput::default()
        };
        match self.gitlab.execute(input).await {
            Ok(result) => Ok(js_trim(&result.stdout).to_owned()),
            Err(error) => Err(fail(operation, &error)),
        }
    }

    async fn read<A, E: std::fmt::Debug>(
        &self,
        target: Target<'_>,
        operation: &str,
        request: Request<'_>,
        decode: impl FnOnce(&str) -> Result<A, E>,
    ) -> Result<A, IssueTrackerError> {
        let raw = self.api(target, operation, request).await?;
        decode(&raw).map_err(|failure| unreadable(operation, format!("{failure:?}")))
    }

    async fn write(
        &self,
        target: Target<'_>,
        operation: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(), IssueTrackerError> {
        let request = Request {
            path,
            method: Some(method),
            body,
            include_headers: false,
        };
        self.api(target, operation, request).await.map(|_| ())
    }

    /// The signed-in account; an answer naming nobody is a failure, since every comparison needs
    /// a login.
    async fn viewer(
        &self,
        target: Target<'_>,
        operation: &str,
    ) -> Result<String, IssueTrackerError> {
        self.read(target, operation, Request::get("user"), decode_viewer_json)
            .await?
            .ok_or_else(|| {
                refused(
                    operation,
                    "GitLab returned no username for the signed-in account.",
                )
            })
    }

    /// GitLab writes assignees by numeric id, which is what the candidates carry as `id`. An issue
    /// names the people it already has by username, so a kept assignee is looked up.
    async fn assignee_ids(
        &self,
        target: Target<'_>,
        operation: &str,
        assignees: &[String],
        held: usize,
    ) -> Result<Vec<i64>, IssueTrackerError> {
        let mut ids = Vec::with_capacity(assignees.len());
        for (index, assignee) in assignees.iter().enumerate() {
            if index >= held
                && matches(&NUMBER, assignee)
                && let Ok(id) = assignee.parse()
            {
                ids.push(id);
                continue;
            }
            let path = format!("users?{}", query(&[("username", assignee)]));
            let found = self
                .read(target, operation, Request::get(&path), decode_user_ids_json)
                .await?;
            let id = found.first().ok_or_else(|| {
                refused(operation, format!("GitLab has no user named {assignee}."))
            })?;
            ids.push(*id);
        }
        Ok(ids)
    }

    async fn notes_page(
        &self,
        target: Target<'_>,
        path: &str,
        page: u64,
        operation: &str,
        only_activity: bool,
    ) -> Result<NotesPage, IssueTrackerError> {
        let per_page = PAGE_SIZE.to_string();
        let number = page.to_string();
        let mut params = vec![
            ("per_page", per_page.as_str()),
            ("page", number.as_str()),
            ("order_by", "created_at"),
            ("sort", "asc"),
        ];
        if only_activity {
            params.push(("activity_filter", "only_activity"));
        }
        let path = format!("{path}/notes?{}", query(&params));
        let request = Request {
            include_headers: true,
            ..Request::get(&path)
        };
        let raw = self.api(target, operation, request).await?;
        let PagedResponse { body, next_page } = split_paged_response(&raw);
        let notes = decode_issue_notes_json(body)
            .map_err(|failure| unreadable(operation, format!("{failure:?}")))?;
        let next = next_page.unwrap_or_else(|| {
            (notes["rawCount"].as_i64().unwrap_or_default() >= PAGE_SIZE).then_some(page + 1)
        });
        Ok(NotesPage {
            comments: typed(operation, &notes["comments"])?,
            events: typed(operation, &notes["events"])?,
            next_cursor: next.map(|next| next.to_string()),
        })
    }

    /// Every system note, wherever it falls among the comments, for the issue's timeline.
    async fn activity(
        &self,
        target: Target<'_>,
        path: &str,
    ) -> Result<Vec<Value>, IssueTrackerError> {
        let mut events = Vec::new();
        let mut page = 1;
        for _ in 0..MAX_ACTIVITY_PAGES {
            let notes = self
                .notes_page(target, path, page, "getIssue", true)
                .await?;
            events.extend(notes.events);
            let Some(next) = notes.next_cursor.and_then(|next| next.parse().ok()) else {
                break;
            };
            page = next;
        }
        Ok(events)
    }

    /// Every label change, wherever it falls among GitLab's pages, for the issue's timeline.
    async fn label_activity(
        &self,
        target: Target<'_>,
        path: &str,
    ) -> Result<Vec<Value>, IssueTrackerError> {
        let mut events = Vec::new();
        let mut page = 1u64;
        for _ in 0..MAX_ACTIVITY_PAGES {
            let label_path = paged(&format!("{path}/resource_label_events"), page);
            let request = Request {
                include_headers: true,
                ..Request::get(&label_path)
            };
            let raw = self.api(target, "getIssue", request).await?;
            let PagedResponse { body, next_page } = split_paged_response(&raw);
            let decoded = decode_label_events_page_json(body)
                .map_err(|failure| unreadable("getIssue", format!("{failure:?}")))?;
            if let Some(list) = decoded["events"].as_array() {
                events.extend(list.iter().cloned());
            }
            let next = next_page.unwrap_or_else(|| {
                (decoded["rawCount"].as_i64().unwrap_or_default() >= PAGE_SIZE).then_some(page + 1)
            });
            let Some(next) = next else {
                break;
            };
            page = next;
        }
        Ok(events)
    }

    async fn awards(
        &self,
        target: Target<'_>,
        scope: &str,
        number: u64,
        operation: &str,
        cursor: Option<&str>,
    ) -> Result<
        Option<crate::forge::source_control_gitlab::server_git_lab_merge_request_json::to_reactions::GitLabAwardEmojiPage>,
        IssueTrackerError,
    >{
        let request = Request {
            path: "graphql",
            method: Some("POST"),
            body: Some(json!({
                "query": ISSUE_AWARD_EMOJI_GRAPHQL_QUERY,
                "variables": {
                    "fullPath": js_trim(scope),
                    "iid": number.to_string(),
                    "cursor": cursor,
                },
            })),
            include_headers: false,
        };
        // GitLab before 16.1 has no `Note.awardEmoji`; comments then load without reactions.
        match self
            .read(target, operation, request, decode_award_emoji_json)
            .await
        {
            Ok(page) => Ok(Some(page)),
            Err(error) if error.reason == IssueTrackerErrorReason::Failed => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn linked(
        &self,
        target: Target<'_>,
        path: &str,
        endpoint: &str,
    ) -> Result<Vec<Value>, IssueTrackerError> {
        let path = paged(&format!("{path}/{endpoint}"), 1);
        self.read(target, "getIssue", Request::get(&path), |raw| {
            decode_linked_merge_requests_json(raw, endpoint == "closed_by")
        })
        .await
    }

    async fn issue_list(
        &self,
        input: &IssueListQuery,
    ) -> Result<TrackerIssuePage, IssueTrackerError> {
        let operation = "listIssues";
        let page = parse_page(input.cursor.as_deref())
            .ok_or_else(|| refused(operation, "The cursor was not one GitLab handed out."))?;
        let per_page = i64::from(input.limit).clamp(1, PAGE_SIZE);
        let text = input.query.as_deref().map(js_trim).unwrap_or_default();
        let assignee = input.assignee.as_deref();
        let also_assigned_to = match &input.involvement {
            IssueInvolvementFilter::Assigned { viewer } if assignee.is_some() => {
                Some(viewer.to_lowercase())
            }
            _ => None,
        };
        let labels = input
            .labels
            .as_ref()
            .filter(|labels| !labels.is_empty())
            .map(|labels| labels.join(","));
        let per_page_text = per_page.to_string();
        let page_text = page.to_string();
        let mut params = vec![(
            "state",
            match input.state {
                IssueListState::Open => "opened",
                IssueListState::Closed => "closed",
                IssueListState::All => "all",
            },
        )];
        params.extend(involvement_params(&input.involvement, assignee));
        // GitLab's own `search` matches title and description, URL-encoded like every other value
        // here, so no text in it can become a parameter of its own.
        if !text.is_empty() {
            params.push(("search", text));
        }
        if let Some(labels) = &labels {
            params.push(("labels", labels));
        }
        if let Some(assignee) = assignee {
            params.push(("assignee_username", assignee));
        }
        params.extend([
            (
                "order_by",
                match input.sort {
                    IssueListSort::Created => "created_at",
                    IssueListSort::Updated => "updated_at",
                },
            ),
            ("sort", "desc"),
            ("with_labels_details", "true"),
            ("per_page", &per_page_text),
            ("page", &page_text),
        ]);
        let path = format!(
            "projects/{}/issues?{}",
            project_path(&input.target.scope),
            query(&params)
        );
        let list = self
            .read(
                Target::of_scope(&input.target),
                operation,
                Request::get(&path),
                decode_issue_list_json,
            )
            .await?;
        let mut items: Vec<crate::server_issue_tracker::TrackerIssueSummary> =
            typed(operation, &list["items"])?;
        if let Some(wanted) = also_assigned_to {
            items.retain(|issue| {
                issue
                    .assignees
                    .iter()
                    .any(|actor| actor.login.to_lowercase() == wanted)
            });
        }
        let full = list["rawCount"].as_i64().unwrap_or_default() >= per_page;
        Ok(TrackerIssuePage {
            items,
            next_cursor: full.then(|| (page + 1).to_string()),
        })
    }

    async fn detail(&self, input: &IssueTarget) -> Result<TrackerIssueDetail, IssueTrackerError> {
        let operation = "getIssue";
        let IssuePath { number, path } = issue_path(input, operation)?;
        let target = Target::of_issue(input);
        let detail_path = format!(
            "projects/{}/issues?{}",
            project_path(&input.scope),
            query(&[
                ("iids[]", &number.to_string()),
                ("with_labels_details", "true"),
                ("per_page", "1"),
            ])
        );
        let state_path = paged(&format!("{path}/resource_state_events"), 1);
        let award_path = paged(&format!("{path}/award_emoji"), 1);
        let permits = Semaphore::new(4);
        let (
            issue,
            viewer_login,
            notes,
            system_events,
            label_events,
            state_events,
            closing,
            related,
            award_page,
            issue_awards,
        ) = tokio::try_join!(
            limited(&permits, async {
                let issue = self
                    .read(
                        target,
                        operation,
                        Request::get(&detail_path),
                        decode_issue_detail_list_json,
                    )
                    .await?;
                if issue.is_null() {
                    return Err(not_found(operation));
                }
                Ok(issue)
            }),
            limited(&permits, self.viewer(target, operation)),
            limited(
                &permits,
                self.notes_page(target, &path, 1, operation, false)
            ),
            limited(&permits, self.activity(target, &path)),
            limited(&permits, self.label_activity(target, &path)),
            limited(
                &permits,
                self.read(
                    target,
                    operation,
                    Request::get(&state_path),
                    decode_state_events_json
                )
            ),
            limited(&permits, self.linked(target, &path, "closed_by")),
            limited(
                &permits,
                self.linked(target, &path, "related_merge_requests")
            ),
            limited(
                &permits,
                self.awards(target, &input.scope, number, operation, None)
            ),
            limited(
                &permits,
                self.read(
                    target,
                    operation,
                    Request::get(&award_path),
                    decode_award_list_json
                )
            ),
        )?;
        let key = |link: &Value| (link["repository"].clone(), link["number"].clone());
        let closing_keys: Vec<_> = closing.iter().map(key).collect();
        // A merge request that closes the issue outranks its sighting as a mere mention.
        let linked_pull_requests: Vec<Value> = closing
            .iter()
            .chain(
                related
                    .iter()
                    .filter(|link| !closing_keys.contains(&key(link))),
            )
            .cloned()
            .collect();
        let url = issue["url"].as_str().unwrap_or_default();
        let mut events: Vec<Value> = system_events
            .iter()
            .map(|event| with_mention_reference(event, url, &input.scope))
            .chain(label_events)
            .collect();
        for event in state_events {
            let is_state = matches!(event["kind"].as_str(), Some("closed" | "reopened"));
            // A host that writes both the state event and its old system note says it once.
            let written_as_note = is_state
                && events.iter().any(|existing| {
                    existing["kind"] == event["kind"]
                        && existing["createdAt"] == event["createdAt"]
                        && matches!(existing["kind"].as_str(), Some("closed" | "reopened"))
                });
            if !written_as_note {
                events.push(event);
            }
        }
        events.sort_by(|left, right| left["createdAt"].as_str().cmp(&right["createdAt"].as_str()));
        let reactions: Vec<IssueReaction> = typed(
            operation,
            award_reactions(&issue_awards, Some(&viewer_login)),
        )?;
        let mut comments = notes.comments;
        attach_reactions(&mut comments, award_page.as_ref(), operation)?;
        Ok(TrackerIssueDetail {
            summary: typed(operation, &issue)?,
            body: typed(operation, &issue["body"])?,
            viewer: Some(viewer_login),
            viewer_permissions: VIEWER_PERMISSIONS,
            states: typed(operation, issue_states())?,
            reactions: Some(reactions),
            comments,
            comments_cursor: comments_cursor(
                notes.next_cursor.as_deref(),
                award_page
                    .as_ref()
                    .and_then(|page| page.next_cursor.as_deref()),
            ),
            events: typed(operation, events)?,
            linked_pull_requests: typed(operation, linked_pull_requests)?,
        })
    }

    async fn comments_page(
        &self,
        input: &IssueCommentsQuery,
    ) -> Result<IssueCommentsPage, IssueTrackerError> {
        let operation = "getComments";
        let cursor = parse_comments_cursor(&input.cursor)
            .ok_or_else(|| refused(operation, "The cursor was not one GitLab handed out."))?;
        let IssuePath { number, path } = issue_path(&input.target, operation)?;
        let target = Target::of_issue(&input.target);
        let (notes, award_page) = tokio::try_join!(
            self.notes_page(target, &path, cursor.page, operation, false),
            async {
                // Without its awards cursor a later page's awards cannot be found.
                if cursor.awards.is_none() && cursor.page > 1 {
                    return Ok(None);
                }
                self.awards(
                    target,
                    &input.target.scope,
                    number,
                    operation,
                    cursor.awards.as_deref(),
                )
                .await
            },
        )?;
        let mut comments = notes.comments;
        attach_reactions(&mut comments, award_page.as_ref(), operation)?;
        Ok(IssueCommentsPage {
            comments,
            next_cursor: comments_cursor(
                notes.next_cursor.as_deref(),
                award_page
                    .as_ref()
                    .and_then(|page| page.next_cursor.as_deref()),
            ),
        })
    }

    async fn create_issue(
        &self,
        input: &IssueCreateQuery,
    ) -> Result<IssueCreateResult, IssueTrackerError> {
        let operation = "create";
        let target = Target::of_scope(&input.target);
        let assignee_ids = self
            .assignee_ids(target, operation, &input.assignees, 0)
            .await?;
        let path = format!("projects/{}/issues", project_path(&input.target.scope));
        let request = Request {
            path: &path,
            method: Some("POST"),
            body: Some(json!({
                "title": input.title,
                "description": input.body,
                "labels": input.labels.join(","),
                "assignee_ids": assignee_ids,
            })),
            include_headers: false,
        };
        let issue = self
            .read(target, operation, request, decode_created_issue_json)
            .await?;
        let number: u64 = typed(operation, &issue["number"])?;
        Ok(IssueCreateResult {
            key: number.to_string(),
            display_key: format!("#{number}"),
            url: typed(operation, &issue["url"])?,
        })
    }

    async fn add_comment(&self, input: &IssueCommentQuery) -> Result<(), IssueTrackerError> {
        let IssuePath { path, .. } = issue_path(&input.target, "comment")?;
        self.write(
            Target::of_issue(&input.target),
            "comment",
            "POST",
            &format!("{path}/notes"),
            Some(json!({ "body": input.body })),
        )
        .await
    }

    async fn update_issue(&self, input: &IssueUpdateQuery) -> Result<(), IssueTrackerError> {
        let IssuePath { path, .. } = issue_path(&input.target, "update")?;
        let target = Target::of_issue(&input.target);
        let mut body = serde_json::Map::new();
        if let Some(title) = &input.title {
            body.insert("title".to_owned(), json!(title));
        }
        if let Some(description) = &input.body {
            body.insert("description".to_owned(), json!(description));
        }
        if let Some(labels) = &input.labels {
            body.insert("labels".to_owned(), json!(labels.join(",")));
        }
        if let Some(assignees) = &input.assignees {
            let ids = self
                .assignee_ids(
                    target,
                    "update",
                    assignees,
                    input.held_assignees.unwrap_or(0),
                )
                .await?;
            body.insert("assignee_ids".to_owned(), json!(ids));
        }
        self.write(target, "update", "PUT", &path, Some(Value::Object(body)))
            .await
    }

    async fn move_to_state(&self, input: &IssueSetStateQuery) -> Result<(), IssueTrackerError> {
        let states = issue_states();
        let wanted = states
            .iter()
            .find(|state| state["name"] == input.state.as_str())
            .ok_or_else(|| {
                refused(
                    "setState",
                    format!("A GitLab issue has no \"{}\" state.", input.state),
                )
            })?;
        let IssuePath { path, .. } = issue_path(&input.target, "setState")?;
        let event = if wanted["category"] == "closed" {
            "close"
        } else {
            "reopen"
        };
        self.write(
            Target::of_issue(&input.target),
            "setState",
            "PUT",
            &path,
            Some(json!({ "state_event": event })),
        )
        .await
    }

    async fn react(&self, input: &IssueReactionQuery) -> Result<(), IssueTrackerError> {
        let operation = "setReaction";
        let IssuePath { path, .. } = issue_path(&input.target, operation)?;
        let subject = match &input.subject_id {
            None => format!("{path}/award_emoji"),
            Some(id) if matches(&NUMBER, id) => format!("{path}/notes/{id}/award_emoji"),
            Some(_) => {
                return Err(refused(operation, "The comment id names no GitLab note."));
            }
        };
        let target = Target::of_issue(&input.target);
        let content = typed(operation, input.content)?;
        if input.reacted {
            let path = format!(
                "{subject}?{}",
                query(&[("name", git_lab_award_name(content))])
            );
            return self.write(target, operation, "POST", &path, None).await;
        }
        // GitLab deletes an award by its id and takes no emoji name there, so the reader's own
        // award of that name is looked up first. Nothing to delete is success.
        let login = self.viewer(target, operation).await?;
        let mut page = 1;
        loop {
            let path = paged(&subject, page);
            let own = self
                .read(target, operation, Request::get(&path), |raw| {
                    decode_own_award_id_json(raw, content, &login)
                })
                .await?;
            if let Some(id) = own.id {
                let path = format!("{subject}/{id}");
                return self.write(target, operation, "DELETE", &path, None).await;
            }
            // An empty raw page establishes exhaustion even when the host caps page size.
            if own.empty {
                return Ok(());
            }
            page += 1;
        }
    }

    async fn templates(
        &self,
        input: &IssueScopeTarget,
    ) -> Result<IssueTemplateList, IssueTrackerError> {
        let operation = "listTemplates";
        let target = Target::of_scope(input);
        let base = format!("projects/{}/templates/issues", project_path(&input.scope));
        let entries = self
            .read(
                target,
                operation,
                Request::get(&base),
                decode_template_entries_json,
            )
            .await?;
        let reads: Vec<_> = entries
            .into_iter()
            .take(TEMPLATE_LIMIT)
            .map(|entry| {
                let path = format!("{base}/{}", encode_uri_component(&entry.key));
                async move {
                    let template = self
                        .read(target, operation, Request::get(&path), |raw| {
                            decode_template_json(&entry, raw)
                        })
                        .await?;
                    typed(operation, template)
                }
            })
            .collect();
        let templates = futures::stream::iter(reads)
            .buffered(4)
            .try_collect()
            .await?;
        // GitLab has no switch that forbids an issue filed from nothing.
        Ok(IssueTemplateList {
            templates,
            external_templates: None,
            blank_issues_enabled: true,
        })
    }

    async fn candidates(
        &self,
        input: &IssueScopeTarget,
    ) -> Result<IssueCandidates, IssueTrackerError> {
        let operation = "listCandidates";
        let target = Target::of_scope(input);
        let scope = project_path(&input.scope);
        let labels_path = paged(&format!("projects/{scope}/labels"), 1);
        let members_path = paged(&format!("projects/{scope}/members/all"), 1);
        let (labels, assignees) = tokio::try_join!(
            self.read(
                target,
                operation,
                Request::get(&labels_path),
                decode_project_labels_json
            ),
            self.read(
                target,
                operation,
                Request::get(&members_path),
                decode_project_members_json
            ),
        )?;
        let page_size = usize::try_from(PAGE_SIZE).unwrap_or(usize::MAX);
        let truncated = labels.len() >= page_size || assignees.len() >= page_size;
        Ok(IssueCandidates {
            labels: typed(operation, labels)?,
            assignees: typed(operation, assignees)?,
            truncated,
        })
    }
}

fn attach_reactions(
    comments: &mut [IssueComment],
    awards: Option<&crate::forge::source_control_gitlab::server_git_lab_merge_request_json::to_reactions::GitLabAwardEmojiPage>,
    operation: &str,
) -> Result<(), IssueTrackerError> {
    for comment in comments {
        let reactions = awards.and_then(|page| page.reactions_by_note_id.get(&comment.id));
        comment.reactions = Some(match reactions {
            Some(reactions) => typed(operation, reactions)?,
            None => Vec::new(),
        });
    }
    Ok(())
}

impl IssueTrackerApi for GitLabIssueTracker {
    fn kind(&self) -> &IssueTrackerKind {
        &self.kind
    }

    fn capabilities(&self) -> &IssueCapabilities {
        &self.capabilities
    }

    fn get_viewer<'a>(
        &'a self,
        cwd: &'a str,
        host: &'a str,
    ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
        Box::pin(self.viewer(Target { cwd, host }, "getViewer"))
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
        Box::pin(self.issue_list(input))
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
        Box::pin(self.detail(input))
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
        Some(Box::pin(self.move_to_state(input)))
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
