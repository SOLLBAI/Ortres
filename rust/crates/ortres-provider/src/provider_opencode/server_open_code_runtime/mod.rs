#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/OpenCodeRuntime.ts` lines 1–306 (part 1 of 3).
//!
//! Shared constants, health/config resolution, server process types, and the
//! runtime error/detail helpers: `encodeUnknownJsonStringExit`,
//! `OPENCODE_EMPTY_CONFIG_CONTENT`, `OPENCODE_HEALTH_TIMEOUT_MS`,
//! `OpenCodeHealthSchema`, `decodeOpenCodeHealth`,
//! `resolveOpenCodeConfigContent`, `resolveOpenCodeServerPassword`,
//! `DEFAULT_OPENCODE_SERVER_TIMEOUT_MS`, `DEFAULT_HOSTNAME`,
//! `OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS`, `OPENCODE_SERVER_EXIT_DRAIN_TIMEOUT`,
//! `OPENCODE_SERVER_TERMINATE_GRACE`, `OpenCodeServerProcess`,
//! `OpenCodeServerConnection`, `OPENCODE_RUNTIME_ERROR_TAG`,
//! `OpenCodeStartupFailureReason`, `OpenCodeRuntimeError`, `classifyStartupExit`,
//! `isOpenCodeRuntimeError`, `encodeJsonStringForDiagnostics`,
//! `openCodeRuntimeErrorDetail`, `runOpenCodeSdk`. Depends on the
//! `OpenCodeServerLedger` (#2176), `AgentScope` (#1941), `HostProcess` (#1944),
//! `Net` (#1947), `processGroup` (#1235), `snapshotProbe` (#1211), `semver`
//! (#1293/#1218), and `shell` (#2120–#2191) ports; the remaining declarations
//! (lines 307–918) belong to parts 2–3.
//!
//! The `@opencode-ai/sdk/v2` client is external; the slice carries the
//! request/error surface over injected callables with the same shapes.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `encodeUnknownJsonStringExit` (`Schema.encodeUnknownExit(fromJsonString(Unknown))`).
pub fn encode_unknown_json_string_exit(input: &Value) -> Result<String, String> {
    serde_json::to_string(input).map_err(|e| e.to_string())
}

pub const OPENCODE_EMPTY_CONFIG_CONTENT: &str = "{}";

pub const OPENCODE_HEALTH_TIMEOUT_MS: u64 = 5_000;

/// `OpenCodeHealthSchema` (`Schema.Struct({ healthy: Literal(true), version: String })`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeHealth {
    pub healthy: bool,
    pub version: String,
}

/// `decodeOpenCodeHealth`.
pub fn decode_open_code_health(data: &Value) -> Result<OpenCodeHealth, String> {
    let health: OpenCodeHealth = serde_json::from_value(data.clone()).map_err(|e| e.to_string())?;
    if !health.healthy {
        return Err("healthy must be true".to_string());
    }
    Ok(health)
}

pub fn resolve_open_code_config_content(
    input_environment: Option<&HashMap<String, Option<String>>>,
    inherited_environment: &HashMap<String, Option<String>>,
) -> String {
    input_environment
        .and_then(|env| env.get("OPENCODE_CONFIG_CONTENT"))
        .and_then(|value| value.as_deref())
        .or_else(|| {
            inherited_environment
                .get("OPENCODE_CONFIG_CONTENT")
                .and_then(|value| value.as_deref())
        })
        .unwrap_or(OPENCODE_EMPTY_CONFIG_CONTENT)
        .to_string()
}

pub fn resolve_open_code_server_password(
    external: bool,
    server_password: Option<&str>,
    environment: Option<&HashMap<String, Option<String>>>,
    inherited_environment: &HashMap<String, Option<String>>,
) -> Option<String> {
    if server_password.is_some() {
        return server_password.map(str::to_string);
    }
    if external {
        return None;
    }
    match environment {
        None => inherited_environment
            .get("OPENCODE_SERVER_PASSWORD")
            .and_then(|value| value.as_deref())
            .map(str::to_string),
        Some(env) => env
            .get("OPENCODE_SERVER_PASSWORD")
            .and_then(|value| value.as_deref())
            .map(str::to_string),
    }
}

pub const DEFAULT_OPENCODE_SERVER_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_HOSTNAME: &str = "127.0.0.1";
pub const OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS: usize = 64 * 1024;
pub const OPENCODE_SERVER_EXIT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
pub const OPENCODE_SERVER_TERMINATE_GRACE: Duration = Duration::from_secs(1);

/// `OpenCodeServerProcess` (lines 94–100).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeServerProcess {
    pub url: String,
    #[serde(
        rename = "serverPassword",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub server_password: Option<String>,
    pub version: String,
    pub is_running: bool,
    pub exit_code: i64,
}

/// `OpenCodeServerConnection` (lines 102–108).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeServerConnection {
    pub url: String,
    #[serde(
        rename = "serverPassword",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub server_password: Option<String>,
    pub version: String,
    #[serde(rename = "exitCode", default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    pub external: bool,
}

pub const OPENCODE_RUNTIME_ERROR_TAG: &str = "OpenCodeRuntimeError";

/// `OpenCodeStartupFailureReason` (`Schema.Literal("databaseLocked")`).
pub const OPENCODE_STARTUP_FAILURE_DATABASE_LOCKED: &str = "databaseLocked";

/// `OpenCodeRuntimeError` (`Schema.TaggedError`, lines 114–122).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeRuntimeError {
    pub tag: String,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl OpenCodeRuntimeError {
    pub fn new(operation: &str, detail: impl Into<String>) -> Self {
        Self {
            tag: OPENCODE_RUNTIME_ERROR_TAG.to_string(),
            operation: operation.to_string(),
            cause: None,
            detail: detail.into(),
            reason: None,
        }
    }

    pub fn with_cause(
        operation: &str,
        detail: impl Into<String>,
        cause: impl Into<String>,
    ) -> Self {
        Self {
            tag: OPENCODE_RUNTIME_ERROR_TAG.to_string(),
            operation: operation.to_string(),
            cause: Some(cause.into()),
            detail: detail.into(),
            reason: None,
        }
    }

    pub fn with_reason(operation: &str, detail: impl Into<String>, reason: &str) -> Self {
        Self {
            tag: OPENCODE_RUNTIME_ERROR_TAG.to_string(),
            operation: operation.to_string(),
            cause: None,
            detail: detail.into(),
            reason: Some(reason.to_string()),
        }
    }

    pub fn message(&self) -> String {
        self.detail.clone()
    }
}

impl std::fmt::Display for OpenCodeRuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for OpenCodeRuntimeError {}

// Classify stderr database locks at exit so callers need not parse diagnostics.
pub fn classify_startup_exit(stderr: &str) -> Option<&'static str> {
    let lowered = stderr.to_lowercase();
    if lowered.contains("sqlite_busy") || lowered.contains("database is locked") {
        Some(OPENCODE_STARTUP_FAILURE_DATABASE_LOCKED)
    } else {
        None
    }
}

pub fn is_open_code_runtime_error(value: &Value) -> bool {
    // P.isTagged(u, OPENCODE_RUNTIME_ERROR_TAG)
    value.get("_tag").and_then(Value::as_str) == Some(OPENCODE_RUNTIME_ERROR_TAG)
}

/// `encodeJsonStringForDiagnostics` (lines 132–135).
pub fn encode_json_string_for_diagnostics(input: &Value) -> Option<String> {
    encode_unknown_json_string_exit(input).ok()
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

/// `openCodeRuntimeErrorDetail` (lines 137–158).
pub fn open_code_runtime_error_detail(cause: &Value) -> String {
    if is_open_code_runtime_error(cause)
        && let Some(detail) = cause.get("detail").and_then(Value::as_str)
    {
        return detail.to_string();
    }
    // Error instances carry a string message; timeout errors may not.
    if let Some(message) = cause.get("message").and_then(Value::as_str) {
        let trimmed = js_trim(message);
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Value::Object(object) = cause {
        // SDK v2 throws response/request/error envelopes.
        let status = object
            .get("response")
            .and_then(|response| response.get("status"))
            .and_then(Value::as_number)
            .map(|number| number.to_string());
        let body = object
            .get("error")
            .filter(|value| !value.is_null())
            .or_else(|| object.get("data").filter(|value| !value.is_null()))
            .or_else(|| object.get("body").filter(|value| !value.is_null()))
            .unwrap_or(cause);
        if let Some(encoded_body) = encode_json_string_for_diagnostics(body) {
            return format!(
                "status={} body={encoded_body}",
                status.as_deref().unwrap_or("?")
            );
        }
    }
    json_string_lossy(cause)
}

fn json_string_lossy(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "unknown".to_string()),
    }
}

/// `runOpenCodeSdk` (lines 160–168): wraps a promise call with timeout + detail extraction.
pub async fn run_open_code_sdk<F, Fut, A>(
    operation: &str,
    operation_fn: F,
    timeout_ms: u64,
) -> Result<A, OpenCodeRuntimeError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<A, Value>>,
{
    match tokio::time::timeout(Duration::from_millis(timeout_ms), operation_fn()).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(cause)) => Err(OpenCodeRuntimeError::with_cause(
            operation,
            open_code_runtime_error_detail(&cause),
            json_string_lossy(&cause),
        )),
        Err(_) => Err(OpenCodeRuntimeError::new(
            operation,
            "Timed out while checking the OpenCode server version.".to_string(),
        )),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS branches (no TS test exists): config/password resolution, health, error details
    #[test]
    fn config_and_password_resolution_follow_precedence() {
        let inherited: HashMap<String, Option<String>> = HashMap::from([
            (
                "OPENCODE_CONFIG_CONTENT".to_string(),
                Some("inherited".to_string()),
            ),
            (
                "OPENCODE_SERVER_PASSWORD".to_string(),
                Some("inherited-pw".to_string()),
            ),
        ]);
        assert_eq!(
            resolve_open_code_config_content(None, &inherited),
            "inherited"
        );
        let input: HashMap<String, Option<String>> = HashMap::from([(
            "OPENCODE_CONFIG_CONTENT".to_string(),
            Some("input".to_string()),
        )]);
        assert_eq!(
            resolve_open_code_config_content(Some(&input), &inherited),
            "input"
        );
        assert_eq!(
            resolve_open_code_config_content(None, &HashMap::new()),
            "{}"
        );
        assert_eq!(OPENCODE_EMPTY_CONFIG_CONTENT, "{}");

        assert_eq!(
            resolve_open_code_server_password(true, None, None, &inherited),
            None
        );
        assert_eq!(
            resolve_open_code_server_password(true, Some("pw"), None, &inherited).as_deref(),
            Some("pw")
        );
        assert_eq!(
            resolve_open_code_server_password(false, None, None, &inherited).as_deref(),
            Some("inherited-pw")
        );
        let env: HashMap<String, Option<String>> = HashMap::new();
        assert_eq!(
            resolve_open_code_server_password(false, None, Some(&env), &inherited),
            None,
            "explicit environment wins over inherited"
        );
    }

    #[test]
    fn health_decoding_requires_healthy_true() {
        let health = decode_open_code_health(&serde_json::json!({
            "healthy": true, "version": "1.2.3",
        }))
        .expect("health");
        assert!(health.healthy);
        assert_eq!(health.version, "1.2.3");
        assert!(
            decode_open_code_health(&serde_json::json!({
                "healthy": false, "version": "1.2.3",
            }))
            .is_err()
        );
        assert!(
            decode_open_code_health(&serde_json::json!({
                "healthy": true,
            }))
            .is_err()
        );
        assert_eq!(OPENCODE_HEALTH_TIMEOUT_MS, 5_000);
    }

    #[test]
    fn startup_exit_classifies_database_locks() {
        assert_eq!(
            classify_startup_exit("Error: database is locked"),
            Some("databaseLocked")
        );
        assert_eq!(
            classify_startup_exit("SQLITE_BUSY retries"),
            Some("databaseLocked")
        );
        assert_eq!(classify_startup_exit("address in use"), None);
        assert_eq!(OPENCODE_STARTUP_FAILURE_DATABASE_LOCKED, "databaseLocked");
        assert_eq!(OPENCODE_RUNTIME_ERROR_TAG, "OpenCodeRuntimeError");
    }

    #[test]
    fn runtime_error_detail_extracts_message_status_and_body() {
        // Runtime error detail wins.
        let runtime = serde_json::json!({
            "_tag": "OpenCodeRuntimeError",
            "detail": "OpenCode provider list was empty.",
        });
        assert!(is_open_code_runtime_error(&runtime));
        assert_eq!(
            open_code_runtime_error_detail(&runtime),
            "OpenCode provider list was empty."
        );
        // Plain Error message.
        let error = serde_json::json!({ "message": "  boom  " });
        assert_eq!(open_code_runtime_error_detail(&error), "boom");
        // SDK envelope: status + encoded body.
        let envelope = serde_json::json!({
            "response": { "status": 503 },
            "error": { "message": "down" },
        });
        assert_eq!(
            open_code_runtime_error_detail(&envelope),
            r#"status=503 body={"message":"down"}"#
        );
        let no_status = serde_json::json!({ "data": "oops" });
        assert_eq!(
            open_code_runtime_error_detail(&no_status),
            r#"status=? body="oops""#
        );
        // Fallbacks.
        assert_eq!(
            open_code_runtime_error_detail(&serde_json::json!("plain")),
            "plain"
        );
        assert_eq!(
            encode_json_string_for_diagnostics(&serde_json::json!("x")).as_deref(),
            Some("\"x\"")
        );
        assert!(encode_unknown_json_string_exit(&serde_json::json!(1)).is_ok());
    }

    #[tokio::test]
    async fn run_sdk_times_out_and_wraps_details() {
        let ok = run_open_code_sdk("global.health", || async { Ok::<i64, Value>(7) }, 1_000).await;
        assert_eq!(ok.expect("ok"), 7);
        let failed = run_open_code_sdk(
            "global.health",
            || async { Err::<i64, Value>(serde_json::json!({ "message": "down" })) },
            1_000,
        )
        .await
        .expect_err("failed");
        assert_eq!(failed.operation, "global.health");
        assert_eq!(failed.detail, "down");
        assert!(failed.cause.is_some());
        let timed_out = run_open_code_sdk(
            "global.health",
            || async {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                Ok::<i64, Value>(1)
            },
            10,
        )
        .await
        .expect_err("timeout");
        assert_eq!(
            timed_out.detail,
            "Timed out while checking the OpenCode server version."
        );
    }

    #[test]
    fn server_constants_match_the_ts_source() {
        assert_eq!(DEFAULT_OPENCODE_SERVER_TIMEOUT_MS, 30_000);
        assert_eq!(DEFAULT_HOSTNAME, "127.0.0.1");
        assert_eq!(OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS, 65_536);
        assert_eq!(
            OPENCODE_SERVER_EXIT_DRAIN_TIMEOUT,
            Duration::from_millis(500)
        );
        assert_eq!(OPENCODE_SERVER_TERMINATE_GRACE, Duration::from_secs(1));
    }
}
