#![allow(dead_code)]
//! Port of `packages/issue-tracker-linear/src/server/LinearApi.ts`: Linear's GraphQL API, signed
//! with the API key saved in Settings. A rate-limit refusal arrives as HTTP 429 or as a
//! `RATELIMITED` GraphQL error on a 400; both map to `rate-limited`.

use std::collections::HashMap;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::forge::issue_tracker_linear::shared_issue_url::LINEAR_KIND;
use crate::forge::source_control_core::server_issue_tracker_host::IssueTrackerHost;
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpRequest, direct_http_client, fetch_http_client, read_limited_text,
};
use crate::server_issue_tracker::{
    BoxFuture, IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind,
};

#[allow(unused_imports)]
pub use crate::forge::issue_tracker_linear::server_linear_issue_tracker::{
    LinearAttachment, LinearBot, LinearComment, LinearHistoryEntry, LinearIssue, LinearLabel,
    LinearReaction, LinearUser, LinearWorkflowState,
};

pub const KIND: &str = LINEAR_KIND;
pub const DEFAULT_API_URL: &str = "https://api.linear.app/graphql";

/// The error of an answer over the limit.
const TOO_LARGE: &str = "Linear sent a response too large to read.";

/// `IssueFilter`, sent as is. The generated schema type is not ported.
pub type IssueFilter = Value;

/// `LinearApi.graphql`: the operations the client sends.
const DOCUMENT: &str = r#"fragment LinearUser on User {
  id
  name
  displayName
  email
  avatarUrl
}

fragment LinearBot on ActorBot {
  name
  userDisplayName
  avatarUrl
}

fragment LinearWorkflowState on WorkflowState {
  id
  name
  type
  position
}

fragment LinearLabel on IssueLabel {
  id
  name
  color
}

fragment LinearTeamLabel on IssueLabel {
  ...LinearLabel
  description
}

fragment LinearReaction on Reaction {
  id
  emoji
  user {
    ...LinearUser
  }
}

fragment LinearComment on Comment {
  id
  body
  createdAt
  url
  user {
    ...LinearUser
  }
  botActor {
    ...LinearBot
  }
  reactions {
    ...LinearReaction
  }
}

fragment LinearIssue on Issue {
  id
  identifier
  number
  title
  url
  createdAt
  updatedAt
  completedAt
  canceledAt
  state {
    ...LinearWorkflowState
  }
  team {
    key
  }
  creator {
    ...LinearUser
  }
  botActor {
    ...LinearBot
  }
  assignee {
    ...LinearUser
  }
  labels {
    nodes {
      ...LinearLabel
    }
  }
}

fragment LinearPageInfo on PageInfo {
  hasNextPage
  endCursor
}

query T3Viewer {
  viewer {
    ...LinearUser
  }
  organization {
    urlKey
  }
  teams(first: 250) {
    nodes {
      id
      key
      name
    }
  }
}

query T3Issues($first: Int!, $after: String, $filter: IssueFilter!, $orderBy: PaginationOrderBy!) {
  issues(first: $first, after: $after, filter: $filter, orderBy: $orderBy) {
    nodes {
      ...LinearIssue
    }
    pageInfo {
      ...LinearPageInfo
    }
  }
}

query T3Issue($id: String!, $comments: Int!) {
  issue(id: $id) {
    ...LinearIssue
    description
    team {
      states(first: 100) {
        nodes {
          ...LinearWorkflowState
        }
      }
    }
    comments(first: $comments, orderBy: createdAt) {
      nodes {
        ...LinearComment
      }
      pageInfo {
        ...LinearPageInfo
      }
    }
    reactions {
      ...LinearReaction
    }
    attachments(first: 50) {
      nodes {
        url
        title
        sourceType
        metadata
      }
    }
    history(first: 100, orderBy: createdAt) {
      nodes {
        id
        createdAt
        actor {
          ...LinearUser
        }
        botActor {
          ...LinearBot
        }
        fromState {
          ...LinearWorkflowState
        }
        toState {
          ...LinearWorkflowState
        }
        fromAssignee {
          ...LinearUser
        }
        toAssignee {
          ...LinearUser
        }
        addedLabels {
          ...LinearLabel
        }
        removedLabels {
          ...LinearLabel
        }
        fromTitle
        toTitle
      }
    }
  }
}

query T3Comments($id: String!, $first: Int!, $after: String) {
  issue(id: $id) {
    comments(first: $first, after: $after, orderBy: createdAt) {
      nodes {
        ...LinearComment
      }
      pageInfo {
        ...LinearPageInfo
      }
    }
  }
}

query T3Team($key: String!) {
  teams(first: 1, filter: { key: { eq: $key } }) {
    nodes {
      id
      key
      name
      states(first: 100) {
        nodes {
          ...LinearWorkflowState
        }
        pageInfo {
          ...LinearPageInfo
        }
      }
      labels(first: 250) {
        nodes {
          ...LinearTeamLabel
        }
        pageInfo {
          ...LinearPageInfo
        }
      }
      members(first: 250) {
        nodes {
          ...LinearUser
        }
        pageInfo {
          ...LinearPageInfo
        }
      }
      templates {
        nodes {
          id
          name
          description
          content
          type
          hasFormFields
          templateData
        }
      }
    }
  }
  issueLabels(first: 250, filter: { team: { null: true } }) {
    nodes {
      ...LinearTeamLabel
    }
    pageInfo {
      ...LinearPageInfo
    }
  }
}

mutation T3IssueCreate($input: IssueCreateInput!) {
  issueCreate(input: $input) {
    success
    issue {
      identifier
      url
    }
  }
}

mutation T3IssueUpdate($id: String!, $input: IssueUpdateInput!) {
  issueUpdate(id: $id, input: $input) {
    success
  }
}

mutation T3CommentCreate($input: CommentCreateInput!) {
  commentCreate(input: $input) {
    success
  }
}

mutation T3ReactionCreate($input: ReactionCreateInput!) {
  reactionCreate(input: $input) {
    success
  }
}

mutation T3ReactionDelete($id: String!) {
  reactionDelete(id: $id) {
    success
  }
}

query T3IssueReactions($id: String!) {
  issue(id: $id) {
    reactions {
      ...LinearReaction
    }
  }
}

query T3CommentReactions($id: String!) {
  comment(id: $id) {
    issue {
      id
    }
    reactions {
      ...LinearReaction
    }
  }
}
"#;

/// `LinearApiConfig`.
#[derive(Debug, Clone)]
pub struct LinearApiConfig {
    pub api_url: String,
}

impl LinearApiConfig {
    pub fn from_env() -> Self {
        Self {
            api_url: std::env::var("ORTRES_LINEAR_API_URL")
                .unwrap_or_else(|_| DEFAULT_API_URL.to_string()),
        }
    }
}

fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Template data sent as JSON string or object by Linear.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LinearTemplateData {
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_data: Option<Value>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub label_ids: Option<Option<Vec<String>>>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub assignee_id: Option<Option<String>>,
}

#[derive(Debug, Clone)]
pub struct LinearTemplate {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub content: Option<String>,
    pub has_form_fields: bool,
    pub template_data: LinearTemplateData,
}

/// A team's template with its `type`.
#[derive(Debug, Clone)]
pub struct LinearTeamTemplate {
    pub template_type: String,
    pub template: LinearTemplate,
}

impl std::ops::Deref for LinearTeamTemplate {
    type Target = LinearTemplate;

    fn deref(&self) -> &LinearTemplate {
        &self.template
    }
}

/// `decodeTemplateData`: the data as a JSON string or an object; anything else is empty.
fn decode_template_data(raw: &Value) -> LinearTemplateData {
    let parsed = match raw {
        Value::String(text) => serde_json::from_str::<Value>(text).ok(),
        other => Some(other.clone()),
    };
    parsed
        .filter(Value::is_object)
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Deserialize)]
pub struct LinearTeamLabel {
    pub id: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearPageInfo {
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

/// A GraphQL connection read without its page info.
#[derive(Debug, Clone, Deserialize)]
pub struct LinearNodes<T> {
    pub nodes: Vec<T>,
}

/// A GraphQL connection.
#[derive(Debug, Clone, Deserialize)]
pub struct LinearConnection<T> {
    pub nodes: Vec<T>,
    #[serde(rename = "pageInfo")]
    pub page_info: LinearPageInfo,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LinearViewerTeam {
    pub id: String,
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct LinearViewer {
    pub viewer: LinearUser,
    /// The workspace's URL key, the first path segment of its issue links.
    pub workspace: String,
    pub teams: Vec<LinearViewerTeam>,
}

#[derive(Debug, Clone)]
pub struct LinearListIssuesInput {
    pub filter: IssueFilter,
    pub first: u32,
    pub after: Option<String>,
    /// `updatedAt` or `createdAt`.
    pub order_by: &'static str,
}

#[derive(Debug, Clone)]
pub struct LinearIssuePage {
    pub nodes: Vec<LinearIssue>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LinearCommentPage {
    pub nodes: Vec<LinearComment>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LinearIssueTeam {
    pub key: String,
    pub states: LinearNodes<LinearWorkflowState>,
}

/// `LinearIssueDetail`.
#[derive(Debug, Clone, Deserialize)]
pub struct LinearIssueDetail {
    #[serde(flatten)]
    pub issue: LinearIssue,
    pub description: Option<String>,
    pub team: LinearIssueTeam,
    pub comments: LinearConnection<LinearComment>,
    pub reactions: Vec<LinearReaction>,
    pub attachments: LinearNodes<LinearAttachment>,
    pub history: LinearNodes<LinearHistoryEntry>,
}

/// `LinearTeamDetail`, with its templates read.
#[derive(Debug, Clone)]
pub struct LinearTeamDetail {
    pub id: String,
    pub key: String,
    pub name: String,
    pub states: LinearConnection<LinearWorkflowState>,
    pub labels: LinearConnection<LinearTeamLabel>,
    pub members: LinearConnection<LinearUser>,
    pub templates: LinearNodes<LinearTeamTemplate>,
}

/// The team with the workspace-wide labels that any of its issues may also carry.
#[derive(Debug, Clone)]
pub struct LinearTeamScope {
    pub team: LinearTeamDetail,
    pub workspace_labels: Vec<LinearTeamLabel>,
    /// Linear had more than one page of something; a missing label or member may still exist.
    pub truncated: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LinearCreatedIssue {
    pub identifier: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct LinearIssueReactions {
    /// The issue the reactions hang off: the one asked for, or the comment's own.
    pub issue_id: Option<String>,
    pub reactions: Vec<LinearReaction>,
}

/// The `LinearApi` service.
pub trait LinearApi: Send + Sync {
    /// Who a credential is, and the teams it reaches. Takes the token so it can vet a new one.
    fn viewer(
        &self,
        token: Option<String>,
    ) -> BoxFuture<'_, Result<LinearViewer, IssueTrackerError>>;
    fn list_issues(
        &self,
        input: LinearListIssuesInput,
    ) -> BoxFuture<'_, Result<LinearIssuePage, IssueTrackerError>>;
    /// `None` when Linear has no issue by that identifier, or the credential cannot see it.
    fn get_issue(
        &self,
        identifier: String,
        comments: u32,
    ) -> BoxFuture<'_, Result<Option<LinearIssueDetail>, IssueTrackerError>>;
    fn get_comments(
        &self,
        identifier: String,
        first: u32,
        after: String,
    ) -> BoxFuture<'_, Result<LinearCommentPage, IssueTrackerError>>;
    fn get_team(
        &self,
        key: String,
    ) -> BoxFuture<'_, Result<Option<LinearTeamScope>, IssueTrackerError>>;
    /// `input` is an `IssueCreateInput`.
    fn create_issue(
        &self,
        input: Value,
    ) -> BoxFuture<'_, Result<LinearCreatedIssue, IssueTrackerError>>;
    /// `input` is an `IssueUpdateInput`.
    fn update_issue(
        &self,
        identifier: String,
        input: Value,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>>;
    /// `input` is a `CommentCreateInput`.
    fn create_comment(&self, input: Value) -> BoxFuture<'_, Result<(), IssueTrackerError>>;
    fn create_reaction(
        &self,
        issue_id: Option<String>,
        comment_id: Option<String>,
        emoji: String,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>>;
    fn delete_reaction(&self, id: String) -> BoxFuture<'_, Result<(), IssueTrackerError>>;
    /// Reactions on an issue (by identifier) or a comment (by id), to find the viewer's own.
    fn list_reactions(
        &self,
        issue_id: Option<String>,
        comment_id: Option<String>,
    ) -> BoxFuture<'_, Result<LinearIssueReactions, IssueTrackerError>>;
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

#[derive(Debug, Clone, Deserialize)]
pub struct GraphQLError {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub extensions: Option<Value>,
}

/// The reasons of a `GraphQLClientError` this adapter tells apart.
#[derive(Debug, Clone)]
pub enum GraphQLClientErrorReason {
    ResponseError {
        status: Option<u16>,
        errors: Vec<GraphQLError>,
        headers: HashMap<String, String>,
    },
    TransportError {
        status: Option<u16>,
        headers: HashMap<String, String>,
        cause: Option<String>,
    },
    /// An answer that does not fit the operation.
    Other { cause: String },
}

fn has_code(errors: &[GraphQLError], code: &str) -> bool {
    errors.iter().any(|error| {
        error
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get("code"))
            .and_then(Value::as_str)
            == Some(code)
    })
}

/// Linear's reset headers are UTC epoch milliseconds, not the seconds-from-now of `Retry-After`.
fn reset_at_from_header(value: Option<&str>, now: i64) -> Option<i64> {
    let text = ortres_shared::js_text::js_trim(value?);
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let reset_at: i64 = text.parse().ok()?;
    (reset_at <= 9_007_199_254_740_991 && reset_at > now).then_some(reset_at)
}

/// Linear's answer as the tracker's error. Linear writes its messages for people.
fn to_tracker_error(
    operation: &str,
    error: &GraphQLClientErrorReason,
    now: i64,
) -> IssueTrackerError {
    let failed = |detail: &str| fail(operation, IssueTrackerErrorReason::Failed, detail);
    let (status, errors, headers) = match error {
        GraphQLClientErrorReason::ResponseError {
            status,
            errors,
            headers,
        } => (*status, errors.as_slice(), headers),
        GraphQLClientErrorReason::TransportError {
            status, headers, ..
        } => (*status, [].as_slice(), headers),
        GraphQLClientErrorReason::Other { cause } => {
            return IssueTrackerError {
                cause: Some(cause.clone()),
                ..failed("Linear returned an unexpected body.")
            };
        }
    };
    if status == Some(429) || has_code(errors, "RATELIMITED") {
        let reset = headers
            .get("x-ratelimit-requests-reset")
            .or_else(|| headers.get("x-ratelimit-complexity-reset"))
            .map(String::as_str);
        return IssueTrackerError {
            retry_at: reset_at_from_header(reset, now).map(|at| at as f64),
            ..fail(
                operation,
                IssueTrackerErrorReason::RateLimited,
                "Linear's rate limit was reached.",
            )
        };
    }
    if matches!(status, Some(401 | 403)) || has_code(errors, "AUTHENTICATION_ERROR") {
        return fail(
            operation,
            IssueTrackerErrorReason::Unauthenticated,
            "Linear rejected the API key.",
        );
    }
    match error {
        GraphQLClientErrorReason::TransportError { cause, .. } => match status {
            None => IssueTrackerError {
                cause: cause.clone(),
                ..failed(match cause.as_deref() {
                    Some(TOO_LARGE) => TOO_LARGE,
                    _ => "Linear could not be reached.",
                })
            },
            Some(status) => failed(&format!(
                "Linear returned HTTP {status} with an unexpected body."
            )),
        },
        _ => {
            let message = errors
                .first()
                .map(|error| ortres_shared::js_text::js_trim(&error.message))
                .filter(|message| !message.is_empty());
            failed(message.unwrap_or("Linear refused the request."))
        }
    }
}

fn next_cursor(page_info: &LinearPageInfo) -> Option<String> {
    page_info
        .end_cursor
        .clone()
        .filter(|_| page_info.has_next_page)
}

/// The named operation with the fragments it uses.
fn operation_document(name: &str) -> String {
    let blocks: Vec<&str> = DOCUMENT.trim().split("\n\n").collect();
    let declares = |block: &str, kind: &str, name: &str| {
        block
            .strip_prefix(kind)
            .and_then(|rest| rest.strip_prefix(name))
            .is_some_and(|rest| rest.starts_with([' ', '(']))
    };
    let mut picked: Vec<&str> = blocks
        .iter()
        .copied()
        .filter(|block| declares(block, "query ", name) || declares(block, "mutation ", name))
        .collect();
    let mut index = 0;
    while index < picked.len() {
        for spread in picked[index].split("...").skip(1) {
            let fragment: String = spread
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            let found = blocks
                .iter()
                .find(|block| declares(block, "fragment ", &fragment));
            if let Some(found) = found
                && !picked.contains(found)
            {
                picked.push(found);
            }
        }
        index += 1;
    }
    picked.join("\n\n")
}

#[derive(Debug, Clone)]
pub struct LinearHttpRequest {
    pub url: String,
    /// The `authorization` header. A personal API key goes as is; `Bearer` is for OAuth.
    pub authorization: String,
    pub body: Value,
}

#[derive(Debug, Clone)]
pub struct LinearHttpResponse {
    pub status: u16,
    /// Header names in lower case.
    pub headers: HashMap<String, String>,
    pub body: String,
}

/// The `HttpClient` dependency. An `Err` means Linear was not reached.
pub type LinearHttp = Arc<
    dyn Fn(LinearHttpRequest) -> BoxFuture<'static, Result<LinearHttpResponse, String>>
        + Send
        + Sync,
>;

pub fn reqwest_http() -> LinearHttp {
    Arc::new(|request| Box::pin(send(request)))
}

async fn send(request: LinearHttpRequest) -> Result<LinearHttpResponse, String> {
    let accept = "application/graphql-response+json, application/json";
    let headers = [
        ("authorization", request.authorization),
        ("accept", accept.to_string()),
        ("content-type", "application/json".to_string()),
    ];
    let request = HttpRequest {
        method: reqwest::Method::POST,
        url: request.url,
        headers: headers
            .map(|(name, value)| (name.to_string(), value))
            .to_vec(),
        body: Some(request.body.to_string().into_bytes()),
    };
    let response = fetch_http_client(direct_http_client())(request).await?;
    let (body, truncated) = read_limited_text(response.body).await?;
    // The status of a refusal says more than the size of its page.
    if truncated && (200..300).contains(&response.status) {
        return Err(TOO_LARGE.to_string());
    }
    Ok(LinearHttpResponse {
        status: response.status,
        headers: response.headers,
        body,
    })
}

/// The `data` of a GraphQL answer, or why there is none.
fn read_answer<T: DeserializeOwned>(
    response: LinearHttpResponse,
) -> Result<T, GraphQLClientErrorReason> {
    let LinearHttpResponse {
        status,
        headers,
        body,
    } = response;
    let content_type = headers
        .get("content-type")
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    let parsed = (content_type.contains("application/graphql-response+json")
        || content_type.contains("application/json"))
    .then(|| serde_json::from_str::<Value>(&body).ok())
    .flatten();
    let errors: Vec<GraphQLError> = parsed
        .as_ref()
        .and_then(|value| value.get("errors"))
        .and_then(|errors| serde_json::from_value(errors.clone()).ok())
        .unwrap_or_default();
    if !errors.is_empty() {
        return Err(GraphQLClientErrorReason::ResponseError {
            status: Some(status),
            errors,
            headers,
        });
    }
    let data = parsed.and_then(|mut value| value.get_mut("data").map(Value::take));
    match data {
        Some(data) if (200..300).contains(&status) => {
            serde_json::from_value(data).map_err(|error| GraphQLClientErrorReason::Other {
                cause: error.to_string(),
            })
        }
        _ => Err(GraphQLClientErrorReason::TransportError {
            status: Some(status),
            headers,
            cause: None,
        }),
    }
}

#[derive(Deserialize)]
struct Success {
    success: bool,
}

/// `make`: the service, reading the saved API key on every call.
pub struct LinearApiLive {
    config: LinearApiConfig,
    host: IssueTrackerHost,
    http: LinearHttp,
}

impl LinearApiLive {
    pub fn new(config: LinearApiConfig, host: IssueTrackerHost, http: LinearHttp) -> Self {
        Self { config, host, http }
    }

    async fn stored_token(&self, operation: &str) -> Result<String, IssueTrackerError> {
        let kind = IssueTrackerKind(KIND.to_string());
        self.host.credentials.get(&kind).await?.ok_or_else(|| {
            fail(
                operation,
                IssueTrackerErrorReason::Unauthenticated,
                "Linear is not connected on this server.",
            )
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        operation: &str,
        name: &str,
        variables: Value,
        token: Option<String>,
    ) -> Result<T, IssueTrackerError> {
        let token = match token {
            Some(token) => token,
            None => self.stored_token(operation).await?,
        };
        let answer = (self.http)(LinearHttpRequest {
            url: self.config.api_url.clone(),
            authorization: token,
            body: json!({
                "query": operation_document(name),
                "operationName": name,
                "variables": variables,
            }),
        })
        .await;
        answer
            .map_err(|cause| GraphQLClientErrorReason::TransportError {
                status: None,
                headers: HashMap::new(),
                cause: Some(cause),
            })
            .and_then(read_answer)
            .map_err(|error| {
                to_tracker_error(operation, &error, jiff::Timestamp::now().as_millisecond())
            })
    }

    /// A mutation whose answer is only `success`, under `field`.
    async fn apply(
        &self,
        operation: &str,
        name: &str,
        field: &str,
        variables: Value,
    ) -> Result<(), IssueTrackerError> {
        let data: HashMap<String, Success> = self.call(operation, name, variables, None).await?;
        if data.get(field).is_some_and(|result| result.success) {
            Ok(())
        } else {
            Err(fail(
                operation,
                IssueTrackerErrorReason::Failed,
                "Linear did not apply the change.",
            ))
        }
    }
}

#[derive(Deserialize)]
struct RawTemplate {
    id: String,
    name: String,
    description: Option<String>,
    content: Option<String>,
    #[serde(rename = "type")]
    template_type: String,
    #[serde(rename = "hasFormFields")]
    has_form_fields: bool,
    #[serde(rename = "templateData", default)]
    template_data: Value,
}

#[derive(Deserialize)]
struct RawTeam {
    id: String,
    key: String,
    name: String,
    states: LinearConnection<LinearWorkflowState>,
    labels: LinearConnection<LinearTeamLabel>,
    members: LinearConnection<LinearUser>,
    templates: LinearNodes<RawTemplate>,
}

#[derive(Deserialize)]
struct TeamData {
    teams: LinearNodes<RawTeam>,
    #[serde(rename = "issueLabels")]
    issue_labels: LinearConnection<LinearTeamLabel>,
}

fn to_team_scope(data: TeamData) -> Option<LinearTeamScope> {
    let team = data.teams.nodes.into_iter().next()?;
    let truncated = team.states.page_info.has_next_page
        || team.labels.page_info.has_next_page
        || team.members.page_info.has_next_page
        || data.issue_labels.page_info.has_next_page;
    let templates = team
        .templates
        .nodes
        .into_iter()
        .map(|raw| LinearTeamTemplate {
            template_type: raw.template_type,
            template: LinearTemplate {
                id: raw.id,
                name: raw.name,
                description: raw.description,
                content: raw.content,
                has_form_fields: raw.has_form_fields,
                template_data: decode_template_data(&raw.template_data),
            },
        })
        .collect();
    Some(LinearTeamScope {
        team: LinearTeamDetail {
            id: team.id,
            key: team.key,
            name: team.name,
            states: team.states,
            labels: team.labels,
            members: team.members,
            templates: LinearNodes { nodes: templates },
        },
        workspace_labels: data.issue_labels.nodes,
        truncated,
    })
}

/// Linear answers an unknown identifier with an error and no data, not with null.
fn is_unknown_issue(error: &IssueTrackerError) -> bool {
    error.reason == IssueTrackerErrorReason::Failed
        && error.detail.to_ascii_lowercase().contains("not found")
}

impl LinearApi for LinearApiLive {
    fn viewer(
        &self,
        token: Option<String>,
    ) -> BoxFuture<'_, Result<LinearViewer, IssueTrackerError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Organization {
                #[serde(rename = "urlKey")]
                url_key: String,
            }
            #[derive(Deserialize)]
            struct Data {
                viewer: LinearUser,
                organization: Organization,
                teams: LinearNodes<LinearViewerTeam>,
            }
            let data: Data = self.call("viewer", "T3Viewer", json!({}), token).await?;
            Ok(LinearViewer {
                viewer: data.viewer,
                workspace: data.organization.url_key,
                teams: data.teams.nodes,
            })
        })
    }

    fn list_issues(
        &self,
        input: LinearListIssuesInput,
    ) -> BoxFuture<'_, Result<LinearIssuePage, IssueTrackerError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Data {
                issues: LinearConnection<LinearIssue>,
            }
            let variables = json!({
                "first": input.first,
                "after": input.after,
                "filter": input.filter,
                "orderBy": input.order_by,
            });
            let data: Data = self.call("listIssues", "T3Issues", variables, None).await?;
            Ok(LinearIssuePage {
                next_cursor: next_cursor(&data.issues.page_info),
                nodes: data.issues.nodes,
            })
        })
    }

    fn get_issue(
        &self,
        identifier: String,
        comments: u32,
    ) -> BoxFuture<'_, Result<Option<LinearIssueDetail>, IssueTrackerError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Data {
                issue: Option<LinearIssueDetail>,
            }
            let variables = json!({ "id": identifier, "comments": comments });
            match self
                .call::<Data>("getIssue", "T3Issue", variables, None)
                .await
            {
                Ok(data) => Ok(data.issue),
                Err(error) if is_unknown_issue(&error) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    fn get_comments(
        &self,
        identifier: String,
        first: u32,
        after: String,
    ) -> BoxFuture<'_, Result<LinearCommentPage, IssueTrackerError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Issue {
                comments: LinearConnection<LinearComment>,
            }
            #[derive(Deserialize)]
            struct Data {
                issue: Option<Issue>,
            }
            let variables = json!({ "id": identifier, "first": first, "after": after });
            let data: Data = self
                .call("getComments", "T3Comments", variables, None)
                .await?;
            let Some(issue) = data.issue else {
                return Err(fail(
                    "getComments",
                    IssueTrackerErrorReason::NotFound,
                    "This issue no longer exists.",
                ));
            };
            Ok(LinearCommentPage {
                next_cursor: next_cursor(&issue.comments.page_info),
                nodes: issue.comments.nodes,
            })
        })
    }

    fn get_team(
        &self,
        key: String,
    ) -> BoxFuture<'_, Result<Option<LinearTeamScope>, IssueTrackerError>> {
        Box::pin(async move {
            let data: TeamData = self
                .call("getTeam", "T3Team", json!({ "key": key }), None)
                .await?;
            Ok(to_team_scope(data))
        })
    }

    fn create_issue(
        &self,
        input: Value,
    ) -> BoxFuture<'_, Result<LinearCreatedIssue, IssueTrackerError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Created {
                success: bool,
                issue: Option<LinearCreatedIssue>,
            }
            #[derive(Deserialize)]
            struct Data {
                #[serde(rename = "issueCreate")]
                issue_create: Created,
            }
            let data: Data = self
                .call(
                    "createIssue",
                    "T3IssueCreate",
                    json!({ "input": input }),
                    None,
                )
                .await?;
            data.issue_create
                .issue
                .filter(|_| data.issue_create.success)
                .ok_or_else(|| {
                    fail(
                        "createIssue",
                        IssueTrackerErrorReason::Failed,
                        "Linear did not create the issue.",
                    )
                })
        })
    }

    fn update_issue(
        &self,
        identifier: String,
        input: Value,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>> {
        Box::pin(async move {
            self.apply(
                "updateIssue",
                "T3IssueUpdate",
                "issueUpdate",
                json!({ "id": identifier, "input": input }),
            )
            .await
        })
    }

    fn create_comment(&self, input: Value) -> BoxFuture<'_, Result<(), IssueTrackerError>> {
        Box::pin(async move {
            self.apply(
                "createComment",
                "T3CommentCreate",
                "commentCreate",
                json!({ "input": input }),
            )
            .await
        })
    }

    fn create_reaction(
        &self,
        issue_id: Option<String>,
        comment_id: Option<String>,
        emoji: String,
    ) -> BoxFuture<'_, Result<(), IssueTrackerError>> {
        Box::pin(async move {
            let input = match comment_id {
                None => json!({ "issueId": issue_id, "emoji": emoji }),
                Some(comment_id) => json!({ "commentId": comment_id, "emoji": emoji }),
            };
            self.apply(
                "createReaction",
                "T3ReactionCreate",
                "reactionCreate",
                json!({ "input": input }),
            )
            .await
        })
    }

    fn delete_reaction(&self, id: String) -> BoxFuture<'_, Result<(), IssueTrackerError>> {
        Box::pin(async move {
            self.apply(
                "deleteReaction",
                "T3ReactionDelete",
                "reactionDelete",
                json!({ "id": id }),
            )
            .await
        })
    }

    fn list_reactions(
        &self,
        issue_id: Option<String>,
        comment_id: Option<String>,
    ) -> BoxFuture<'_, Result<LinearIssueReactions, IssueTrackerError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            struct Reactions {
                reactions: Vec<LinearReaction>,
            }
            #[derive(Deserialize)]
            struct IssueData {
                issue: Reactions,
            }
            #[derive(Deserialize)]
            struct Parent {
                id: String,
            }
            #[derive(Deserialize)]
            struct Comment {
                issue: Option<Parent>,
                reactions: Vec<LinearReaction>,
            }
            #[derive(Deserialize)]
            struct CommentData {
                comment: Comment,
            }
            let Some(comment_id) = comment_id else {
                let variables = json!({ "id": issue_id.as_deref().unwrap_or("") });
                let data: IssueData = self
                    .call("listReactions", "T3IssueReactions", variables, None)
                    .await?;
                return Ok(LinearIssueReactions {
                    issue_id,
                    reactions: data.issue.reactions,
                });
            };
            let variables = json!({ "id": comment_id });
            let data: CommentData = self
                .call("listReactions", "T3CommentReactions", variables, None)
                .await?;
            Ok(LinearIssueReactions {
                issue_id: data.comment.issue.map(|issue| issue.id),
                reactions: data.comment.reactions,
            })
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
    use crate::test_web::{reply, serve};

    type Seen = Arc<Mutex<Vec<LinearHttpRequest>>>;

    fn api(token: Option<&'static str>, status: u16, body: &'static str) -> (LinearApiLive, Seen) {
        let seen = Seen::default();
        let record = seen.clone();
        let http: LinearHttp = Arc::new(move |request| {
            record.lock().unwrap().push(request);
            Box::pin(async move {
                Ok(LinearHttpResponse {
                    status,
                    headers: HashMap::from([
                        ("content-type".to_string(), "application/json".to_string()),
                        (
                            "x-ratelimit-requests-reset".to_string(),
                            "9000000000000".to_string(),
                        ),
                    ]),
                    body: body.to_string(),
                })
            })
        });
        let host = IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(move |_| async move {
                Ok(token.map(str::to_string))
            }),
        };
        let config = LinearApiConfig {
            api_url: DEFAULT_API_URL.to_string(),
        };
        (LinearApiLive::new(config, host, http), seen)
    }

    #[tokio::test]
    async fn the_key_goes_as_is_and_a_missing_one_is_refused() {
        let (stored, seen) = api(
            Some("lin_key"),
            200,
            r#"{"data":{"teams":{"nodes":[]},"issueLabels":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}"#,
        );
        assert!(stored.get_team("ENG".to_string()).await.unwrap().is_none());
        let request = seen.lock().unwrap().remove(0);
        assert_eq!(request.authorization, "lin_key");
        assert_eq!(request.body["operationName"], "T3Team");
        assert_eq!(request.body["variables"], json!({ "key": "ENG" }));
        let (none, _) = api(None, 200, "{}");
        let error = none.viewer(None).await.unwrap_err();
        assert_eq!(error.detail, "Linear is not connected on this server.");
        assert_eq!(error.reason, IssueTrackerErrorReason::Unauthenticated);
    }

    /// The service over its real client, for an `api_url` of the test's own.
    fn live(api_url: String) -> LinearApiLive {
        let host = IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(|_| async {
                Ok(Some("lin_key".to_string()))
            }),
        };
        LinearApiLive::new(LinearApiConfig { api_url }, host, reqwest_http())
    }

    const APPLIED: &str = r#"{"data":{"reactionDelete":{"success":true}}}"#;
    const JSON: &[(&str, &str)] = &[("content-type", "application/json")];

    #[tokio::test]
    async fn the_key_stays_on_its_origin_when_an_answer_redirects() {
        let other = serve(|_| reply(200, JSON, APPLIED)).await;
        let elsewhere = format!("{}/stolen", other.origin);
        let linear = serve(move |request| match request.path.as_str() {
            "/graphql" => reply(307, &[("location", "/moved")], ""),
            "/away" => reply(307, &[("location", elsewhere.as_str())], ""),
            _ => reply(200, JSON, APPLIED),
        })
        .await;

        let api = live(format!("{}/graphql", linear.origin));
        api.delete_reaction("r".to_string()).await.unwrap();
        let sent = linear.requests();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1].path, "/moved");
        assert_eq!(sent[1].headers["authorization"], "lin_key");
        assert_eq!(sent[1].headers["content-type"], "application/json");
        assert_eq!(sent[1].body, sent[0].body);

        let api = live(format!("{}/away", linear.origin));
        api.delete_reaction("r".to_string()).await.unwrap();
        let sent = other.requests();
        assert_eq!(sent.len(), 1);
        assert!(!sent[0].headers.contains_key("authorization"));
        assert!(!sent[0].headers.contains_key("referer"));
    }

    #[tokio::test]
    async fn an_answer_over_the_limit_is_refused_as_too_large() {
        let linear = serve(|request| {
            let status = if request.path == "/refused" { 401 } else { 200 };
            reply(status, JSON, &"x".repeat(DEFAULT_MAX_RESPONSE_BYTES + 1))
        })
        .await;
        let read = async |path: &str| {
            live(format!("{}{path}", linear.origin))
                .delete_reaction("r".to_string())
                .await
                .unwrap_err()
        };
        let error = read("/graphql").await;
        assert_eq!(error.detail, "Linear sent a response too large to read.");
        assert_eq!(error.reason, IssueTrackerErrorReason::Failed);
        let error = read("/refused").await;
        assert_eq!(error.detail, "Linear rejected the API key.");
    }

    #[tokio::test]
    async fn refusals_map_to_tracker_errors() {
        let check = async |status, body| {
            api(Some("k"), status, body)
                .0
                .delete_reaction("r".to_string())
                .await
                .unwrap_err()
        };
        let limited = check(
            400,
            r#"{"errors":[{"message":"x","extensions":{"code":"RATELIMITED"}}]}"#,
        )
        .await;
        assert_eq!(limited.detail, "Linear's rate limit was reached.");
        assert_eq!(limited.retry_at, Some(9_000_000_000_000.0));
        let key = check(401, "").await;
        assert_eq!(key.detail, "Linear rejected the API key.");
        let said = check(200, r#"{"errors":[{"message":" No. "}]}"#).await;
        assert_eq!(said.detail, "No.");
        let silent = check(200, r#"{"errors":[{"message":""}]}"#).await;
        assert_eq!(silent.detail, "Linear refused the request.");
        let status = check(502, "<html>").await;
        assert_eq!(
            status.detail,
            "Linear returned HTTP 502 with an unexpected body."
        );
        let shape = check(200, r#"{"data":{"reactionDelete":{}}}"#).await;
        assert_eq!(shape.detail, "Linear returned an unexpected body.");
        let applied = check(200, r#"{"data":{"reactionDelete":{"success":false}}}"#).await;
        assert_eq!(applied.detail, "Linear did not apply the change.");
    }

    #[tokio::test]
    async fn an_unknown_identifier_is_no_issue() {
        let (api, _) = api(
            Some("k"),
            200,
            r#"{"errors":[{"message":"Entity not found: Issue"}]}"#,
        );
        assert!(
            api.get_issue("ENG-1".to_string(), 1)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_document_carries_only_the_fragments_its_operation_uses() {
        let document = operation_document("T3IssueReactions");
        assert!(document.starts_with("query T3IssueReactions("));
        assert!(document.contains("fragment LinearReaction "));
        assert!(document.contains("fragment LinearUser "));
        assert!(!document.contains("fragment LinearIssue "));
        assert!(operation_document("T3Issue").starts_with("query T3Issue("));
        assert!(!operation_document("T3Issue").contains("query T3Issues"));
    }

    #[test]
    fn template_data_reads_a_string_or_an_object() {
        let object = json!({ "title": "My Template", "labelIds": ["a"] });
        for raw in [json!(object.to_string()), object] {
            let data = decode_template_data(&raw);
            assert_eq!(data.title, Some(Some("My Template".to_string())));
        }
        assert!(decode_template_data(&json!([1])).title.is_none());
        assert!(decode_template_data(&json!("nope")).title.is_none());
    }

    #[test]
    fn reset_headers_count_only_in_the_future() {
        assert_eq!(reset_at_from_header(Some(" 20 "), 10), Some(20));
        assert_eq!(reset_at_from_header(Some("10"), 10), None);
        assert_eq!(reset_at_from_header(Some("1.5"), 0), None);
        assert_eq!(reset_at_from_header(None, 0), None);
    }
}
