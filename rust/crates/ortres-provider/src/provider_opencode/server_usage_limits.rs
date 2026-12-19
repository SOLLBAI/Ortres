#![allow(dead_code)]
//! Port of packages/provider-opencode/src/server/usageLimits.ts 198 lines
//! Declarations: AuthFile, ApiAuth, decodeAuthFile, decodeApiAuth, StoredKey, decodeStoredKey, UsageWindow, UsageResponse, OpenCodeCredentialReadError, readStoredApiKey, readOpenCodeGoUsageLimits

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthFile {
    #[serde(rename = "opencode-go")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode_go: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiAuth {
    #[serde(rename = "type")]
    pub auth_type: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredKeyMetadataServer {
    // server can be string or unknown
    #[serde(default)]
    pub server: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredKeyMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredKey {
    #[serde(rename = "type")]
    pub key_type: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<StoredKeyMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageWindow {
    pub percent: f64,
    #[serde(rename = "resetsAt")]
    pub resets_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageResponseInner {
    pub rolling: UsageWindow,
    pub weekly: UsageWindow,
    pub monthly: UsageWindow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageResponse {
    pub usage: UsageResponseInner,
}

#[derive(Debug, Clone)]
pub struct OpenCodeCredentialReadError {
    pub database_path: String,
    pub cause: String,
}

impl std::fmt::Display for OpenCodeCredentialReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Could not read OpenCode credentials from {}.",
            self.database_path
        )
    }
}

impl std::error::Error for OpenCodeCredentialReadError {}

pub fn decode_auth_file(content: &str) -> Result<AuthFile, String> {
    serde_json::from_str::<AuthFile>(content).map_err(|e| e.to_string())
}

pub fn decode_api_auth(value: &Value) -> Option<ApiAuth> {
    if let Ok(auth) = serde_json::from_value::<ApiAuth>(value.clone())
        && auth.auth_type == "api"
    {
        return Some(auth);
    }
    None
}

pub fn decode_stored_key(content: &str) -> Option<StoredKey> {
    let parsed: Value = serde_json::from_str(content).ok()?;
    if let Ok(sk) = serde_json::from_value::<StoredKey>(parsed.clone())
        && sk.key_type == "key"
    {
        return Some(sk);
    }
    if let Ok(sk) = serde_json::from_str::<StoredKey>(content)
        && sk.key_type == "key"
    {
        return Some(sk);
    }
    None
}

pub fn should_skip_non_console_server(server: Option<&Value>) -> bool {
    if let Some(s) = server.as_ref().and_then(|v| v.as_str()) {
        let trimmed = s.trim().trim_end_matches('/');
        if trimmed != "https://opencode.ai/console"
            && !trimmed.eq_ignore_ascii_case("https://opencode.ai/console")
        {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
pub struct UsageWindowResult {
    pub id: &'static str,
    pub kind: &'static str,
    pub label: &'static str,
    pub window_duration_mins: Option<u32>,
    pub used_percent: f64,
    pub resets_at: String,
}

pub fn clamp_percent(percent: f64) -> f64 {
    if !percent.is_finite() {
        return 0.0;
    }
    percent.clamp(0.0, 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_auth_file_valid_and_invalid() {
        let content = r#"{"opencode-go": {"type": "api", "key": "abc"}}"#;
        let decoded = decode_auth_file(content).unwrap();
        assert!(decoded.opencode_go.is_some());

        let empty = "{}";
        let decoded_empty = decode_auth_file(empty).unwrap();
        assert!(decoded_empty.opencode_go.is_none());
    }

    #[test]
    fn decode_api_auth_checks_type() {
        let val = serde_json::json!({"type":"api","key":"abc"});
        assert!(decode_api_auth(&val).is_some());
        let val2 = serde_json::json!({"type":"oauth","key":"abc"});
        assert!(decode_api_auth(&val2).is_none());
    }

    #[test]
    fn decode_stored_key_type_check() {
        let content = r#"{"type":"key","key":"mykey"}"#;
        assert!(decode_stored_key(content).is_some());
        let content2 = r#"{"type":"api","key":"mykey"}"#;
        assert!(decode_stored_key(content2).is_none());
    }

    #[test]
    fn should_skip_non_console_server_cases() {
        assert!(!should_skip_non_console_server(None));
        assert!(should_skip_non_console_server(Some(&serde_json::json!(
            "https://example.com"
        ))));
        assert!(!should_skip_non_console_server(Some(&serde_json::json!(
            "https://opencode.ai/console"
        ))));
        assert!(!should_skip_non_console_server(Some(&serde_json::json!(
            "https://opencode.ai/console/"
        ))));
    }

    #[test]
    fn clamp_percent_cases() {
        assert_eq!(clamp_percent(50.0), 50.0);
        assert_eq!(clamp_percent(150.0), 100.0);
        assert_eq!(clamp_percent(-10.0), 0.0);
        assert_eq!(clamp_percent(f64::NAN), 0.0);
    }

    #[test]
    fn credential_read_error_message() {
        let err = OpenCodeCredentialReadError {
            database_path: "/path/to/db".to_string(),
            cause: "cause".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "Could not read OpenCode credentials from /path/to/db."
        );
    }
}
