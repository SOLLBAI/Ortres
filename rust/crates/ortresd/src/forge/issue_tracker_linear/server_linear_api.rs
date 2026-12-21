#![allow(dead_code)]
//! Port of packages/issue-tracker-linear/src/server/LinearApi.ts lines 1-442
//! READY unblocked: deps #1988 #1989 #1881 merged.
//! Linear's GraphQL API client, auth via API key, rate-limit handling.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::issue_tracker_linear::shared_issue_url::LINEAR_KIND;
use crate::server_issue_tracker::{IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind};

pub const KIND: &str = LINEAR_KIND;
pub const DEFAULT_API_URL: &str = "https://api.linear.app/graphql";

/// Template data sent as JSON string or object by Linear.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LinearTemplateData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_ids: Option<Option<Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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

#[derive(Debug, Clone)]
pub struct LinearAttachment {
    pub id: String,
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct LinearHistoryEntry {
    pub id: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct LinearTeamScope {
    pub team_id: String,
    pub team_key: String,
    pub team_name: String,
    pub templates: Vec<LinearTemplate>,
    pub workspace_labels: Vec<LinearTeamLabel>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinearTeamLabel {
    pub id: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LinearUser {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub email: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LinearIssue {
    pub id: String,
    pub identifier: String,
    pub number: f64,
    pub title: String,
    pub url: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct LinearComment {
    pub id: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct LinearReaction {
    pub id: String,
    pub emoji: String,
    pub user: Option<LinearUser>,
}

#[derive(Debug, Clone)]
pub struct LinearApiConfig {
    pub api_url: String,
}

impl Default for LinearApiConfig {
    fn default() -> Self {
        Self {
            api_url: std::env::var("ORTRES_LINEAR_API_URL")
                .unwrap_or_else(|_| DEFAULT_API_URL.to_string()),
        }
    }
}

fn has_code(errors: &[GraphQLError], code: &str) -> bool {
    errors
        .iter()
        .any(|e| e.extensions.as_ref().and_then(|ext| ext.code.as_deref()) == Some(code))
}

#[derive(Debug, Clone, Deserialize)]
pub struct GraphQLErrorExtension {
    pub code: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GraphQLError {
    pub message: String,
    pub extensions: Option<GraphQLErrorExtension>,
}

#[derive(Debug, Clone)]
pub enum GraphQLClientErrorReason {
    ResponseError {
        status: u16,
        errors: Vec<GraphQLError>,
        headers: std::collections::HashMap<String, String>,
    },
    TransportError {
        status: Option<u16>,
        headers: std::collections::HashMap<String, String>,
    },
    Other(String),
}

fn reset_at_from_header(value: Option<&str>, now: i64) -> Option<i64> {
    let v = value?.trim();
    if !v.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let reset_at: i64 = v.parse().ok()?;
    if reset_at > now { Some(reset_at) } else { None }
}

fn to_tracker_error(
    operation: &str,
    error: &GraphQLClientErrorReason,
    now: i64,
) -> IssueTrackerError {
    match error {
        GraphQLClientErrorReason::ResponseError {
            status,
            errors,
            headers,
        } if *status == 429 || has_code(errors, "RATELIMITED") => {
            let reset = headers
                .get("x-ratelimit-requests-reset")
                .or_else(|| headers.get("x-ratelimit-complexity-reset"))
                .map(|s| s.as_str());
            let retry_at = reset_at_from_header(reset, now).map(|v| v as f64);
            IssueTrackerError {
                tracker: IssueTrackerKind(KIND.to_string()),
                operation: operation.to_string(),
                reason: IssueTrackerErrorReason::RateLimited,
                detail: "Linear's rate limit was reached.".to_string(),
                retry_at,
                cause: None,
            }
        }
        GraphQLClientErrorReason::ResponseError { status, errors, .. }
            if *status == 401 || *status == 403 || has_code(errors, "AUTHENTICATION_ERROR") =>
        {
            IssueTrackerError {
                tracker: IssueTrackerKind(KIND.to_string()),
                operation: operation.to_string(),
                reason: IssueTrackerErrorReason::Unauthenticated,
                detail: "Linear rejected the API key.".to_string(),
                retry_at: None,
                cause: None,
            }
        }
        GraphQLClientErrorReason::ResponseError { errors, .. } => IssueTrackerError {
            tracker: IssueTrackerKind(KIND.to_string()),
            operation: operation.to_string(),
            reason: IssueTrackerErrorReason::Failed,
            detail: errors
                .first()
                .map(|e| e.message.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Linear refused the request.".to_string()),
            retry_at: None,
            cause: None,
        },
        GraphQLClientErrorReason::TransportError { status: None, .. } => IssueTrackerError {
            tracker: IssueTrackerKind(KIND.to_string()),
            operation: operation.to_string(),
            reason: IssueTrackerErrorReason::Failed,
            detail: "Linear could not be reached.".to_string(),
            retry_at: None,
            cause: None,
        },
        GraphQLClientErrorReason::TransportError {
            status: Some(s), ..
        } => IssueTrackerError {
            tracker: IssueTrackerKind(KIND.to_string()),
            operation: operation.to_string(),
            reason: IssueTrackerErrorReason::Failed,
            detail: format!("Linear returned HTTP {s} with an unexpected body."),
            retry_at: None,
            cause: None,
        },
        GraphQLClientErrorReason::Other(msg) => IssueTrackerError {
            tracker: IssueTrackerKind(KIND.to_string()),
            operation: operation.to_string(),
            reason: IssueTrackerErrorReason::Failed,
            detail: msg.clone(),
            retry_at: None,
            cause: None,
        },
    }
}

pub fn next_cursor(page_info: &LinearPageInfo) -> Option<String> {
    if page_info.has_next_page {
        page_info.end_cursor.clone()
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct LinearPageInfo {
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

fn decode_template_data(raw: &str) -> LinearTemplateData {
    // Linear sends templateData as JSON string, and has sent object
    if let Ok(Value::String(s)) = serde_json::from_str::<Value>(raw)
        && let Ok(data) = serde_json::from_str::<LinearTemplateData>(&s)
    {
        return data;
    }
    serde_json::from_str::<LinearTemplateData>(raw).unwrap_or_default()
}

#[derive(Debug, Clone)]
pub struct LinearApiClient {
    pub api_url: String,
    pub token: String,
}

impl LinearApiClient {
    pub fn new(api_url: String, token: String) -> Self {
        Self { api_url, token }
    }

    pub fn auth_header(&self) -> String {
        // Personal API key goes as-is; Bearer is for OAuth
        self.token.clone()
    }

    pub async fn execute_graphql(
        &self,
        query: &str,
        variables: Value,
    ) -> Result<Value, IssueTrackerError> {
        let client = reqwest::Client::new();
        let body = serde_json::json!({ "query": query, "variables": variables });
        let resp = client
            .post(&self.api_url)
            .header("authorization", self.auth_header())
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| IssueTrackerError {
                tracker: IssueTrackerKind(KIND.to_string()),
                operation: "graphql".to_string(),
                reason: IssueTrackerErrorReason::Failed,
                detail: format!("Could not reach Linear at {}: {e}", self.api_url),
                retry_at: None,
                cause: Some(e.to_string()),
            })?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        if status >= 400 {
            return Err(IssueTrackerError {
                tracker: IssueTrackerKind(KIND.to_string()),
                operation: "graphql".to_string(),
                reason: if status == 429 {
                    IssueTrackerErrorReason::RateLimited
                } else if status == 401 || status == 403 {
                    IssueTrackerErrorReason::Unauthenticated
                } else {
                    IssueTrackerErrorReason::Failed
                },
                detail: format!("Linear returned HTTP {status}: {text}"),
                retry_at: None,
                cause: None,
            });
        }
        serde_json::from_str(&text).map_err(|e| IssueTrackerError {
            tracker: IssueTrackerKind(KIND.to_string()),
            operation: "graphql".to_string(),
            reason: IssueTrackerErrorReason::Failed,
            detail: "Linear returned an unexpected body.".to_string(),
            retry_at: None,
            cause: Some(e.to_string()),
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn default_api_url_is_linear_graphql() {
        assert_eq!(DEFAULT_API_URL, "https://api.linear.app/graphql");
        assert_eq!(LinearApiConfig::default().api_url, DEFAULT_API_URL);
    }

    #[test]
    fn reset_at_from_header_parses_epoch_ms_future_only() {
        let now = 1_700_000_000_000i64;
        assert_eq!(
            reset_at_from_header(Some("1700000005000"), now),
            Some(1_700_000_005_000)
        );
        assert_eq!(
            reset_at_from_header(Some(" 1700000005000 "), now),
            Some(1_700_000_005_000)
        );
        assert_eq!(reset_at_from_header(Some("not-a-number"), now), None);
        assert_eq!(reset_at_from_header(Some("1700000000000"), now), None); // past
        assert_eq!(reset_at_from_header(None, now), None);
    }

    #[test]
    fn next_cursor_returns_end_cursor_only_when_has_next() {
        let with_next = LinearPageInfo {
            has_next_page: true,
            end_cursor: Some("cursor123".to_string()),
        };
        assert_eq!(next_cursor(&with_next), Some("cursor123".to_string()));
        let no_next = LinearPageInfo {
            has_next_page: false,
            end_cursor: Some("cursor123".to_string()),
        };
        assert_eq!(next_cursor(&no_next), None);
    }

    #[test]
    fn decode_template_data_handles_json_string_and_object() {
        let as_string = r#"{"title":"My Template","labelIds":["a","b"]}"#;
        let json_stringified = serde_json::to_string(as_string).unwrap();
        let data = decode_template_data(&json_stringified);
        assert_eq!(data.title, Some(Some("My Template".to_string())));
        let data2 = decode_template_data(as_string);
        assert_eq!(data2.title, Some(Some("My Template".to_string())));
        let empty = decode_template_data("{}");
        assert!(empty.title.is_none());
    }

    #[test]
    fn to_tracker_error_maps_rate_limit_auth_and_failed() {
        let now = 1_700_000_000_000i64;
        let rate_err = GraphQLClientErrorReason::ResponseError {
            status: 429,
            errors: vec![],
            headers: [(
                "x-ratelimit-requests-reset".to_string(),
                "1700000005000".to_string(),
            )]
            .into_iter()
            .collect(),
        };
        let mapped = to_tracker_error("listIssues", &rate_err, now);
        assert_eq!(mapped.reason.as_str(), "rate-limited");
        assert_eq!(mapped.detail, "Linear's rate limit was reached.");
        assert!(mapped.retry_at.is_some());

        let auth_err = GraphQLClientErrorReason::ResponseError {
            status: 401,
            errors: vec![],
            headers: Default::default(),
        };
        let mapped2 = to_tracker_error("viewer", &auth_err, now);
        assert_eq!(mapped2.reason.as_str(), "unauthenticated");
    }

    #[test]
    fn has_code_detects_graphql_error_codes() {
        let errors = vec![GraphQLError {
            message: "oops".to_string(),
            extensions: Some(GraphQLErrorExtension {
                code: Some("RATELIMITED".to_string()),
            }),
        }];
        assert!(has_code(&errors, "RATELIMITED"));
        assert!(!has_code(&errors, "AUTHENTICATION_ERROR"));
    }
}
