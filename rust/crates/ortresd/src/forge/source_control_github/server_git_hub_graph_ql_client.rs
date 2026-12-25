//! Port of `packages/source-control-github/src/server/gitHubGraphQlClient.ts`, with the parts of
//! `effect/graphql`'s client, HTTP protocol and errors it is built on.
//!
//! The document and its variables come from the caller; one client serves every host. GitHub has
//! no subscriptions, so there is no `subscribe`.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;

use reqwest::Method;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tracing::Instrument;

use crate::forge::source_control_github::server_git_hub_app_sign_in::present;
use crate::forge::source_control_github::server_git_hub_credentials::GitHubCredentialSource;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubAnswer, GitHubAnswerOutcome, GitHubApiError, GitHubApiNotFoundError,
    GitHubApiRequestError, GitHubApiResponseError, GitHubRequest, GitHubRequestContext,
    GitHubRequestPolicy, RateLimitInput, git_hub_api_urls, is_rate_limited,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, collect_uint8_stream_text,
};
use crate::server_pull_request_utils::normalize_host;

const DEFAULT_MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Added to the answer, never sent: names the credential an errored answer was given to.
const CREDENTIAL_SOURCE_HEADER: &str = "x-t3code-credential-source";
const GRAPHQL_RESPONSE_CONTENT_TYPE: &str = "application/graphql-response+json";
const JSON_CONTENT_TYPE: &str = "application/json";

const CREDENTIAL_SOURCES: [(&str, GitHubCredentialSource); 4] = [
    ("settings", GitHubCredentialSource::Settings),
    ("app", GitHubCredentialSource::App),
    ("env", GitHubCredentialSource::Env),
    ("gh", GitHubCredentialSource::Gh),
];

/// One client serves all hosts; each call must supply its target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubGraphQlTarget {
    pub host: String,
    pub operation: String,
    /// Overrides `SourceControlRateLimit.Interactive` for this one call.
    pub allow_reserve: Option<bool>,
    /// A longer answer fails as a `GitHubApiResponseError`. Defaults to 8 MB.
    pub max_response_bytes: Option<usize>,
}

/// `GraphQLRequest`.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphQlRequest {
    pub query: String,
    pub operation_name: String,
    pub variables: Value,
}

/// `ExecutionResult`. Every entry of `errors` has a string `message`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionResult {
    pub data: Option<Value>,
    pub errors: Vec<Value>,
    pub status: u16,
    /// Keyed by lowercase name.
    pub headers: HashMap<String, String>,
}

/// `GraphQLClientError.Reason`.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::enum_variant_names)] // The names are the TS error tags.
pub enum GraphQlErrorReason {
    ResponseError {
        errors: Vec<Value>,
        data: Option<Value>,
        status: u16,
        headers: HashMap<String, String>,
    },
    TransportError {
        description: String,
        /// Absent when no answer arrived.
        status: Option<u16>,
        headers: HashMap<String, String>,
        /// What the refusal said, when it can still be read.
        body: Option<String>,
    },
    DecodeError {
        description: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphQlClientError {
    pub operation: String,
    pub reason: GraphQlErrorReason,
}

impl GraphQlClientError {
    pub fn message(&self) -> String {
        let (tag, said) = match &self.reason {
            GraphQlErrorReason::ResponseError { errors, .. } => {
                let messages: Vec<&str> = errors.iter().map(message_of).collect();
                ("ResponseError", messages.join("; "))
            }
            GraphQlErrorReason::TransportError { description, .. } => {
                ("TransportError", description.clone())
            }
            GraphQlErrorReason::DecodeError { description } => ("DecodeError", description.clone()),
        };
        format!("{}: {tag}: {said}", self.operation)
    }
}

/// What a call fails with. A decode failure stays the client's own; callers map it.
#[derive(Debug, Clone, PartialEq)]
pub enum GitHubGraphQlError {
    Api(GitHubApiError),
    Client(GraphQlClientError),
}

impl GitHubGraphQlError {
    /// `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Api(error) => error.tag(),
            Self::Client(_) => "GraphQLClientError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Api(error) => error.message(),
            Self::Client(error) => error.message(),
        }
    }
}

impl From<GitHubApiError> for GitHubGraphQlError {
    fn from(error: GitHubApiError) -> Self {
        Self::Api(error)
    }
}

/// Group traces by query without exposing query text.
fn query_hash(query: &str) -> String {
    let hash = query.encode_utf16().fold(0x811c_9dc5_u32, |hash, unit| {
        (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193)
    });
    format!("{hash:08x}")
}

fn message_of(error: &Value) -> &str {
    error["message"].as_str().unwrap_or_default()
}

fn type_of(error: &Value) -> Option<&str> {
    error["type"].as_str()
}

fn path_of(error: &Value) -> Option<&[Value]> {
    error["path"].as_array().map(Vec::as_slice)
}

/// Whether every error is a NOT_FOUND on a lookup: a root field (with its list items),
/// `repository.pullRequest` or `repository.issueOrPullRequest`. A NOT_FOUND deeper down is one
/// field GitHub could not resolve.
pub fn is_not_found_only(error: &GraphQlClientError) -> bool {
    let GraphQlErrorReason::ResponseError { errors, .. } = &error.reason else {
        return false;
    };
    errors.iter().all(|error| {
        type_of(error) == Some("NOT_FOUND")
            && path_of(error).is_none_or(|path| {
                path.iter().skip(1).all(Value::is_number)
                    || (path.len() == 2
                        && path[0] == "repository"
                        && (path[1] == "pullRequest" || path[1] == "issueOrPullRequest"))
            })
    })
}

/// GitHub's message for each error in an answer, with the field it names.
pub fn describe_errors(error: &GraphQlClientError) -> Vec<String> {
    let GraphQlErrorReason::ResponseError { errors, .. } = &error.reason else {
        return Vec::new();
    };
    errors
        .iter()
        .map(|error| {
            let message = message_of(error);
            let path: Vec<String> = path_of(error)
                .unwrap_or_default()
                .iter()
                .map(|segment| match segment {
                    Value::String(name) => name.clone(),
                    other => other.to_string(),
                })
                .collect();
            if path.is_empty() {
                message.to_string()
            } else {
                format!("{message} (at {})", path.join("."))
            }
        })
        .collect()
}

/// What a refusal GitHub sent as an HTTP status means, read the way REST reads one. A failure
/// that never reached GitHub is a request error; one that is not about the transport (an answer
/// that does not decode) is the client's own.
fn refused<A>(
    error: GraphQlClientError,
    target: &GitHubRequest,
) -> Result<GitHubAnswer<A>, GitHubGraphQlError> {
    let (status, headers, body, errors) = match &error.reason {
        GraphQlErrorReason::DecodeError { .. } => return Err(GitHubGraphQlError::Client(error)),
        GraphQlErrorReason::TransportError { status: None, .. } => {
            return Err(GitHubGraphQlError::Api(GitHubApiError::Request(
                GitHubApiRequestError {
                    host: target.host.clone(),
                    operation: target.operation.clone(),
                    cause: error.message(),
                },
            )));
        }
        GraphQlErrorReason::TransportError {
            status: Some(status),
            headers,
            body,
            ..
        } => (*status, headers, body.as_deref(), None),
        GraphQlErrorReason::ResponseError {
            status,
            headers,
            errors,
            ..
        } => (*status, headers, None, Some(errors.as_slice())),
    };
    // A secondary limit is a 403 that only its body names.
    let rate_limited = is_rate_limited(&RateLimitInput {
        status,
        headers,
        graphql_errors: errors,
        body,
    });
    let outcome = if rate_limited {
        GitHubAnswerOutcome::RateLimited
    } else {
        match status {
            401 => GitHubAnswerOutcome::Unauthorized,
            404 => GitHubAnswerOutcome::NotFound,
            _ => GitHubAnswerOutcome::Failed { messages: None },
        }
    };
    Ok(GitHubAnswer {
        status: Some(status),
        headers: headers.clone(),
        outcome,
    })
}

/// A gateway's `{ "errors": "Throttled" }` is not a GraphQL response, so its status still applies.
fn is_graphql_body(body: &Value) -> bool {
    let Some(body) = body.as_object() else {
        return false;
    };
    let (data, errors) = (body.get("data"), body.get("errors"));
    (data.is_some() || errors.is_some())
        && errors.is_none_or(Value::is_array)
        && data.is_none_or(|data| data.is_null() || data.is_object())
}

/// `GraphQLError` and the `ExecutionResult` body: what an answer must look like to be GraphQL.
#[derive(Deserialize)]
#[allow(dead_code)]
struct GraphQlErrorShape {
    message: String,
    #[serde(default, deserialize_with = "present")]
    locations: Option<Vec<LocationShape>>,
    #[serde(default, deserialize_with = "present")]
    path: Option<Vec<PathSegmentShape>>,
    #[serde(default, deserialize_with = "present")]
    extensions: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct LocationShape {
    line: f64,
    column: f64,
}

#[derive(Deserialize)]
#[serde(untagged)]
#[allow(dead_code)]
enum PathSegmentShape {
    Field(String),
    Index(f64),
}

fn decode_execution_result(
    body: Value,
    status: u16,
    headers: HashMap<String, String>,
) -> Result<ExecutionResult, GraphQlErrorReason> {
    let invalid = |description: &str| GraphQlErrorReason::DecodeError {
        description: format!("Not a GraphQL response: {description}"),
    };
    let Value::Object(mut body) = body else {
        return Err(invalid("expected an object"));
    };
    let errors = match body.shift_remove("errors") {
        None => Vec::new(),
        Some(Value::Array(errors)) => errors,
        Some(_) => return Err(invalid("errors is not a list")),
    };
    for error in &errors {
        GraphQlErrorShape::deserialize(error).map_err(|error| invalid(&error.to_string()))?;
    }
    if body.get("extensions").is_some_and(|it| !it.is_object()) {
        return Err(invalid("extensions is not an object"));
    }
    Ok(ExecutionResult {
        data: body.shift_remove("data"),
        errors,
        status,
        headers,
    })
}

fn is_status_ok(status: u16) -> bool {
    (200..300).contains(&status)
}

/// GraphQL requires errors when data is null or missing. A non-2xx result never succeeds: without
/// errors it is a transport error carrying the HTTP metadata.
pub(crate) fn decode_strict<A: DeserializeOwned>(
    result: ExecutionResult,
) -> Result<A, GraphQlErrorReason> {
    let ExecutionResult {
        data,
        errors,
        status,
        headers,
    } = result;
    if !errors.is_empty() {
        return Err(GraphQlErrorReason::ResponseError {
            errors,
            data,
            status,
            headers,
        });
    }
    if !is_status_ok(status) {
        return Err(GraphQlErrorReason::TransportError {
            description: format!("HTTP {status} response without GraphQL errors"),
            status: Some(status),
            headers,
            body: None,
        });
    }
    let Some(data) = data.filter(|data| !data.is_null()) else {
        return Err(GraphQlErrorReason::DecodeError {
            description: "data is null or missing without errors".to_string(),
        });
    };
    serde_json::from_value(data).map_err(|error| GraphQlErrorReason::DecodeError {
        description: error.to_string(),
    })
}

/// Isolate credentials/rate-limit scopes; transport URLs already separate hosts.
pub fn batch_key(context: &GitHubRequestContext) -> String {
    let fingerprint = context
        .pinned
        .as_ref()
        .map(|pinned| &pinned.credential_fingerprint);
    json!([fingerprint, context.credential_scope]).to_string()
}

pub(crate) fn from_client_error(
    target: &GitHubGraphQlTarget,
    error: GraphQlClientError,
) -> GitHubGraphQlError {
    let GraphQlErrorReason::ResponseError {
        errors,
        status,
        headers,
        ..
    } = &error.reason
    else {
        return GitHubGraphQlError::Client(error);
    };
    let host = normalize_host(&target.host);
    let operation = target.operation.clone();
    let github_errors = Some(describe_errors(&error));
    GitHubGraphQlError::Api(if is_not_found_only(&error) {
        let source = headers.get(CREDENTIAL_SOURCE_HEADER);
        GitHubApiError::NotFound(GitHubApiNotFoundError {
            host,
            operation,
            github_errors,
            credential: CREDENTIAL_SOURCES
                .iter()
                .find(|(name, _)| source.is_some_and(|source| source == name))
                .map(|(_, source)| *source),
        })
    } else {
        GitHubApiError::Response(GitHubApiResponseError {
            host,
            operation,
            status: *status,
            github_errors,
            github_error_types: Some(
                errors
                    .iter()
                    .map(|error| type_of(error).map(str::to_string))
                    .collect(),
            ),
        })
    })
}

/// `GitHubGraphQlAuth` over `layerProtocol`: shares REST's credentials, slots, quota and pause, and
/// leaves errors that are not about a rate limit to each lookup.
pub struct GitHubGraphQlClient {
    http_client: HttpClient,
    policy: Arc<GitHubRequestPolicy>,
}

impl GitHubGraphQlClient {
    /// `layer`.
    pub fn layer(http_client: HttpClient, policy: Arc<GitHubRequestPolicy>) -> Self {
        Self {
            http_client,
            policy,
        }
    }

    /// `layerProtocol`'s `execute`, with `capResponse`: reads each answer whole, up to the call's
    /// byte cap, before parsing it. A body cut at the cap hides any `errors` past the cut and
    /// cannot be decoded, so it fails with the answer's status.
    async fn send(
        &self,
        target: &GitHubGraphQlTarget,
        request: &GraphQlRequest,
        mut headers: Vec<(String, String)>,
    ) -> Result<ExecutionResult, GraphQlErrorReason> {
        headers.push((
            "accept".to_string(),
            format!("{GRAPHQL_RESPONSE_CONTENT_TYPE}, {JSON_CONTENT_TYPE}"),
        ));
        headers.push(("content-type".to_string(), JSON_CONTENT_TYPE.to_string()));
        let body = json!({
            "query": request.query,
            "operationName": request.operation_name,
            "variables": request.variables,
        });
        let response = (self.http_client)(HttpRequest {
            method: Method::POST,
            url: git_hub_api_urls(&target.host).graphql,
            headers,
            body: Some(body.to_string().into_bytes()),
        })
        .await
        .map_err(|description| GraphQlErrorReason::TransportError {
            description,
            status: None,
            headers: HashMap::new(),
            body: None,
        })?;
        let (status, headers) = (response.status, response.headers);
        let failed =
            |description: String, body: Option<String>| GraphQlErrorReason::TransportError {
                description,
                status: Some(status),
                headers: headers.clone(),
                body,
            };
        let max_bytes = target
            .max_response_bytes
            .unwrap_or(DEFAULT_MAX_RESPONSE_BYTES);
        let (text, truncated, _) = collect_uint8_stream_text(response.body, max_bytes)
            .await
            .map_err(|description| failed(description, None))?;
        if truncated {
            return Err(failed(
                format!("The answer is longer than {max_bytes} bytes."),
                None,
            ));
        }
        let content_type = headers
            .get("content-type")
            .map(|value| value.to_lowercase())
            .unwrap_or_default();
        let is_graphql = content_type.contains(GRAPHQL_RESPONSE_CONTENT_TYPE);
        let refusal = |text| failed(format!("HTTP {status}"), Some(text));
        if !is_graphql && !content_type.contains(JSON_CONTENT_TYPE) {
            if !is_status_ok(status) {
                return Err(refusal(text));
            }
            let received = if content_type.is_empty() {
                "no Content-Type".to_string()
            } else {
                format!("Content-Type {content_type}")
            };
            return Err(failed(
                format!("Expected a GraphQL response, received {received}"),
                None,
            ));
        }
        let body = if text.is_empty() {
            Value::Null
        } else {
            match serde_json::from_str(&text) {
                Ok(body) => body,
                Err(error) => return Err(failed(error.to_string(), Some(text))),
            }
        };
        // Other servers answer with application/json; only a body with the GraphQL keys counts
        // as a GraphQL response, whatever its status.
        if !is_graphql && !is_graphql_body(&body) && !is_status_ok(status) {
            return Err(refusal(text));
        }
        decode_execution_result(body, status, headers)
    }

    /// `GitHubGraphQlAuth.execute`: the answer as GitHub gave it, with any `errors` it carries.
    pub async fn execute(
        &self,
        context: &GitHubRequestContext,
        target: &GitHubGraphQlTarget,
        request: &GraphQlRequest,
    ) -> Result<ExecutionResult, GitHubGraphQlError> {
        let span = tracing::info_span!(
            "GitHubGraphQlAuth.execute",
            github.kind = "graphql",
            github.graphql.query_hash = query_hash(&request.query).as_str(),
            github.host = tracing::field::Empty,
            github.operation = tracing::field::Empty,
            github.paused = tracing::field::Empty,
            github.retry_at = tracing::field::Empty,
            github.rate_limited = tracing::field::Empty,
            github.app_refused = tracing::field::Empty,
            github.ratelimit.limit = tracing::field::Empty,
            github.ratelimit.remaining = tracing::field::Empty,
            github.ratelimit.used = tracing::field::Empty,
            github.ratelimit.reset = tracing::field::Empty,
            github.ratelimit.resource = tracing::field::Empty,
            http.response.status_code = tracing::field::Empty,
        );
        let policy_request = GitHubRequest {
            host: normalize_host(&target.host),
            operation: target.operation.clone(),
            resource: "graphql".to_string(),
            allow_reserve: target.allow_reserve.unwrap_or(context.interactive),
            timeout: None,
        };
        let policy_request = &policy_request;
        self.policy
            .request(
                &span,
                context,
                policy_request,
                |headers, source| async move {
                    match self.send(target, request, headers).await {
                        Ok(answer) => Ok(settled(answer, source)),
                        Err(reason) => refused(
                            GraphQlClientError {
                                operation: request.operation_name.clone(),
                                reason,
                            },
                            policy_request,
                        ),
                    }
                },
            )
            .instrument(span.clone())
            .await
    }

    /// Map response errors to policy errors; callers map decode errors to read errors.
    pub async fn call<A: DeserializeOwned>(
        &self,
        context: &GitHubRequestContext,
        target: &GitHubGraphQlTarget,
        request: &GraphQlRequest,
    ) -> Result<A, GitHubGraphQlError> {
        let answer = self.execute(context, target, request).await?;
        decode_strict(answer).map_err(|reason| {
            let error = GraphQlClientError {
                operation: request.operation_name.clone(),
                reason,
            };
            from_client_error(target, error)
        })
    }
}

/// What the policy makes of a GraphQL answer.
fn settled(
    mut answer: ExecutionResult,
    source: Option<GitHubCredentialSource>,
) -> GitHubAnswer<ExecutionResult> {
    let status = Some(answer.status);
    let headers = answer.headers.clone();
    let rate_limited = is_rate_limited(&RateLimitInput {
        status: answer.status,
        headers: &headers,
        graphql_errors: (!answer.errors.is_empty()).then_some(answer.errors.as_slice()),
        body: None,
    });
    let outcome = if rate_limited {
        GitHubAnswerOutcome::RateLimited
    } else {
        let withheld = answer
            .errors
            .iter()
            .any(|error| matches!(type_of(error), Some("NOT_FOUND" | "FORBIDDEN")));
        // The source is local; never trust one GitHub's answer carries.
        answer.headers.remove(CREDENTIAL_SOURCE_HEADER);
        if let Some((name, _)) = CREDENTIAL_SOURCES
            .iter()
            .find(|(_, known)| Some(*known) == source)
        {
            answer
                .headers
                .insert(CREDENTIAL_SOURCE_HEADER.to_string(), name.to_string());
        }
        GitHubAnswerOutcome::Ok {
            value: answer,
            withheld,
        }
    };
    GitHubAnswer {
        status,
        headers,
        outcome,
    }
}

#[cfg(test)]
#[path = "server_git_hub_graph_ql_client_tests.rs"]
mod tests;
