#![allow(dead_code)]
//! Port of packages/issue-tracker-vikunja/src/server/VikunjaApi.ts lines 1-624
//! Vikunja REST API v1 client, Bearer token, self-hosted base URL.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::issue_tracker_vikunja::shared_issue_url::{
    VIKUNJA_KIND, normalize_vikunja_base_url,
};
use crate::server_issue_tracker::{IssueTrackerError, IssueTrackerErrorReason, IssueTrackerKind};

pub const KIND: &str = VIKUNJA_KIND;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VikunjaUser {
    pub id: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaLabel {
    pub id: f64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_bucket_id: Option<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub views: Option<Option<Vec<VikunjaProjectView>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaTask {
    pub id: f64,
    pub project_id: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<f64>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VikunjaTaskComment {
    pub id: f64,
    pub comment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Option<VikunjaUser>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<Option<String>>,
}

#[derive(Debug, Clone)]
pub struct VikunjaCredentials {
    pub token: String,
    pub base_url: String,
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

pub(crate) fn parse_total_pages(headers: &std::collections::HashMap<String, String>) -> usize {
    let raw = headers
        .get("x-pagination-total-pages")
        .map(|s| s.as_str())
        .unwrap_or("1");
    let trimmed = raw.trim();
    if trimmed.chars().all(|c| c.is_ascii_digit())
        && let Ok(n) = trimmed.parse::<usize>()
        && n >= 1
    {
        return n;
    }
    1
}

fn urlencoding_encode(input: &str) -> String {
    // Minimal percent encode similar to urlencoding crate for query components
    let mut out = String::new();
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn parse_retry_after(value: Option<&str>, now_ms: i64) -> Option<i64> {
    let v = value?.trim();
    if v.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(secs) = v.parse::<i64>()
            && secs > 0
        {
            return Some(now_ms + secs * 1000);
        }
        return None;
    }
    None
}

#[derive(Debug, Clone)]
pub struct VikunjaApiClient {
    pub base_url: String,
    pub token: String,
}

impl VikunjaApiClient {
    pub fn new(base_url: String, token: String) -> Result<Self, IssueTrackerError> {
        let Some(normalized) = normalize_vikunja_base_url(&base_url) else {
            return Err(fail(
                "config",
                IssueTrackerErrorReason::Failed,
                "Enter a valid Vikunja server URL (for example https://vikunja.example.com).",
            ));
        };
        Ok(Self {
            base_url: normalized,
            token,
        })
    }

    pub async fn request_json(
        &self,
        method: &str,
        path: &str,
        query: Option<&[(&str, String)]>,
        body: Option<Value>,
    ) -> Result<(Value, std::collections::HashMap<String, String>, String), IssueTrackerError> {
        let mut url = format!("{}/api/v1{}", self.base_url, path);
        if let Some(q) = query {
            let qs: Vec<String> = q
                .iter()
                .map(|(k, v)| {
                    let ek = urlencoding_encode(k);
                    let ev = urlencoding_encode(v);
                    format!("{ek}={ev}")
                })
                .collect();
            if !qs.is_empty() {
                url = format!("{}?{}", url, qs.join("&"));
            }
        }
        let client = reqwest::Client::new();
        let mut req = match method {
            "GET" => client.get(&url),
            "POST" => client.post(&url),
            "PUT" => client.put(&url),
            "DELETE" => client.delete(&url),
            _ => client.get(&url),
        };
        req = req
            .bearer_auth(&self.token)
            .header("accept", "application/json")
            .header("user-agent", "t3code");
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.map_err(|e| IssueTrackerError {
            tracker: IssueTrackerKind(KIND.to_string()),
            operation: path.to_string(),
            reason: IssueTrackerErrorReason::Failed,
            detail: format!("Could not reach Vikunja at {}.", self.base_url),
            retry_at: None,
            cause: Some(e.to_string()),
        })?;
        let status = resp.status().as_u16();
        let headers: std::collections::HashMap<String, String> = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string().to_lowercase(),
                    v.to_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        let text = resp.text().await.unwrap_or_default();

        if status == 401 || status == 403 {
            return Err(fail(
                path,
                IssueTrackerErrorReason::Unauthenticated,
                "Vikunja rejected the API token.",
            ));
        }
        if status == 404 {
            return Err(fail(
                path,
                IssueTrackerErrorReason::NotFound,
                "Vikunja returned 404 Not Found.",
            ));
        }
        if status == 429 {
            return Err(IssueTrackerError {
                tracker: IssueTrackerKind(KIND.to_string()),
                operation: path.to_string(),
                reason: IssueTrackerErrorReason::RateLimited,
                detail: "Vikunja's rate limit was reached.".to_string(),
                retry_at: None,
                cause: None,
            });
        }
        if !(200..300).contains(&status) {
            // Try parse message
            if let Ok(v) = serde_json::from_str::<Value>(&text)
                && let Some(msg) = v.get("message").and_then(|m| m.as_str())
                && !msg.trim().is_empty()
            {
                return Err(fail(path, IssueTrackerErrorReason::Failed, msg.trim()));
            }
            return Err(fail(
                path,
                IssueTrackerErrorReason::Failed,
                &format!("Vikunja returned HTTP {status}."),
            ));
        }

        let json_text = if text.trim().is_empty() {
            "null".to_string()
        } else {
            text
        };
        let data: Value = serde_json::from_str(&json_text).map_err(|e| IssueTrackerError {
            tracker: IssueTrackerKind(KIND.to_string()),
            operation: path.to_string(),
            reason: IssueTrackerErrorReason::Failed,
            detail: "Vikunja returned an unexpected response shape.".to_string(),
            retry_at: None,
            cause: Some(e.to_string()),
        })?;
        Ok((data, headers, self.base_url.clone()))
    }

    pub async fn list_projects(&self) -> Result<Vec<VikunjaProject>, IssueTrackerError> {
        let mut projects = Vec::new();
        let mut page = 1usize;
        let max_pages = 10usize;
        while page <= max_pages {
            let query = [
                ("page".to_string(), page.to_string()),
                ("per_page".to_string(), "50".to_string()),
                ("is_archived".to_string(), "false".to_string()),
            ];
            let (data, headers, _) = self
                .request_json(
                    "GET",
                    "/projects",
                    Some(
                        &query
                            .iter()
                            .map(|(k, v)| (k.as_str(), v.clone()))
                            .collect::<Vec<_>>(),
                    ),
                    None,
                )
                .await?;
            let items: Vec<VikunjaProject> = if data.is_null() {
                vec![]
            } else {
                serde_json::from_value(data).unwrap_or_default()
            };
            let total = parse_total_pages(&headers);
            projects.extend(items.clone());
            if page >= total || items.is_empty() {
                break;
            }
            page += 1;
        }
        Ok(projects)
    }

    pub async fn list_labels(&self) -> Result<(Vec<VikunjaLabel>, bool), IssueTrackerError> {
        let mut labels = Vec::new();
        let mut page = 1usize;
        let max_pages = 5usize;
        let mut truncated = false;
        while page <= max_pages {
            let query = [
                ("page".to_string(), page.to_string()),
                ("per_page".to_string(), "50".to_string()),
            ];
            let (data, headers, _) = self
                .request_json(
                    "GET",
                    "/labels",
                    Some(
                        &query
                            .iter()
                            .map(|(k, v)| (k.as_str(), v.clone()))
                            .collect::<Vec<_>>(),
                    ),
                    None,
                )
                .await?;
            let items: Vec<VikunjaLabel> = if data.is_null() {
                vec![]
            } else {
                serde_json::from_value(data).unwrap_or_default()
            };
            labels.extend(items.clone());
            let total = parse_total_pages(&headers);
            if page >= total || items.is_empty() {
                break;
            }
            if page == max_pages {
                truncated = true;
                break;
            }
            page += 1;
        }
        Ok((labels, truncated))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_total_pages_defaults_to_one() {
        let mut headers = std::collections::HashMap::new();
        headers.insert("x-pagination-total-pages".to_string(), "3".to_string());
        assert_eq!(parse_total_pages(&headers), 3);
        headers.insert("x-pagination-total-pages".to_string(), "0".to_string());
        assert_eq!(parse_total_pages(&headers), 1);
        headers.insert("x-pagination-total-pages".to_string(), "abc".to_string());
        assert_eq!(parse_total_pages(&headers), 1);
        let empty: std::collections::HashMap<String, String> = Default::default();
        assert_eq!(parse_total_pages(&empty), 1);
    }

    #[test]
    fn client_new_validates_base_url() {
        let ok = VikunjaApiClient::new(
            "https://vikunja.example.com".to_string(),
            "token123".to_string(),
        );
        assert!(ok.is_ok());
        assert_eq!(ok.unwrap().base_url, "https://vikunja.example.com");
        let bad = VikunjaApiClient::new("not a url".to_string(), "tok".to_string());
        assert!(bad.is_err());
        let with_api =
            VikunjaApiClient::new("https://example.com/api/v1".to_string(), "tok".to_string())
                .unwrap();
        assert_eq!(with_api.base_url, "https://example.com");
    }

    #[test]
    fn kind_is_vikunja() {
        assert_eq!(KIND, "vikunja");
    }
}
