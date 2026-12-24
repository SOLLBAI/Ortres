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

pub mod resolve_open_code_variant;
pub mod squashed;

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use ortres_shared::js_text::is_js_space;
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
            .and_then(|value| value.as_ref())
            .cloned(),
        Some(env) => env
            .get("OPENCODE_SERVER_PASSWORD")
            .and_then(|value| value.as_ref())
            .cloned(),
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
    pub reason: Option<Box<str>>,
    /// `cause` with its fields, as far as JSON can carry the thrown value: the SDK's errors are
    /// `{ name, message, cause: { status, body } }` or, unsent, `{ …, cause: { code } }`.
    #[serde(skip)]
    pub cause_value: Option<Box<Value>>,
}

impl OpenCodeRuntimeError {
    pub fn new(operation: &str, detail: impl Into<String>) -> Self {
        Self {
            tag: OPENCODE_RUNTIME_ERROR_TAG.to_string(),
            operation: operation.to_string(),
            cause: None,
            detail: detail.into(),
            reason: None,
            cause_value: None,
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
            cause_value: None,
        }
    }

    pub fn with_reason(operation: &str, detail: impl Into<String>, reason: &str) -> Self {
        Self {
            tag: OPENCODE_RUNTIME_ERROR_TAG.to_string(),
            operation: operation.to_string(),
            cause: None,
            detail: detail.into(),
            reason: Some(reason.into()),
            cause_value: None,
        }
    }

    pub fn with_cause_value(mut self, cause_value: Option<Value>) -> Self {
        self.cause_value = cause_value.map(Box::new);
        self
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

/// `ParsedOpenCodeModelSlug` (lines 306–318 return shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOpenCodeModelSlug {
    pub provider_id: String,
    pub model_id: String,
}

/// `OpenCodeCatalogModel` (lines 222–255 read shape, local JSON carrier).
/// The catalog loader itself (`loadOpenCodeProviderCatalog`, lines 256–276)
/// runs over the SDK client slice in the driver sub-slice.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeCatalogModelEntry {
    pub variants: std::collections::HashSet<String>,
}

/// `resolveOpenCodeVariant` (lines 307–318): only a confirmed catalog
/// mismatch invalidates a persisted selection.
pub fn resolve_open_code_variant(
    variant: Option<&str>,
    model: Option<&ParsedOpenCodeModelSlug>,
    catalog_entry: Option<&OpenCodeCatalogModelEntry>,
) -> Option<String> {
    let variant = variant?;
    if model.is_none() {
        return Some(variant.to_string());
    }
    match catalog_entry {
        Some(entry) if !entry.variants.contains(variant) => None,
        _ => Some(variant.to_string()),
    }
}

/// `OpenCodeSkill` (lines 320–324).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeSkill {
    pub name: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
}

/// `parseServerUrlFromOutput`: `/server listening on\s+(https?:\/\/[^\s]+)/i` on finished lines.
pub fn parse_server_url_from_output(output: &str) -> Option<String> {
    // The last element is an unfinished line; a chunk can end mid-URL.
    let (finished, _) = output.rsplit_once('\n')?;
    finished.split('\n').find_map(match_listening_url)
}

fn match_listening_url(line: &str) -> Option<String> {
    const MARKER: &str = "server listening on";
    let lowered = line.to_ascii_lowercase();
    lowered.match_indices(MARKER).find_map(|(index, _)| {
        let rest = &line[index + MARKER.len()..];
        let candidate = rest.trim_start_matches(is_js_space);
        if candidate.len() == rest.len() {
            return None;
        }
        let end = candidate.find(is_js_space).unwrap_or(candidate.len());
        let url = &candidate[..end];
        let lowered_url = url.to_ascii_lowercase();
        ["http://", "https://"]
            .iter()
            .any(|scheme| lowered_url.starts_with(scheme) && url.len() > scheme.len())
            .then(|| url.to_owned())
    })
}

/// `parseOpenCodeModelSlug` (lines 379–396).
pub fn parse_open_code_model_slug(slug: Option<&str>) -> Option<ParsedOpenCodeModelSlug> {
    let slug = slug?;
    let trimmed = slug.trim();
    let separator = trimmed.find('/')?;
    if separator == 0 || separator == trimmed.len() - 1 {
        return None;
    }
    Some(ParsedOpenCodeModelSlug {
        provider_id: trimmed[..separator].to_string(),
        model_id: trimmed[separator + 1..].to_string(),
    })
}

/// `DEFAULT_VARIANT_CHOICE_ID` selection value (`openCodeVariant`, lines 398–401).
pub const DEFAULT_VARIANT_CHOICE_ID: &str = "t3:default";

/// `openCodeVariant` (lines 398–401).
pub fn open_code_variant(variant: Option<&str>) -> Option<String> {
    match variant {
        Some(value) if value != DEFAULT_VARIANT_CHOICE_ID => Some(value.to_string()),
        _ => None,
    }
}

/// `openCodeQuestionId` (lines 403–412).
pub fn open_code_question_id(index: i64, header: &str) -> String {
    let mut slug = String::new();
    let mut in_run = false;
    for character in js_trim(header).to_lowercase().chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            slug.push(character);
            in_run = false;
        } else if !in_run {
            slug.push('-');
            in_run = true;
        }
    }
    if slug.is_empty() {
        format!("question-{index}")
    } else {
        format!("question-{index}-{slug}")
    }
}

/// `OPENCODE_NATIVE_IMAGE_MIMES` (line 415).
pub const OPENCODE_NATIVE_IMAGE_MIMES: &[&str] =
    &["image/png", "image/jpeg", "image/gif", "image/webp"];
/// `OPENCODE_NATIVE_FILE_PART_MAX_BYTES` (line 416).
pub const OPENCODE_NATIVE_FILE_PART_MAX_BYTES: i64 = 20 * 1024 * 1024;

/// `isOpenCodeNativeFilePart` (lines 418–431).
pub fn is_open_code_native_file_part(mime_type: &str, size_bytes: i64) -> bool {
    if size_bytes > OPENCODE_NATIVE_FILE_PART_MAX_BYTES {
        return false;
    }
    let normalized = mime_type.trim().to_lowercase();
    OPENCODE_NATIVE_IMAGE_MIMES.contains(&normalized.as_str())
        || normalized == "text/plain"
        || normalized == "application/pdf"
}

/// `ChatAttachment` subset read by `toOpenCodeFileParts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeFileAttachment {
    pub attachment_type: String,
    pub is_pasted_text: bool,
    pub mime_type: String,
    pub name: String,
    pub size_bytes: i64,
}

/// `FilePartInput` shape (`toOpenCodeFileParts`, lines 433–464).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePartInput {
    pub mime: String,
    pub filename: String,
    pub url: String,
}

/// `toOpenCodeFileParts` (lines 433–464). `path_to_file_url` is the
/// `NodeURL.pathToFileURL(...).href` slice.
pub fn to_open_code_file_parts(
    attachments: Option<&[OpenCodeFileAttachment]>,
    resolve_path: &dyn Fn(&OpenCodeFileAttachment) -> Option<String>,
    path_to_file_url: &dyn Fn(&str) -> String,
) -> Vec<FilePartInput> {
    let mut parts: Vec<FilePartInput> = Vec::new();
    for attachment in attachments.unwrap_or(&[]) {
        if attachment.attachment_type == "file" && attachment.is_pasted_text {
            continue;
        }
        if !is_open_code_native_file_part(&attachment.mime_type, attachment.size_bytes) {
            continue;
        }
        let Some(path) = resolve_path(attachment) else {
            continue;
        };
        parts.push(FilePartInput {
            mime: attachment.mime_type.clone(),
            filename: attachment.name.clone(),
            url: path_to_file_url(&path),
        });
    }
    parts
}

/// `ProviderApprovalDecision` → OpenCode permission reply (lines 466–480).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodePermissionReply {
    Once,
    Always,
    Reject,
}

impl OpenCodePermissionReply {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Always => "always",
            Self::Reject => "reject",
        }
    }
}

pub fn to_open_code_permission_reply(decision: &str) -> OpenCodePermissionReply {
    match decision {
        "accept" => OpenCodePermissionReply::Once,
        "acceptForSession" | "acceptAlways" => OpenCodePermissionReply::Always,
        _ => OpenCodePermissionReply::Reject,
    }
}

/// `QuestionRequest` question shape read by `toOpenCodeQuestionAnswers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeQuestion {
    pub header: String,
    pub question: String,
}

/// `toOpenCodeQuestionAnswers` (lines 482–499).
pub fn to_open_code_question_answers(
    questions: &[OpenCodeQuestion],
    answers: &serde_json::Map<String, Value>,
) -> Vec<Vec<String>> {
    questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let raw = answers
                .get(&open_code_question_id(index as i64, &question.header))
                .or_else(|| answers.get(&question.header))
                .or_else(|| answers.get(&question.question));
            match raw {
                Some(Value::Array(values)) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                Some(Value::String(text)) => {
                    if text.trim().is_empty() {
                        Vec::new()
                    } else {
                        vec![text.clone()]
                    }
                }
                _ => Vec::new(),
            }
        })
        .collect()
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

    // TS-adjacent: parseServerUrlFromOutput (lines 370-377).
    #[test]
    fn parse_server_url_ignores_unfinished_tail() {
        // A character that lowercases to more bytes must not shift the URL.
        assert_eq!(
            parse_server_url_from_output("İ Server Listening on  HTTP://127.0.0.1:1 ok\n")
                .as_deref(),
            Some("HTTP://127.0.0.1:1")
        );
        let output = "booting\nserver listening on http://127.0.0.1:4096\npartial http://x";
        assert_eq!(
            parse_server_url_from_output(output).as_deref(),
            Some("http://127.0.0.1:4096")
        );
        // A URL on the final (unfinished) line alone does not count.
        assert_eq!(
            parse_server_url_from_output("server listening on http://a"),
            None
        );
        assert_eq!(parse_server_url_from_output("no server here\nmore"), None);
    }

    // TS-adjacent: parseOpenCodeModelSlug (lines 379-396).
    #[test]
    fn model_slug_parsing() {
        assert_eq!(
            parse_open_code_model_slug(Some("openai/gpt-5")),
            Some(ParsedOpenCodeModelSlug {
                provider_id: "openai".to_string(),
                model_id: "gpt-5".to_string(),
            })
        );
        // First slash splits; model IDs keep later slashes.
        assert_eq!(
            parse_open_code_model_slug(Some("local/qwen3-coder-next-latest")).map(|p| p.model_id),
            Some("qwen3-coder-next-latest".to_string())
        );
        assert_eq!(parse_open_code_model_slug(Some("noslash")), None);
        assert_eq!(parse_open_code_model_slug(Some("/model")), None);
        assert_eq!(parse_open_code_model_slug(Some("provider/")), None);
        assert_eq!(parse_open_code_model_slug(None), None);
        assert_eq!(
            parse_open_code_model_slug(Some("  openai/gpt-5  "))
                .expect("trimmed")
                .provider_id,
            "openai"
        );
    }

    // TS-adjacent: openCodeVariant default suppression (lines 398-401).
    #[test]
    fn variant_default_suppression() {
        assert_eq!(open_code_variant(Some(DEFAULT_VARIANT_CHOICE_ID)), None);
        assert_eq!(open_code_variant(Some("high")).as_deref(), Some("high"));
        assert_eq!(open_code_variant(None), None);
    }

    // TS-adjacent: resolveOpenCodeVariant catalog mismatch (lines 307-318).
    #[test]
    fn variant_catalog_gate() {
        let model = ParsedOpenCodeModelSlug {
            provider_id: "openai".to_string(),
            model_id: "gpt-5".to_string(),
        };
        assert_eq!(resolve_open_code_variant(None, Some(&model), None), None);
        assert_eq!(
            resolve_open_code_variant(Some("high"), None, None).as_deref(),
            Some("high")
        );
        let entry = OpenCodeCatalogModelEntry {
            variants: ["low".to_string()].into_iter().collect(),
        };
        assert_eq!(
            resolve_open_code_variant(Some("high"), Some(&model), Some(&entry)),
            None
        );
        assert_eq!(
            resolve_open_code_variant(Some("low"), Some(&model), Some(&entry)).as_deref(),
            Some("low")
        );
        // Unknown catalog entry keeps the persisted selection.
        assert_eq!(
            resolve_open_code_variant(Some("high"), Some(&model), None).as_deref(),
            Some("high")
        );
    }

    // TS-adjacent: openCodeQuestionId slugging (lines 403-412).
    #[test]
    fn question_id_slugging() {
        assert_eq!(
            open_code_question_id(0, "Stack trace?"),
            "question-0-stack-trace-"
        );
        assert_eq!(
            open_code_question_id(2, "Hello World"),
            "question-2-hello-world"
        );
        assert_eq!(open_code_question_id(1, ""), "question-1");
        assert_eq!(open_code_question_id(1, "  Stack "), "question-1-stack");
        assert_eq!(open_code_question_id(3, "a_b-c d"), "question-3-a_b-c-d");
    }

    // TS-adjacent: native file-part gating (lines 414-464).
    #[test]
    fn native_file_part_gating() {
        assert!(is_open_code_native_file_part("image/png", 10));
        assert!(is_open_code_native_file_part(" Text/Plain ", 10));
        assert!(is_open_code_native_file_part("application/pdf", 10));
        assert!(!is_open_code_native_file_part("image/svg+xml", 10));
        assert!(!is_open_code_native_file_part("application/json", 10));
        assert!(!is_open_code_native_file_part(
            "image/png",
            OPENCODE_NATIVE_FILE_PART_MAX_BYTES + 1
        ));

        let mk =
            |name: &str, mime: &str, kind: &str, pasted: bool, size: i64| OpenCodeFileAttachment {
                attachment_type: kind.to_string(),
                is_pasted_text: pasted,
                mime_type: mime.to_string(),
                name: name.to_string(),
                size_bytes: size,
            };
        let parts = to_open_code_file_parts(
            Some(&[
                mk("a.png", "image/png", "image", false, 10),
                mk("notes.txt", "text/plain", "file", true, 10),
                mk("doc.pdf", "application/pdf", "file", false, 10),
                mk("data.json", "application/json", "file", false, 10),
            ]),
            &|attachment| Some(format!("/files/{}", attachment.name)),
            &|path| format!("file://{path}"),
        );
        assert_eq!(
            parts.len(),
            2,
            "pasted-text and non-native skipped: {parts:?}"
        );
        assert_eq!(parts[0].url, "file:///files/a.png");
        assert_eq!(parts[1].filename, "doc.pdf");
        // Path-less attachments are skipped.
        assert!(
            to_open_code_file_parts(
                Some(&[mk("a.png", "image/png", "image", false, 10)]),
                &|_attachment| None,
                &|path| path.to_string(),
            )
            .is_empty()
        );
    }

    // TS-adjacent: permission replies + question answers (lines 466-499).
    #[test]
    fn permission_and_question_mapping() {
        assert_eq!(to_open_code_permission_reply("accept").as_str(), "once");
        assert_eq!(
            to_open_code_permission_reply("acceptForSession").as_str(),
            "always"
        );
        assert_eq!(
            to_open_code_permission_reply("acceptAlways").as_str(),
            "always"
        );
        assert_eq!(to_open_code_permission_reply("decline").as_str(), "reject");
        assert_eq!(to_open_code_permission_reply("cancel").as_str(), "reject");
        assert_eq!(to_open_code_permission_reply("bogus").as_str(), "reject");

        let questions = vec![OpenCodeQuestion {
            header: "Stack trace?".to_string(),
            question: "Paste the stack trace".to_string(),
        }];
        let mut answers = serde_json::Map::new();
        answers.insert(
            "question-0-stack-trace-".to_string(),
            serde_json::json!(["a", 1, "b"]),
        );
        assert_eq!(
            to_open_code_question_answers(&questions, &answers),
            vec![vec!["a".to_string(), "b".to_string()]]
        );
        // Header and question-text fallbacks.
        let mut by_header = serde_json::Map::new();
        by_header.insert("Stack trace?".to_string(), serde_json::json!("text"));
        assert_eq!(
            to_open_code_question_answers(&questions, &by_header),
            vec![vec!["text".to_string()]]
        );
        let mut by_question = serde_json::Map::new();
        by_question.insert("Paste the stack trace".to_string(), serde_json::json!("  "));
        assert!(to_open_code_question_answers(&questions, &by_question)[0].is_empty());
        assert!(to_open_code_question_answers(&questions, &serde_json::Map::new())[0].is_empty());
    }
}
