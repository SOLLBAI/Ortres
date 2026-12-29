#![allow(dead_code)]
//! Port of `packages/issue-tracker-vikunja/src/server/VikunjaApi.ts` lines 1-454.
//! Vikunja REST API v1 client, authenticated with a Bearer API token and pointed at the user's
//! self-hosted Vikunja instance URL saved in Settings. The methods of lines 455-624 are in
//! `server_vikunja_api/list_project_users.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::issue_tracker_vikunja::list_project_users::{
    CreateTaskInput, ListLabelsResult, ListTasksInput, ListTasksResult,
};
use crate::forge::issue_tracker_vikunja::shared_issue_url::{
    VIKUNJA_KIND, normalize_vikunja_base_url,
};
use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHost;
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpRequest, direct_http_client, fetch_http_client, read_limited_text,
};
use crate::server_issue_tracker::{
    BoxFuture, IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind,
};

pub const KIND: &str = VIKUNJA_KIND;

/// The error of an answer over the limit.
const TOO_LARGE: &str = "Vikunja sent a response too large to read.";

const INVALID_BASE_URL: &str =
    "Enter a valid Vikunja server URL (for example https://vikunja.example.com).";

/// `VikunjaApiConfig`.
#[derive(Debug, Clone, Default)]
pub struct VikunjaApiConfig {
    pub fallback_base_url: String,
}

impl VikunjaApiConfig {
    pub fn from_env() -> Self {
        Self {
            fallback_base_url: std::env::var("ORTRES_VIKUNJA_URL").unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VikunjaUser {
    pub id: f64,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub username: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub email: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaLabel {
    pub id: f64,
    pub title: String,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub hex_color: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaProjectView {
    pub id: f64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<f64>,
    pub view_kind: String,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_bucket_id: Option<Option<f64>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub done_bucket_id: Option<Option<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaBucket {
    pub id: f64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_view_id: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaProject {
    pub id: f64,
    pub title: String,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub identifier: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_archived: Option<bool>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub views: Option<Option<Vec<VikunjaProjectView>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaTask {
    pub id: f64,
    pub project_id: f64,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub identifier: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<f64>,
    pub title: String,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<bool>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub done_at: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub created: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub updated: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub created_by: Option<Option<VikunjaUser>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub assignees: Option<Option<Vec<VikunjaUser>>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub labels: Option<Option<Vec<VikunjaLabel>>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub bucket_id: Option<Option<f64>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub comment_count: Option<Option<f64>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub reactions: Option<Option<VikunjaReactionMap>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub priority: Option<Option<f64>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub due_date: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub start_date: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub end_date: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub percent_done: Option<Option<f64>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub hex_color: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaTaskComment {
    pub id: f64,
    pub comment: String,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub author: Option<Option<VikunjaUser>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub created: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub updated: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub reactions: Option<Option<VikunjaReactionMap>>,
}

/// `VikunjaReactionMap`: reaction to the users who left it, in answer order.
pub type VikunjaReactionMap = IndexMap<String, Vec<VikunjaUser>>;

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone)]
pub struct VikunjaCredentials {
    pub token: String,
    pub base_url: String,
}

/// `viewer`'s answer.
#[derive(Debug, Clone)]
pub struct VikunjaViewer {
    pub user: VikunjaUser,
    pub base_url: String,
}

/// The `VikunjaApi` service.
pub trait VikunjaApi: Send + Sync {
    fn resolve_base_url(&self) -> BoxFuture<'_, Result<Option<String>, IssueTrackerError>>;
    fn viewer(
        &self,
        credentials: Option<VikunjaCredentials>,
    ) -> BoxFuture<'_, Result<VikunjaViewer, IssueTrackerError>>;
    fn list_projects(
        &self,
        credentials: Option<VikunjaCredentials>,
    ) -> BoxFuture<'_, Result<Vec<VikunjaProject>, IssueTrackerError>>;
    fn get_project(
        &self,
        project_id: f64,
    ) -> BoxFuture<'_, Result<Option<VikunjaProject>, IssueTrackerError>>;
    fn list_project_views(
        &self,
        project_id: f64,
    ) -> BoxFuture<'_, Result<Vec<VikunjaProjectView>, IssueTrackerError>>;
    fn list_buckets(
        &self,
        project_id: f64,
        view_id: f64,
    ) -> BoxFuture<'_, Result<Vec<VikunjaBucket>, IssueTrackerError>>;
    fn list_project_users(
        &self,
        project_id: f64,
    ) -> BoxFuture<'_, Result<Vec<VikunjaUser>, IssueTrackerError>>;
    fn list_labels(&self) -> BoxFuture<'_, Result<ListLabelsResult, IssueTrackerError>>;
    fn list_tasks(
        &self,
        input: ListTasksInput,
    ) -> BoxFuture<'_, Result<ListTasksResult, IssueTrackerError>>;
    fn get_task(
        &self,
        task_id: f64,
    ) -> BoxFuture<'_, Result<Option<VikunjaTask>, IssueTrackerError>>;
    fn create_task(
        &self,
        project_id: f64,
        input: CreateTaskInput,
    ) -> BoxFuture<'_, Result<VikunjaTask, IssueTrackerError>>;
    fn update_task(
        &self,
        task_id: f64,
        task: Value,
    ) -> BoxFuture<'_, Result<VikunjaTask, IssueTrackerError>>;
    fn list_comments(
        &self,
        task_id: f64,
    ) -> BoxFuture<'_, Result<Vec<VikunjaTaskComment>, IssueTrackerError>>;
    fn create_comment(
        &self,
        task_id: f64,
        comment: String,
    ) -> BoxFuture<'_, Result<VikunjaTaskComment, IssueTrackerError>>;
    fn set_task_labels(
        &self,
        task_id: f64,
        label_ids: Vec<f64>,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>>;
    fn set_task_assignees(
        &self,
        task_id: f64,
        user_ids: Vec<f64>,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>>;
    /// `kind` is `tasks` or `comments`.
    fn add_reaction(
        &self,
        kind: &'static str,
        id: f64,
        value: String,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>>;
    /// `kind` is `tasks` or `comments`.
    fn delete_reaction(
        &self,
        kind: &'static str,
        id: f64,
        value: String,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>>;
}

fn fail(operation: &str, reason: IssueTrackerErrorReason, detail: &str) -> IssueTrackerError {
    IssueTrackerError {
        tracker: IssueTrackerKind(KIND.to_string()),
        operation: operation.to_string(),
        reason,
        detail: detail.to_string(),
        retry_at: None,
        cause: None,
    }
}

fn fail_with_cause(operation: &str, detail: &str, cause: String) -> IssueTrackerError {
    IssueTrackerError {
        cause: Some(cause),
        ..fail(operation, IssueTrackerErrorReason::Failed, detail)
    }
}

/// `decodeErrorMessage`: the trimmed `message` of an error body, when it has one.
fn decode_error_message(text: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Body {
        message: Option<String>,
    }
    let message = serde_json::from_str::<Body>(text).ok()?.message?;
    let trimmed = ortres_shared::js_text::js_trim(&message);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub fn decode<T: DeserializeOwned>(operation: &str, data: Value) -> Result<T, IssueTrackerError> {
    serde_json::from_value(data).map_err(|error| {
        fail_with_cause(
            operation,
            "Vikunja returned an unexpected response shape.",
            error.to_string(),
        )
    })
}

fn decode_user(data: Value) -> Result<VikunjaUser, IssueTrackerError> {
    decode("viewer", data)
}

fn decode_projects(data: Value) -> Result<Vec<VikunjaProject>, IssueTrackerError> {
    decode::<Option<Vec<VikunjaProject>>>("listProjects", data).map(Option::unwrap_or_default)
}

fn decode_project(data: Value) -> Result<VikunjaProject, IssueTrackerError> {
    decode("getProject", data)
}

fn decode_project_views(data: Value) -> Result<Vec<VikunjaProjectView>, IssueTrackerError> {
    decode::<Option<Vec<VikunjaProjectView>>>("listProjectViews", data)
        .map(Option::unwrap_or_default)
}

fn decode_buckets(data: Value) -> Result<Vec<VikunjaBucket>, IssueTrackerError> {
    decode::<Option<Vec<VikunjaBucket>>>("listBuckets", data).map(Option::unwrap_or_default)
}

fn decode_labels(data: Value) -> Result<Vec<VikunjaLabel>, IssueTrackerError> {
    decode::<Option<Vec<VikunjaLabel>>>("listLabels", data).map(Option::unwrap_or_default)
}

pub fn parse_total_pages(headers: &HashMap<String, String>) -> usize {
    let raw = headers
        .get("x-pagination-total-pages")
        .map(|value| ortres_shared::js_text::js_trim(value))
        .unwrap_or("1");
    match raw.parse::<usize>() {
        Ok(pages) if pages >= 1 && raw.bytes().all(|b| b.is_ascii_digit()) => pages,
        _ => 1,
    }
}

/// Seconds from now, or an HTTP date in the future.
fn parse_retry_after(value: Option<&str>, now_ms: i64) -> Option<i64> {
    let trimmed = ortres_shared::js_text::js_trim(value?);
    if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let seconds = trimmed.parse::<i64>().ok().filter(|seconds| *seconds > 0)?;
        return seconds.checked_mul(1000)?.checked_add(now_ms);
    }
    let timestamp = jiff::fmt::rfc2822::DateTimeParser::new()
        .parse_timestamp(trimmed)
        .ok()
        .or_else(|| trimmed.parse::<jiff::Timestamp>().ok())?
        .as_millisecond();
    (timestamp > now_ms).then_some(timestamp)
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

#[derive(Debug, Clone)]
pub struct VikunjaHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct VikunjaHttpResponse {
    pub status: u16,
    /// Header names in lower case.
    pub headers: HashMap<String, String>,
    /// The body, or why it could not be read.
    pub text: Result<String, String>,
}

/// The `HttpClient` dependency. An `Err` means the server was not reached.
pub type VikunjaHttp = Arc<
    dyn Fn(VikunjaHttpRequest) -> BoxFuture<'static, Result<VikunjaHttpResponse, String>>
        + Send
        + Sync,
>;

pub fn reqwest_http() -> VikunjaHttp {
    Arc::new(|request| Box::pin(send(request)))
}

async fn send(request: VikunjaHttpRequest) -> Result<VikunjaHttpResponse, String> {
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut headers: Vec<(String, String)> = (request.headers.into_iter())
        .map(|(name, value)| (name.to_string(), value))
        .collect();
    if request.body.is_some() {
        headers.push(("content-type".to_string(), "application/json".to_string()));
    }
    let request = HttpRequest {
        method,
        url: request.url,
        headers,
        body: request.body.map(|body| body.to_string().into_bytes()),
    };
    let response = fetch_http_client(direct_http_client())(request).await?;
    let status = response.status;
    let text = match read_limited_text(response.body).await {
        // The status of a refusal says more than the size of its page.
        Ok((_, true)) if (200..300).contains(&status) => Err(TOO_LARGE.to_string()),
        read => read.map(|(text, _)| text),
    };
    Ok(VikunjaHttpResponse {
        status,
        headers: response.headers,
        text,
    })
}

#[derive(Clone)]
pub struct VikunjaApiClient {
    pub base_url: String,
    pub token: String,
    http: VikunjaHttp,
}

impl std::fmt::Debug for VikunjaApiClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VikunjaApiClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

type JsonAnswer = (Value, HashMap<String, String>, String);

impl VikunjaApiClient {
    pub fn new(base_url: String, token: String) -> Result<Self, IssueTrackerError> {
        let Some(normalized) = normalize_vikunja_base_url(&base_url) else {
            return Err(fail(
                "config",
                IssueTrackerErrorReason::Failed,
                INVALID_BASE_URL,
            ));
        };
        Ok(Self {
            base_url: normalized,
            token,
            http: reqwest_http(),
        })
    }

    pub fn with_http(mut self, http: VikunjaHttp) -> Self {
        self.http = http;
        self
    }

    /// `requestJson` with the path as the operation name.
    pub async fn request_json(
        &self,
        method: &str,
        path: &str,
        query: Option<&[(&str, String)]>,
        body: Option<Value>,
    ) -> Result<JsonAnswer, IssueTrackerError> {
        self.request(path, method, path, query, body).await
    }

    /// `requestJson`, up to the JSON value the caller decodes.
    async fn request(
        &self,
        operation: &str,
        method: &str,
        path: &str,
        query: Option<&[(&str, String)]>,
        body: Option<Value>,
    ) -> Result<JsonAnswer, IssueTrackerError> {
        let unreachable = format!("Could not reach Vikunja at {}.", self.base_url);
        let mut url = reqwest::Url::parse(&format!("{}/api/v1{}", self.base_url, path))
            .map_err(|error| fail_with_cause(operation, &unreachable, error.to_string()))?;
        if let Some(query) = query.filter(|query| !query.is_empty()) {
            url.query_pairs_mut().extend_pairs(query);
        }
        let response = (self.http)(VikunjaHttpRequest {
            method: method.to_string(),
            url: url.to_string(),
            headers: vec![
                ("authorization", format!("Bearer {}", self.token)),
                ("accept", "application/json".to_string()),
                ("user-agent", "t3code".to_string()),
            ],
            body,
        })
        .await
        .map_err(|cause| fail_with_cause(operation, &unreachable, cause))?;

        let status = response.status;
        if status == 401 || status == 403 {
            return Err(fail(
                operation,
                IssueTrackerErrorReason::Unauthenticated,
                "Vikunja rejected the API token.",
            ));
        }
        if status == 404 {
            return Err(fail(
                operation,
                IssueTrackerErrorReason::NotFound,
                "Vikunja returned 404 Not Found.",
            ));
        }
        if status == 429 {
            let retry_after = response.headers.get("retry-after").map(String::as_str);
            return Err(IssueTrackerError {
                retry_at: parse_retry_after(retry_after, now_ms()).map(|at| at as f64),
                ..fail(
                    operation,
                    IssueTrackerErrorReason::RateLimited,
                    "Vikunja's rate limit was reached.",
                )
            });
        }
        let text = response.text.map_err(|cause| {
            let detail = match cause.as_str() {
                TOO_LARGE => TOO_LARGE,
                _ => "Vikunja returned an unreadable response.",
            };
            fail_with_cause(operation, detail, cause)
        })?;
        if !(200..300).contains(&status) {
            let detail = decode_error_message(&text)
                .unwrap_or_else(|| format!("Vikunja returned HTTP {status}."));
            return Err(fail(operation, IssueTrackerErrorReason::Failed, &detail));
        }
        let data = if ortres_shared::js_text::js_trim(&text).is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).map_err(|error| {
                fail_with_cause(
                    operation,
                    "Vikunja returned an unexpected response shape.",
                    error.to_string(),
                )
            })?
        };
        Ok((data, response.headers, self.base_url.clone()))
    }

    pub async fn viewer(&self) -> Result<VikunjaViewer, IssueTrackerError> {
        let (data, _, base_url) = self.request("viewer", "GET", "/user", None, None).await?;
        Ok(VikunjaViewer {
            user: decode_user(data)?,
            base_url,
        })
    }

    pub async fn list_projects(&self) -> Result<Vec<VikunjaProject>, IssueTrackerError> {
        let mut projects = Vec::new();
        for page in 1..=10usize {
            let query = [
                ("page", page.to_string()),
                ("per_page", "50".to_string()),
                ("is_archived", "false".to_string()),
            ];
            let (data, headers, _) = self
                .request("listProjects", "GET", "/projects", Some(&query), None)
                .await?;
            let items = decode_projects(data)?;
            let empty = items.is_empty();
            projects.extend(items);
            if page >= parse_total_pages(&headers) || empty {
                break;
            }
        }
        Ok(projects)
    }

    pub async fn get_project(
        &self,
        project_id: f64,
    ) -> Result<Option<VikunjaProject>, IssueTrackerError> {
        let path = format!("/projects/{project_id}");
        match self.request("getProject", "GET", &path, None, None).await {
            Ok((data, _, _)) => decode_project(data).map(Some),
            Err(error) if error.reason == IssueTrackerErrorReason::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn list_project_views(
        &self,
        project_id: f64,
    ) -> Result<Vec<VikunjaProjectView>, IssueTrackerError> {
        let path = format!("/projects/{project_id}/views");
        let (data, _, _) = self
            .request("listProjectViews", "GET", &path, None, None)
            .await?;
        decode_project_views(data)
    }

    pub async fn list_buckets(
        &self,
        project_id: f64,
        view_id: f64,
    ) -> Result<Vec<VikunjaBucket>, IssueTrackerError> {
        let path = format!("/projects/{project_id}/views/{view_id}/buckets");
        let (data, _, _) = self
            .request("listBuckets", "GET", &path, None, None)
            .await?;
        decode_buckets(data)
    }

    pub async fn list_labels(&self) -> Result<(Vec<VikunjaLabel>, bool), IssueTrackerError> {
        let mut labels = Vec::new();
        let max_pages = 5usize;
        let mut truncated = false;
        for page in 1..=max_pages {
            let query = [("page", page.to_string()), ("per_page", "50".to_string())];
            let (data, headers, _) = self
                .request("listLabels", "GET", "/labels", Some(&query), None)
                .await?;
            let items = decode_labels(data)?;
            let empty = items.is_empty();
            labels.extend(items);
            if page >= parse_total_pages(&headers) || empty {
                break;
            }
            truncated = page == max_pages;
        }
        Ok((labels, truncated))
    }
}

/// `make`: the service, reading the saved token and server URL on every call.
pub struct VikunjaApiLive {
    host: IssueTrackerHost,
    config: VikunjaApiConfig,
    http: VikunjaHttp,
}

impl VikunjaApiLive {
    pub fn new(host: IssueTrackerHost, config: VikunjaApiConfig, http: VikunjaHttp) -> Self {
        Self { host, config, http }
    }

    async fn base_url(&self) -> Result<Option<String>, IssueTrackerError> {
        let kind = IssueTrackerKind(KIND.to_string());
        let stored = self.host.credentials.get_base_url(&kind).await?;
        let raw = stored.as_deref().unwrap_or(&self.config.fallback_base_url);
        Ok(normalize_vikunja_base_url(raw))
    }

    /// `requireCredentials`, as a client ready to make the call.
    async fn client(
        &self,
        operation: &str,
        credentials: Option<VikunjaCredentials>,
    ) -> Result<VikunjaApiClient, IssueTrackerError> {
        let (token, base_url) = match credentials {
            Some(given) => {
                let Some(base_url) = normalize_vikunja_base_url(&given.base_url) else {
                    return Err(fail(
                        operation,
                        IssueTrackerErrorReason::Failed,
                        INVALID_BASE_URL,
                    ));
                };
                (given.token, base_url)
            }
            None => {
                let kind = IssueTrackerKind(KIND.to_string());
                let token = self.host.credentials.get(&kind).await?;
                let base_url = self.base_url().await?;
                let Some(token) = token else {
                    return Err(fail(
                        operation,
                        IssueTrackerErrorReason::Unauthenticated,
                        "Vikunja is not connected on this server.",
                    ));
                };
                let Some(base_url) = base_url else {
                    return Err(fail(
                        operation,
                        IssueTrackerErrorReason::Unauthenticated,
                        "Vikunja has no server URL configured on this server.",
                    ));
                };
                (token, base_url)
            }
        };
        Ok(VikunjaApiClient {
            base_url,
            token,
            http: self.http.clone(),
        })
    }
}

/// Names the failing call as TS does; the part 2 client methods report the path.
fn named<T>(operation: &str, result: Result<T, IssueTrackerError>) -> Result<T, IssueTrackerError> {
    result.map_err(|error| IssueTrackerError {
        operation: operation.to_string(),
        ..error
    })
}

fn answered<T>(operation: &str, value: Option<T>) -> Result<T, IssueTrackerError> {
    value.ok_or_else(|| {
        fail(
            operation,
            IssueTrackerErrorReason::Failed,
            "Vikunja returned an unexpected response shape.",
        )
    })
}

impl VikunjaApi for VikunjaApiLive {
    fn resolve_base_url(&self) -> BoxFuture<'_, Result<Option<String>, IssueTrackerError>> {
        Box::pin(async move { self.base_url().await })
    }

    fn viewer(
        &self,
        credentials: Option<VikunjaCredentials>,
    ) -> BoxFuture<'_, Result<VikunjaViewer, IssueTrackerError>> {
        Box::pin(async move { self.client("viewer", credentials).await?.viewer().await })
    }

    fn list_projects(
        &self,
        credentials: Option<VikunjaCredentials>,
    ) -> BoxFuture<'_, Result<Vec<VikunjaProject>, IssueTrackerError>> {
        Box::pin(async move {
            self.client("listProjects", credentials)
                .await?
                .list_projects()
                .await
        })
    }

    fn get_project(
        &self,
        project_id: f64,
    ) -> BoxFuture<'_, Result<Option<VikunjaProject>, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("getProject", None).await?;
            named("getProject", client.get_project(project_id).await)
        })
    }

    fn list_project_views(
        &self,
        project_id: f64,
    ) -> BoxFuture<'_, Result<Vec<VikunjaProjectView>, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("listProjectViews", None).await?;
            named(
                "listProjectViews",
                client.list_project_views(project_id).await,
            )
        })
    }

    fn list_buckets(
        &self,
        project_id: f64,
        view_id: f64,
    ) -> BoxFuture<'_, Result<Vec<VikunjaBucket>, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("listBuckets", None).await?;
            named(
                "listBuckets",
                client.list_buckets(project_id, view_id).await,
            )
        })
    }

    fn list_project_users(
        &self,
        project_id: f64,
    ) -> BoxFuture<'_, Result<Vec<VikunjaUser>, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("listProjectUsers", None).await?;
            named(
                "listProjectUsers",
                client.list_project_users(project_id).await,
            )
        })
    }

    fn list_labels(&self) -> BoxFuture<'_, Result<ListLabelsResult, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("listLabels", None).await?;
            let (labels, truncated) = client.list_labels().await?;
            Ok(ListLabelsResult { labels, truncated })
        })
    }

    fn list_tasks(
        &self,
        input: ListTasksInput,
    ) -> BoxFuture<'_, Result<ListTasksResult, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("listTasks", None).await?;
            named("listTasks", client.list_tasks(&input).await)
        })
    }

    fn get_task(
        &self,
        task_id: f64,
    ) -> BoxFuture<'_, Result<Option<VikunjaTask>, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("getTask", None).await?;
            named("getTask", client.get_task(task_id).await)
        })
    }

    fn create_task(
        &self,
        project_id: f64,
        input: CreateTaskInput,
    ) -> BoxFuture<'_, Result<VikunjaTask, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("createTask", None).await?;
            let task = named("createTask", client.create_task(project_id, &input).await)?;
            answered("createTask", task)
        })
    }

    fn update_task(
        &self,
        task_id: f64,
        task: Value,
    ) -> BoxFuture<'_, Result<VikunjaTask, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("updateTask", None).await?;
            let task = named("updateTask", client.update_task(task_id, task).await)?;
            answered("updateTask", task)
        })
    }

    fn list_comments(
        &self,
        task_id: f64,
    ) -> BoxFuture<'_, Result<Vec<VikunjaTaskComment>, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("listComments", None).await?;
            named("listComments", client.list_comments(task_id).await)
        })
    }

    fn create_comment(
        &self,
        task_id: f64,
        comment: String,
    ) -> BoxFuture<'_, Result<VikunjaTaskComment, IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("createComment", None).await?;
            let created = named(
                "createComment",
                client.create_comment(task_id, &comment).await,
            )?;
            answered("createComment", created)
        })
    }

    fn set_task_labels(
        &self,
        task_id: f64,
        label_ids: Vec<f64>,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("setTaskLabels", None).await?;
            named(
                "setTaskLabels",
                client.set_task_labels(task_id, &label_ids).await,
            )
        })
    }

    fn set_task_assignees(
        &self,
        task_id: f64,
        user_ids: Vec<f64>,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("setTaskAssignees", None).await?;
            named(
                "setTaskAssignees",
                client.set_task_assignees(task_id, &user_ids).await,
            )
        })
    }

    fn add_reaction(
        &self,
        kind: &'static str,
        id: f64,
        value: String,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("addReaction", None).await?;
            named("addReaction", client.add_reaction(kind, id, &value).await)
        })
    }

    fn delete_reaction(
        &self,
        kind: &'static str,
        id: f64,
        value: String,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>> {
        Box::pin(async move {
            let client = self.client("deleteReaction", None).await?;
            named(
                "deleteReaction",
                client.delete_reaction(kind, id, &value).await,
            )
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHostCredentials;
    use crate::forge::source_control_github::server_git_hub_rest::DEFAULT_MAX_RESPONSE_BYTES;
    use crate::test_web::{TestWeb, reply, serve};

    fn host(token: Option<&'static str>, base_url: Option<&'static str>) -> IssueTrackerHost {
        IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(move |_| async move {
                Ok(token.map(str::to_string))
            })
            .with_base_url(move |_| async move { Ok(base_url.map(str::to_string)) }),
        }
    }

    type Seen = Arc<Mutex<Vec<VikunjaHttpRequest>>>;

    fn http(status: u16, body: &'static str) -> (VikunjaHttp, Seen) {
        let seen = Seen::default();
        let record = seen.clone();
        let http: VikunjaHttp = Arc::new(move |request| {
            record.lock().unwrap().push(request);
            Box::pin(async move {
                Ok(VikunjaHttpResponse {
                    status,
                    headers: HashMap::new(),
                    text: Ok(body.to_string()),
                })
            })
        });
        (http, seen)
    }

    fn api(host: IssueTrackerHost, http: VikunjaHttp) -> VikunjaApiLive {
        VikunjaApiLive::new(host, VikunjaApiConfig::default(), http)
    }

    #[tokio::test]
    async fn viewer_signs_the_request_with_the_saved_credentials() {
        let (http, seen) = http(200, r#"{"id":1,"username":"ada","name":null}"#);
        let api = api(host(Some("tk"), Some("https://v.example.com")), http);
        let viewer = api.viewer(None).await.unwrap();
        assert_eq!(viewer.base_url, "https://v.example.com");
        assert_eq!(viewer.user.name, Some(None));
        let request = seen.lock().unwrap().remove(0);
        assert_eq!(request.url, "https://v.example.com/api/v1/user");
        assert_eq!(
            request.headers[0],
            ("authorization", "Bearer tk".to_string())
        );
    }

    fn client(web: &TestWeb) -> VikunjaApiClient {
        VikunjaApiClient::new(web.origin.clone(), "tk".to_string()).unwrap()
    }

    #[tokio::test]
    async fn the_token_stays_on_its_origin_when_an_answer_redirects() {
        let other = serve(|_| reply(200, &[], "{}")).await;
        let elsewhere = format!("{}/stolen", other.origin);
        let web = serve(move |request| match request.path.as_str() {
            "/api/v1/near" => reply(307, &[("location", "/api/v1/moved")], ""),
            "/api/v1/away" => reply(307, &[("location", elsewhere.as_str())], ""),
            _ => reply(200, &[], "{}"),
        })
        .await;
        let body = serde_json::json!({ "title": "t" });
        for path in ["/near", "/away"] {
            client(&web)
                .request_json("PUT", path, None, Some(body.clone()))
                .await
                .unwrap();
        }
        let sent = web.requests();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[1].path, "/api/v1/moved");
        assert_eq!(sent[1].headers["authorization"], "Bearer tk");
        assert_eq!(sent[1].headers["content-type"], "application/json");
        assert_eq!(sent[1].body, body.to_string());
        let sent = other.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].method, "PUT");
        assert!(!sent[0].headers.contains_key("authorization"));
        assert!(!sent[0].headers.contains_key("referer"));
    }

    #[tokio::test]
    async fn an_answer_over_the_limit_is_refused_as_too_large() {
        let web = serve(|request| {
            let status = if request.path == "/api/v1/broken" {
                500
            } else {
                200
            };
            reply(status, &[], &"x".repeat(DEFAULT_MAX_RESPONSE_BYTES + 1))
        })
        .await;
        let read = async |path: &str| {
            client(&web)
                .request_json("GET", path, None, None)
                .await
                .unwrap_err()
        };
        let error = read("/user").await;
        assert_eq!(error.detail, "Vikunja sent a response too large to read.");
        assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
        assert_eq!(read("/broken").await.detail, "Vikunja returned HTTP 500.");
    }

    #[tokio::test]
    async fn missing_credentials_are_unauthenticated() {
        let (http, _) = http(200, "[]");
        let none = api(host(None, None), http.clone());
        let error = none.list_projects(None).await.unwrap_err();
        assert_eq!(error.detail, "Vikunja is not connected on this server.");
        let no_url = api(host(Some("tk"), None), http.clone());
        let error = no_url.get_project(1.0).await.unwrap_err();
        assert_eq!(
            error.detail,
            "Vikunja has no server URL configured on this server."
        );
        let error = no_url
            .viewer(Some(VikunjaCredentials {
                token: "tk".to_string(),
                base_url: String::new(),
            }))
            .await
            .unwrap_err();
        assert_eq!(error.detail, INVALID_BASE_URL);
    }

    #[tokio::test]
    async fn statuses_map_to_tracker_errors() {
        let saved = || host(Some("tk"), Some("https://v.example.com"));
        let check = async |status, body| {
            let (http, _) = http(status, body);
            api(saved(), http)
                .list_project_views(3.0)
                .await
                .unwrap_err()
        };
        assert_eq!(
            check(401, "").await.detail,
            "Vikunja rejected the API token."
        );
        assert_eq!(
            check(404, "").await.detail,
            "Vikunja returned 404 Not Found."
        );
        assert_eq!(
            check(429, "").await.reason,
            IssueTrackerErrorReason::RateLimited
        );
        assert_eq!(check(400, r#"{"message":" no "}"#).await.detail, "no");
        assert_eq!(check(500, "x").await.detail, "Vikunja returned HTTP 500.");
        let shape = check(200, "{}").await;
        assert_eq!(
            shape.detail,
            "Vikunja returned an unexpected response shape."
        );
        assert_eq!(shape.operation, "listProjectViews");
        let (not_found, _) = http(404, "");
        assert!(
            api(saved(), not_found)
                .get_project(1.0)
                .await
                .unwrap()
                .is_none()
        );
        let (empty, _) = http(200, "  ");
        assert!(
            api(saved(), empty)
                .list_buckets(1.0, 2.0)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn total_pages_and_retry_after_follow_the_headers() {
        let mut headers = HashMap::new();
        assert_eq!(parse_total_pages(&headers), 1);
        for (raw, pages) in [("3", 3), (" 4 ", 4), ("0", 1), ("+2", 1), ("abc", 1)] {
            headers.insert("x-pagination-total-pages".to_string(), raw.to_string());
            assert_eq!(parse_total_pages(&headers), pages);
        }
        assert_eq!(parse_retry_after(Some("5"), 1_000), Some(6_000));
        assert_eq!(parse_retry_after(Some("0"), 1_000), None);
        assert_eq!(
            parse_retry_after(Some("Thu, 01 Jan 1970 00:00:10 GMT"), 1_000),
            Some(10_000)
        );
        assert_eq!(parse_retry_after(None, 1_000), None);
    }

    #[test]
    fn client_new_validates_base_url() {
        let client =
            VikunjaApiClient::new("https://example.com/api/v1".to_string(), "tok".to_string())
                .unwrap();
        assert_eq!(client.base_url, "https://example.com");
        assert!(VikunjaApiClient::new("not a url".to_string(), "tok".to_string()).is_err());
    }
}
