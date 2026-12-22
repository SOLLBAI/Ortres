#![allow(dead_code)]

//! Port of `packages/issue-tracker-vikunja/src/server/VikunjaIssueTracker.ts` lines 1–460:
//! Vikunja as a standalone self-hosted issue tracker. A scope is a Vikunja project ID (`"12"`),
//! and an issue key is the task's numeric ID (`"42"`). When a project has a Kanban view with
//! buckets, those buckets are offered as workflow states alongside Open/Done.
//!
//! `listIssues` and the operations after it lie past line 460 and are not here, so the
//! `StandaloneIssueTrackerApi` trait is not implemented yet.

use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::forge::issue_tracker_vikunja::server_vikunja_api::{
    KIND, VikunjaApi, VikunjaBucket, VikunjaCredentials, VikunjaReactionMap, VikunjaTask,
    VikunjaTaskComment, VikunjaUser,
};
use crate::forge::issue_tracker_vikunja::shared_issue_url::{
    VIKUNJA_DEFAULT_HOST, normalize_vikunja_base_url, vikunja_host_from_base_url, vikunja_task_url,
};
use crate::server_issue_tracker::{
    IssueActor, IssueCapabilities, IssueComment, IssueInvolvementFilter, IssueLabel, IssueReaction,
    IssueReactionContent, IssueState, IssueStateCategory, IssueTarget, IssueTrackerError,
    IssueTrackerErrorReason, IssueTrackerKind, IssueTrackerProbeResult, IssueTrackerScope,
    IssueViewerPermissions, StandaloneIssueTrackerCredential, StandaloneIssueTrackerDescriptor,
    TrackerIssueSummary,
};
use crate::server_pull_request_utils::to_iso_utc;

/// `DESCRIPTOR`.
pub fn descriptor() -> StandaloneIssueTrackerDescriptor {
    StandaloneIssueTrackerDescriptor {
        tracker: IssueTrackerKind(KIND.to_string()),
        display_name: "Vikunja".to_string(),
        host: VIKUNJA_DEFAULT_HOST.to_string(),
        scope_noun: "project".to_string(),
        requires_base_url: Some(true),
        base_url_placeholder: Some("https://vikunja.example.com".to_string()),
        credential: StandaloneIssueTrackerCredential {
            label: "API token".to_string(),
            help_url: None,
        },
    }
}

pub const CAPABILITIES: IssueCapabilities = IssueCapabilities {
    create: true,
    edit: true,
    comment: true,
    labels: true,
    assignees: true,
    reactions: true,
    templates: false,
    linked_pull_requests: false,
    events: false,
    search: true,
};

pub const VIEWER_PERMISSIONS: IssueViewerPermissions = IssueViewerPermissions {
    set_state: true,
    comment: true,
    edit: true,
    labels: true,
    assignees: true,
};

fn state(category: IssueStateCategory, name: &str) -> IssueState {
    IssueState {
        category,
        name: name.to_string(),
        close_reason: (category == IssueStateCategory::Closed).then(|| "completed".to_string()),
    }
}

/// `OPEN_STATE`.
pub fn open_state() -> IssueState {
    state(IssueStateCategory::Open, "Open")
}

/// `DONE_STATE`.
pub fn done_state() -> IssueState {
    state(IssueStateCategory::Closed, "Done")
}

pub const EPOCH_FALLBACK: &str = "1970-01-01T00:00:00.000Z";

pub const EMOJI_BY_CONTENT: [(IssueReactionContent, &str); 8] = [
    (IssueReactionContent::ThumbsUp, "👍"),
    (IssueReactionContent::ThumbsDown, "👎"),
    (IssueReactionContent::Laugh, "😄"),
    (IssueReactionContent::Hooray, "🎉"),
    (IssueReactionContent::Confused, "😕"),
    (IssueReactionContent::Heart, "❤️"),
    (IssueReactionContent::Rocket, "🚀"),
    (IssueReactionContent::Eyes, "👀"),
];

/// `CONTENT_BY_EMOJI.get`.
pub fn content_by_emoji(emoji: &str) -> Option<IssueReactionContent> {
    EMOJI_BY_CONTENT
        .iter()
        .find(|(_, known)| *known == emoji)
        .map(|(content, _)| *content)
}

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub fn parse_positive_int(raw: &str) -> Option<i64> {
    let trimmed = js_trim(raw);
    if !trimmed.starts_with(|first: char| ('1'..='9').contains(&first))
        || !trimmed.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    trimmed
        .parse::<i64>()
        .ok()
        .filter(|number| *number <= MAX_SAFE_INTEGER)
}

/// A JSON number spelled as `JSON.stringify` does: no fraction on a whole value.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER as f64 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// Go's zero `time.Time` serializes as `0001-01-01T00:00:00Z`; treat it as absent.
pub fn normalize_iso_timestamp(raw: Option<&str>) -> Option<String> {
    let trimmed = js_trim(raw?);
    if trimmed.is_empty() || trimmed.starts_with("0001-") {
        return None;
    }
    // `to_iso_utc` hands back what it cannot read, which then does not parse here either.
    let formatted = to_iso_utc(trimmed);
    formatted.parse::<jiff::Timestamp>().ok()?;
    Some(formatted)
}

pub fn normalize_hex_color(raw: Option<&str>) -> Option<String> {
    let trimmed = js_trim(raw?);
    if trimmed.is_empty() {
        return None;
    }
    Some(if trimmed.starts_with('#') {
        trimmed.to_string()
    } else {
        format!("#{trimmed}")
    })
}

/// The string of an optional, nullable field, trimmed; `None` when nothing is left.
fn filled(value: &Option<Option<String>>) -> Option<&str> {
    value
        .as_ref()?
        .as_deref()
        .map(js_trim)
        .filter(|text| !text.is_empty())
}

pub fn user_login(user: &VikunjaUser) -> String {
    filled(&user.username)
        .or_else(|| filled(&user.email))
        .or_else(|| filled(&user.name))
        .map_or_else(|| user.id.to_string(), str::to_string)
}

pub fn to_actor(user: &VikunjaUser) -> IssueActor {
    IssueActor {
        is_bot: None,
        login: user_login(user),
        name: filled(&user.name).map(str::to_string),
        avatar_url: None,
    }
}

pub fn to_reactions(
    reactions: Option<&VikunjaReactionMap>,
    viewer_id: Option<f64>,
) -> Vec<IssueReaction> {
    let Some(reactions) = reactions else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for (emoji, users) in reactions {
        let Some(content) = content_by_emoji(emoji) else {
            continue;
        };
        if users.is_empty() {
            continue;
        }
        let mut viewer_has_reacted = false;
        let mut actors = Vec::new();
        for user in users {
            if viewer_id == Some(user.id) {
                viewer_has_reacted = true;
            } else {
                actors.push(user_login(user));
            }
        }
        result.push(IssueReaction {
            content,
            count: u32::try_from(users.len()).unwrap_or(u32::MAX),
            actors,
            viewer_has_reacted,
        });
    }
    result
}

pub fn to_comment(comment: &VikunjaTaskComment, viewer_id: Option<f64>) -> IssueComment {
    IssueComment {
        id: comment.id.to_string(),
        author: comment.author.iter().flatten().next().map(to_actor),
        body: comment.comment.clone(),
        created_at: normalize_iso_timestamp(
            comment.created.iter().flatten().next().map(String::as_str),
        )
        .unwrap_or_else(|| EPOCH_FALLBACK.to_string()),
        url: None,
        reactions: Some(to_reactions(
            comment.reactions.iter().flatten().next(),
            viewer_id,
        )),
    }
}

#[derive(Debug, Clone)]
pub struct KanbanContext {
    pub done_bucket_id: Option<f64>,
    pub buckets: Vec<VikunjaBucket>,
}

pub fn states_for_project(kanban: Option<&KanbanContext>) -> Vec<IssueState> {
    let Some(kanban) = kanban.filter(|kanban| !kanban.buckets.is_empty()) else {
        return vec![open_state(), done_state()];
    };
    let mut ordered: Vec<&VikunjaBucket> = kanban.buckets.iter().collect();
    ordered.sort_by(|a, b| {
        a.position
            .unwrap_or(0.0)
            .total_cmp(&b.position.unwrap_or(0.0))
    });
    let mut states: Vec<IssueState> = ordered
        .into_iter()
        .map(|bucket| {
            let category = if kanban.done_bucket_id == Some(bucket.id) {
                IssueStateCategory::Closed
            } else {
                IssueStateCategory::Open
            };
            state(category, &bucket.title)
        })
        .collect();
    if !states
        .iter()
        .any(|state| state.category == IssueStateCategory::Closed)
    {
        states.push(done_state());
    }
    states
}

pub fn state_of_task(task: &VikunjaTask, kanban: Option<&KanbanContext>) -> IssueState {
    let done = task.done.unwrap_or(false);
    if let Some(kanban) = kanban
        && let Some(Some(bucket_id)) = task.bucket_id
        && bucket_id > 0.0
        && let Some(bucket) = kanban.buckets.iter().find(|entry| entry.id == bucket_id)
    {
        let category = if done || kanban.done_bucket_id == Some(bucket.id) {
            IssueStateCategory::Closed
        } else {
            IssueStateCategory::Open
        };
        return state(category, &bucket.title);
    }
    if done { done_state() } else { open_state() }
}

pub fn to_summary(
    task: &VikunjaTask,
    base_url: &str,
    kanban: Option<&KanbanContext>,
    comment_count_override: Option<usize>,
) -> TrackerIssueSummary {
    let timestamp = |value: &Option<Option<String>>| {
        normalize_iso_timestamp(value.iter().flatten().next().map(String::as_str))
    };
    let created_at = timestamp(&task.created).unwrap_or_else(|| EPOCH_FALLBACK.to_string());
    let updated_at = timestamp(&task.updated).unwrap_or_else(|| created_at.clone());
    let closed_at = task
        .done
        .unwrap_or(false)
        .then(|| timestamp(&task.done_at).unwrap_or_else(|| updated_at.clone()));
    let title = js_trim(&task.title);
    let comment_count = comment_count_override.map_or_else(
        || task.comment_count.flatten().unwrap_or(0.0).max(0.0) as u32,
        |count| u32::try_from(count).unwrap_or(u32::MAX),
    );
    TrackerIssueSummary {
        key: task.id.to_string(),
        display_key: filled(&task.identifier)
            .map_or_else(|| format!("#{}", task.id), str::to_string),
        title: if title.is_empty() {
            format!("Task #{}", task.id)
        } else {
            title.to_string()
        },
        url: vikunja_task_url(base_url, task.id as i64),
        author: task.created_by.iter().flatten().next().map(to_actor),
        state: state_of_task(task, kanban),
        created_at,
        updated_at,
        closed_at,
        assignees: task
            .assignees
            .iter()
            .flatten()
            .flatten()
            .map(to_actor)
            .collect(),
        labels: task
            .labels
            .iter()
            .flatten()
            .flatten()
            .map(|label| IssueLabel {
                name: label.title.clone(),
                color: normalize_hex_color(
                    label.hex_color.iter().flatten().next().map(String::as_str),
                ),
                description: None,
            })
            .collect(),
        comment_count,
    }
}

pub fn matches_involvement(task: &VikunjaTask, filter: &IssueInvolvementFilter) -> bool {
    let (IssueInvolvementFilter::Assigned { viewer }
    | IssueInvolvementFilter::Authored { viewer }
    | IssueInvolvementFilter::Mentioned { viewer }) = filter
    else {
        return true;
    };
    let viewer = viewer.to_lowercase();
    let assigned = || {
        task.assignees
            .iter()
            .flatten()
            .flatten()
            .any(|user| user_login(user).to_lowercase() == viewer)
    };
    match filter {
        IssueInvolvementFilter::Assigned { .. } => assigned(),
        IssueInvolvementFilter::Authored { .. } => task
            .created_by
            .iter()
            .flatten()
            .any(|user| user_login(user).to_lowercase() == viewer),
        _ => {
            let description = task.description.iter().flatten().next();
            let text = format!("{}\n{}", task.title, description.map_or("", String::as_str))
                .to_lowercase();
            text.contains(&format!("@{viewer}")) || assigned()
        }
    }
}

/// The `patch` of `buildUpdatePayload`.
#[derive(Debug, Clone, Default)]
pub struct TaskPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub done: Option<bool>,
    pub bucket_id: Option<f64>,
}

pub fn build_update_payload(existing: &VikunjaTask, patch: &TaskPatch) -> Value {
    let mut payload = Map::new();
    payload.insert("id".to_string(), number(existing.id));
    payload.insert("project_id".to_string(), number(existing.project_id));
    payload.insert(
        "title".to_string(),
        json!(patch.title.as_ref().unwrap_or(&existing.title)),
    );
    let description = patch
        .description
        .clone()
        .or_else(|| existing.description.clone().flatten())
        .unwrap_or_default();
    payload.insert("description".to_string(), Value::String(description));
    payload.insert(
        "done".to_string(),
        Value::Bool(patch.done.or(existing.done).unwrap_or(false)),
    );
    if let Some(bucket_id) = patch.bucket_id.or_else(|| existing.bucket_id.flatten()) {
        payload.insert("bucket_id".to_string(), number(bucket_id));
    }
    if let Some(priority) = existing.priority.flatten() {
        payload.insert("priority".to_string(), number(priority));
    }
    for (key, value) in [
        ("due_date", &existing.due_date),
        ("start_date", &existing.start_date),
        ("end_date", &existing.end_date),
    ] {
        if let Some(Some(date)) = value
            && !date.is_empty()
        {
            payload.insert(key.to_string(), json!(date));
        }
    }
    if let Some(percent) = existing.percent_done.flatten() {
        payload.insert("percent_done".to_string(), number(percent));
    }
    if let Some(Some(color)) = &existing.hex_color
        && !color.is_empty()
    {
        payload.insert("hex_color".to_string(), json!(color));
    }
    Value::Object(payload)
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

pub fn not_found(operation: &str) -> IssueTrackerError {
    error(
        operation,
        IssueTrackerErrorReason::NotFound,
        "Vikunja has no task with that ID, or this account cannot see it.".to_string(),
    )
}

pub fn failed(operation: &str, detail: String) -> IssueTrackerError {
    error(operation, IssueTrackerErrorReason::Failed, detail)
}

/// The `make` tracker over a `VikunjaApi`.
pub struct VikunjaIssueTracker {
    vikunja: Arc<dyn VikunjaApi>,
}

pub fn make(vikunja: Arc<dyn VikunjaApi>) -> VikunjaIssueTracker {
    VikunjaIssueTracker { vikunja }
}

impl VikunjaIssueTracker {
    pub(super) fn require_project_id(
        &self,
        operation: &str,
        scope: &str,
    ) -> Result<i64, IssueTrackerError> {
        parse_positive_int(scope).ok_or_else(|| {
            failed(
                operation,
                format!("Invalid Vikunja project ID \"{scope}\"."),
            )
        })
    }

    pub(super) fn require_task_id(
        &self,
        operation: &str,
        key: &str,
    ) -> Result<i64, IssueTrackerError> {
        parse_positive_int(key).ok_or_else(|| not_found(operation))
    }

    pub(super) async fn require_base_url(
        &self,
        operation: &str,
    ) -> Result<String, IssueTrackerError> {
        self.vikunja.resolve_base_url().await?.ok_or_else(|| {
            error(
                operation,
                IssueTrackerErrorReason::Unauthenticated,
                "Vikunja has no server URL configured on this server.".to_string(),
            )
        })
    }

    pub(super) async fn load_kanban(&self, project_id: f64) -> Option<KanbanContext> {
        let views = self.vikunja.list_project_views(project_id).await.ok()?;
        let view = views.into_iter().find(|view| view.view_kind == "kanban")?;
        let buckets = self.vikunja.list_buckets(project_id, view.id).await.ok()?;
        Some(KanbanContext {
            done_bucket_id: view.done_bucket_id.flatten().filter(|id| *id > 0.0),
            buckets,
        })
    }

    pub(super) async fn require_project_task(
        &self,
        operation: &str,
        input: &IssueTarget,
    ) -> Result<VikunjaTask, IssueTrackerError> {
        let project_id = self.require_project_id(operation, &input.scope)?;
        let task_id = self.require_task_id(operation, &input.key)?;
        let Some(task) = self.vikunja.get_task(task_id as f64).await? else {
            return Err(not_found(operation));
        };
        if task.project_id != project_id as f64 {
            return Err(failed(
                operation,
                format!(
                    "Task #{} belongs to Vikunja project {}, not {project_id}.",
                    task.id, task.project_id
                ),
            ));
        }
        Ok(task)
    }

    pub(super) async fn resolve_label_ids(
        &self,
        operation: &str,
        names: &[String],
    ) -> Result<Vec<f64>, IssueTrackerError> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let labels = self.vikunja.list_labels().await?.labels;
        names
            .iter()
            .map(|name| {
                let wanted = js_trim(name).to_lowercase();
                labels
                    .iter()
                    .find(|label| js_trim(&label.title).to_lowercase() == wanted)
                    .map(|label| label.id)
                    .ok_or_else(|| {
                        failed(operation, format!("Vikunja has no label named \"{name}\"."))
                    })
            })
            .collect()
    }

    pub(super) async fn resolve_assignee_ids(
        &self,
        operation: &str,
        project_id: f64,
        assignees: &[String],
    ) -> Result<Vec<f64>, IssueTrackerError> {
        if assignees.is_empty() {
            return Ok(Vec::new());
        }
        let users = self.vikunja.list_project_users(project_id).await?;
        assignees
            .iter()
            .map(|wanted| {
                let trimmed = js_trim(wanted);
                let lower = trimmed.to_lowercase();
                let is = |value: &Option<Option<String>>| {
                    value
                        .iter()
                        .flatten()
                        .any(|value| value.to_lowercase() == lower)
                };
                users
                    .iter()
                    .find(|user| {
                        user.id.to_string() == trimmed
                            || is(&user.username)
                            || is(&user.email)
                            || is(&user.name)
                    })
                    .map(|user| user.id)
                    .ok_or_else(|| {
                        failed(
                            operation,
                            format!("\"{wanted}\" is not a user on this Vikunja project."),
                        )
                    })
            })
            .collect()
    }

    pub async fn resolve_base_url(&self) -> Result<Option<String>, IssueTrackerError> {
        self.vikunja.resolve_base_url().await
    }

    pub async fn resolve_host(&self) -> Result<String, IssueTrackerError> {
        Ok(self.vikunja.resolve_base_url().await?.map_or_else(
            || VIKUNJA_DEFAULT_HOST.to_string(),
            |base_url| vikunja_host_from_base_url(&base_url),
        ))
    }

    pub async fn probe_credential(
        &self,
        token: &str,
        base_url: Option<&str>,
    ) -> Result<IssueTrackerProbeResult, IssueTrackerError> {
        let raw = match base_url {
            Some(base_url) => base_url.to_string(),
            None => self.vikunja.resolve_base_url().await?.unwrap_or_default(),
        };
        let Some(normalized) = normalize_vikunja_base_url(&raw) else {
            return Err(failed(
                "probeCredential",
                "Enter a valid Vikunja server URL (for example https://vikunja.example.com)."
                    .to_string(),
            ));
        };
        let credentials = VikunjaCredentials {
            token: token.to_string(),
            base_url: normalized.clone(),
        };
        let user = self.vikunja.viewer(Some(credentials.clone())).await?.user;
        let projects = self.vikunja.list_projects(Some(credentials)).await?;
        Ok(IssueTrackerProbeResult {
            account: user_login(&user),
            host: Some(vikunja_host_from_base_url(&normalized)),
            base_url: Some(normalized.clone()),
            workspace: Some(normalized),
            scopes: projects
                .into_iter()
                .filter(|project| project.id > 0.0 && !project.is_archived.unwrap_or(false))
                .map(|project| {
                    let title = js_trim(&project.title);
                    IssueTrackerScope {
                        key: project.id.to_string(),
                        name: if title.is_empty() {
                            format!("Project {}", project.id)
                        } else {
                            title.to_string()
                        },
                    }
                })
                .collect(),
        })
    }

    pub async fn get_viewer(&self) -> Result<String, IssueTrackerError> {
        Ok(user_login(&self.vikunja.viewer(None).await?.user))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::forge::issue_tracker_vikunja::server_vikunja_api::{
        VikunjaApiConfig, VikunjaApiLive, VikunjaHttp, VikunjaHttpResponse,
    };
    use crate::forge::source_control_core::server_issue_tracker_host::{
        IssueTrackerHost, IssueTrackerHostCredentials,
    };

    const BASE_URL: &str = "https://vikunja.example.com";

    fn sample_task() -> VikunjaTask {
        serde_json::from_value(json!({
            "id": 42,
            "project_id": 7,
            "identifier": "ENG-42",
            "title": "Ship Vikunja integration",
            "description": "Support self-hosted Vikunja instances.",
            "done": false,
            "done_at": "0001-01-01T00:00:00Z",
            "created": "2026-10-01T10:00:00Z",
            "updated": "2026-10-02T12:00:00Z",
            "created_by": { "id": 1, "username": "alice", "name": "Alice Doe" },
            "assignees": [{ "id": 2, "username": "bob", "name": "Bob Smith" }],
            "labels": [{ "id": 10, "title": "backend", "hex_color": "2563eb" }],
            "bucket_id": 101,
            "comment_count": 1,
            "reactions": { "👍": [
                { "id": 1, "username": "alice" },
                { "id": 2, "username": "bob" },
            ] },
        }))
        .unwrap()
    }

    fn kanban() -> KanbanContext {
        KanbanContext {
            done_bucket_id: Some(102.0),
            buckets: serde_json::from_value(json!([
                { "id": 101, "title": "In Progress", "position": 1 },
                { "id": 102, "title": "Done", "position": 2 },
            ]))
            .unwrap(),
        }
    }

    #[tokio::test]
    async fn probes_credentials_and_returns_non_archived_projects() {
        let host = IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(|_| async { Ok(None) }),
        };
        let http: VikunjaHttp = Arc::new(|request| {
            let body = if request.url.contains("/api/v1/user") {
                json!({ "id": 1, "username": "alice", "name": "Alice Doe" })
            } else {
                json!([
                    { "id": 7, "title": "Engineering", "identifier": "ENG", "is_archived": false },
                    { "id": 8, "title": "Archived", "identifier": "OLD", "is_archived": true },
                ])
            };
            Box::pin(async move {
                Ok(VikunjaHttpResponse {
                    status: 200,
                    headers: HashMap::new(),
                    text: Ok(body.to_string()),
                })
            })
        });
        let tracker = make(Arc::new(VikunjaApiLive::new(
            host,
            VikunjaApiConfig::default(),
            http,
        )));
        let result = tracker
            .probe_credential("tk_secret", Some("https://vikunja.example.com/"))
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({
                "account": "alice",
                "host": "vikunja.example.com",
                "baseUrl": BASE_URL,
                "workspace": BASE_URL,
                "scopes": [{ "key": "7", "name": "Engineering" }],
            })
        );
    }

    #[test]
    fn summarizes_a_task_in_its_kanban_bucket() {
        let summary = to_summary(&sample_task(), BASE_URL, Some(&kanban()), None);
        assert_eq!(summary.key, "42");
        assert_eq!(summary.display_key, "ENG-42");
        assert_eq!(summary.url, "https://vikunja.example.com/tasks/42");
        assert_eq!(
            summary.state,
            state(IssueStateCategory::Open, "In Progress")
        );
        assert_eq!(summary.created_at, "2026-10-01T10:00:00.000Z");
        assert_eq!(summary.closed_at, None);
        assert_eq!(summary.labels[0].color.as_deref(), Some("#2563eb"));
        assert_eq!(summary.comment_count, 1);
    }

    #[test]
    fn offers_the_buckets_as_states_and_groups_reactions() {
        assert_eq!(
            states_for_project(Some(&kanban())),
            [state(IssueStateCategory::Open, "In Progress"), done_state()]
        );
        assert_eq!(states_for_project(None), [open_state(), done_state()]);
        let task = sample_task();
        assert_eq!(
            to_reactions(task.reactions.iter().flatten().next(), Some(1.0)),
            [IssueReaction {
                content: IssueReactionContent::ThumbsUp,
                count: 2,
                actors: vec!["bob".to_string()],
                viewer_has_reacted: true,
            }]
        );
    }

    #[test]
    fn writes_whole_numbers_without_a_fraction() {
        let patch = TaskPatch {
            done: Some(true),
            bucket_id: Some(102.0),
            ..TaskPatch::default()
        };
        assert_eq!(
            build_update_payload(&sample_task(), &patch),
            json!({
                "id": 42,
                "project_id": 7,
                "title": "Ship Vikunja integration",
                "description": "Support self-hosted Vikunja instances.",
                "done": true,
                "bucket_id": 102,
            })
        );
    }
}
