//! Port of `packages/source-control-cursor-origin/src/server/OriginCli.ts`.
//!
//! Requests borrow the `origin` CLI's session token and go straight to `api.cursor.com/v1/origin`
//! over one long-lived connection: spawning the CLI per request costs about 0.8s, a warm request
//! about 0.2s. [`reqwest_http_client`] is the production transport (`httpClientLayer`).
#![allow(dead_code)]
// The error carries what the TS error class carries.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::js_text::{js_trim, js_trim_start};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::forge::source_control_core::server_source_control_rate_limit::retry_at_from_header;
use crate::forge::source_control_core::shared_definition::http_url::parse_git_remote_host;
use crate::forge::source_control_cursor_origin::shared_definition::CURSOR_ORIGIN_GIT_HOST;
use crate::forge::source_control_github::server_git_hub_credentials::{
    BoxFuture, ProcessRun, Redacted,
};
use crate::server_source_control_host::{
    SourceControlHost, SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::server_source_control_provider::{
    SourceControlProviderContext, repository_path_from_remote_url,
};

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MISSING_TOKEN_TTL_MS: i64 = 10_000;
/// How long a session is trusted before the CLI is asked again, as the GitHub and GitCafe
/// credentials are.
const SESSION_TTL_MS: i64 = 5 * 60_000;
pub const MAX_OUTPUT_BYTES: usize = 8_000_000;
const API_BASE_URL: &str = "https://api.cursor.com";

pub const ORIGIN_COMMAND: &str = "origin";

/// `OriginCliError["reason"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginCliErrorReason {
    MissingTool,
    Unauthenticated,
    RateLimited,
    NotFound,
    InvalidResponse,
    Failed,
}

impl OriginCliErrorReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingTool => "missing-tool",
            Self::Unauthenticated => "unauthenticated",
            Self::RateLimited => "rate-limited",
            Self::NotFound => "not-found",
            Self::InvalidResponse => "invalid-response",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OriginCliError {
    pub operation: String,
    pub cwd: String,
    pub detail: String,
    pub reason: OriginCliErrorReason,
    pub http_status: Option<u16>,
    /// When a rate-limited request may be sent again, in epoch milliseconds.
    pub retry_at: Option<f64>,
    pub cause: Option<Value>,
}

impl OriginCliError {
    pub(super) fn new(
        operation: &str,
        cwd: &str,
        reason: OriginCliErrorReason,
        detail: &str,
    ) -> Self {
        Self {
            operation: operation.to_string(),
            cwd: cwd.to_string(),
            detail: detail.to_string(),
            reason,
            http_status: None,
            retry_at: None,
            cause: None,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Cursor Origin failed in {}: {}",
            self.operation, self.detail
        )
    }
}

impl std::fmt::Display for OriginCliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for OriginCliError {}

/// `Schema.optional` without `NullOr`: the key may be missing but not `null`.
fn not_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OriginAccount {
    #[serde(default)]
    pub email: Option<String>,
}

/// What `origin auth status --json` reports. Only the fields this package reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginAuthStatus {
    pub authenticated: bool,
    #[serde(default, deserialize_with = "not_null")]
    pub token_valid: Option<bool>,
    #[serde(default)]
    pub account: Option<OriginAccount>,
}

pub fn parse_origin_auth_status(raw: &str) -> Option<OriginAuthStatus> {
    serde_json::from_str(raw).ok()
}

/// The signed-in account's email, which is what `origin auth status` names it by.
pub fn origin_account(status: Option<&OriginAuthStatus>) -> Option<String> {
    let status = status?;
    if !status.authenticated || status.token_valid == Some(false) {
        return None;
    }
    let email = js_trim(status.account.as_ref()?.email.as_deref()?);
    (!email.is_empty()).then(|| email.to_string())
}

#[derive(Deserialize)]
struct OriginNamespace {
    slug: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct OriginNamespaceEntry {
    namespace: OriginNamespace,
}

/// `OriginNamespaceListSchema`.
#[derive(Deserialize)]
struct OriginNamespaceList {
    #[serde(default)]
    namespaces: Option<Vec<OriginNamespaceEntry>>,
}

pub(super) fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `owner/repo` for a REST path, each segment escaped.
pub fn origin_repository_path(repository: &str) -> String {
    let segments: Vec<String> = repository.split('/').map(encode_uri_component).collect();
    format!("/v1/origin/repos/{}", segments.join("/"))
}

/// The message an Origin error body carries, Connect-style or REST-style.
fn error_body_message(body: &str) -> Option<String> {
    let decoded: Value = serde_json::from_str(body).ok()?;
    let decoded = decoded.as_object()?;
    // A field of the wrong type fails the whole decode.
    let text = |value: Option<&Value>| match value {
        None => Some(None),
        Some(value) => value.as_str().map(|text| Some(text.to_string())),
    };
    let message = text(decoded.get("message"))?;
    let error = match decoded.get("error") {
        None => None,
        Some(Value::String(error)) => Some(error.clone()),
        Some(Value::Object(error)) => text(error.get("message"))?,
        Some(_) => return None,
    };
    message.or(error)
}

const UNAUTHENTICATED_DETAIL: &str =
    "Cursor Origin CLI is not signed in. Run `origin auth login` and retry.";

fn matches(pattern: &str, text: &str) -> bool {
    regex::Regex::new(pattern).is_ok_and(|pattern| pattern.is_match(text))
}

/// A failed `origin` command, read from its exit and output.
fn classify_origin_failure(
    operation: &str,
    cwd: &str,
    stdout: &str,
    stderr: &str,
) -> OriginCliError {
    let text = format!("{stderr}\n{stdout}");
    let reason = if matches(
        r"(?i)not authenticated|not (?:logged|signed) in|origin auth login|unauthenticated|unauthorized",
        &text,
    ) {
        OriginCliErrorReason::Unauthenticated
    } else if matches(
        r"(?i)rate.?limit|too many requests|(?-u:\b)429(?-u:\b)",
        &text,
    ) {
        OriginCliErrorReason::RateLimited
    } else if matches(r"(?i)(?-u:\b)not[_ ]found(?-u:\b)", &text) {
        OriginCliErrorReason::NotFound
    } else {
        OriginCliErrorReason::Failed
    };
    let first_line = stderr
        .split('\n')
        .map(js_trim)
        .find(|line| !line.is_empty());
    let detail = if reason == OriginCliErrorReason::Unauthenticated {
        UNAUTHENTICATED_DETAIL.to_string()
    } else if operation == "authToken" {
        "Cursor Origin CLI could not hand over a session token. Check `origin auth status`."
            .to_string()
    } else {
        error_body_message(stdout)
            .or_else(|| {
                first_line.map(|line| {
                    line.strip_prefix("Error:")
                        .map_or(line, js_trim_start)
                        .to_string()
                })
            })
            .unwrap_or_else(|| "Cursor Origin CLI command failed.".to_string())
    };
    OriginCliError::new(operation, cwd, reason, &detail)
}

/// A non-2xx API response.
fn classify_origin_response(
    operation: &str,
    cwd: &str,
    status: u16,
    body: &str,
    headers: &HashMap<String, String>,
    now: i64,
) -> OriginCliError {
    let reason = match status {
        401 => OriginCliErrorReason::Unauthenticated,
        429 => OriginCliErrorReason::RateLimited,
        404 => OriginCliErrorReason::NotFound,
        _ => OriginCliErrorReason::Failed,
    };
    let reset = headers
        .get("x-ratelimit-reset")
        .and_then(|value| js_trim(value).parse::<f64>().ok())
        .map(|seconds| seconds * 1_000.0);
    let retry_at = if reason == OriginCliErrorReason::RateLimited {
        retry_at_from_header(headers.get("retry-after").map(String::as_str), now)
            .map(|at| at as f64)
            .or_else(|| reset.filter(|reset| reset.is_finite() && *reset > now as f64))
    } else {
        None
    };
    let detail = match reason {
        OriginCliErrorReason::Unauthenticated => UNAUTHENTICATED_DETAIL.to_string(),
        OriginCliErrorReason::RateLimited => "Cursor Origin API rate limit exceeded.".to_string(),
        _ => error_body_message(body)
            .unwrap_or_else(|| format!("Cursor Origin request failed (HTTP {status}).")),
    };
    OriginCliError {
        http_status: Some(status),
        retry_at,
        ..OriginCliError::new(operation, cwd, reason, &detail)
    }
}

/// `OriginApiInput`.
#[derive(Debug, Clone, Default)]
pub struct OriginApiInput {
    pub cwd: String,
    pub operation: String,
    /// A full `/v1/origin/...` path, query included.
    pub path: String,
    /// `"GET"`, `"POST"` or `"PATCH"`; `GET` when absent.
    pub method: Option<String>,
    pub body: Option<Value>,
}

/// One request for the transport: JSON in, and `Accept: application/json` with a bearer.
#[derive(Debug, Clone)]
pub struct OriginHttpRequest {
    pub method: String,
    pub url: String,
    pub bearer: Option<Redacted>,
    pub body: Option<Value>,
}

/// Header names are lower case. The transport stops reading at `MAX_OUTPUT_BYTES`.
#[derive(Debug, Clone, Default)]
pub struct OriginHttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: String,
    pub truncated: bool,
}

pub type OriginHttpClient = Arc<
    dyn Fn(OriginHttpRequest) -> BoxFuture<'static, Result<OriginHttpResponse, String>>
        + Send
        + Sync,
>;

/// Origin answers from a few hundred milliseconds away, so a new TLS connection doubles a request.
/// The client's pool holds idle connections until Origin closes them. TLS roots are the client's.
/// Build it with `redirect::Policy::none()`: Node's Origin client follows none.
pub fn reqwest_http_client(client: reqwest::Client) -> OriginHttpClient {
    Arc::new(move |request| {
        let client = client.clone();
        Box::pin(async move { send(client, request).await })
    })
}

/// Transport errors carry no URL or header, so the token cannot reach them.
async fn send(
    client: reqwest::Client,
    request: OriginHttpRequest,
) -> Result<OriginHttpResponse, String> {
    let failed = |error: reqwest::Error| error.without_url().to_string();
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut builder = client.request(method, &request.url);
    if let Some(bearer) = &request.bearer {
        builder = builder
            .bearer_auth(bearer.value())
            .header("accept", "application/json");
    }
    if let Some(body) = &request.body {
        builder = builder.json(body);
    }
    let mut response = builder.send().await.map_err(failed)?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect();
    let mut bytes = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        let room = MAX_OUTPUT_BYTES - bytes.len();
        if chunk.len() > room {
            bytes.extend_from_slice(&chunk[..room]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(OriginHttpResponse {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
        truncated,
    })
}

/// Epoch milliseconds.
pub type OriginClock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Default)]
struct Session {
    token: Option<Result<Redacted, OriginCliError>>,
    token_expires_at: i64,
    /// Which read `token` came from.
    generation: u64,
    viewer_account: Option<String>,
    viewer_expires_at: i64,
}

/// `OriginCli`.
pub struct OriginCli {
    process_run: ProcessRun,
    http_client: OriginHttpClient,
    now: OriginClock,
    /// One token read at a time, so a burst of requests on a cold server spawns the CLI once; a
    /// failed read is shared for a few seconds, so a burst while signed out does not queue one CLI
    /// process per request either.
    session: tokio::sync::Mutex<Session>,
}

impl OriginCli {
    /// `make`.
    pub fn make(
        process_run: ProcessRun,
        http_client: OriginHttpClient,
        now: OriginClock,
    ) -> Arc<Self> {
        Arc::new(Self {
            process_run,
            http_client,
            now,
            session: tokio::sync::Mutex::default(),
        })
    }

    /// `resolveRepository`.
    pub async fn resolve_repository(
        &self,
        host: &dyn SourceControlHost,
        cwd: &str,
        context: Option<&SourceControlProviderContext>,
    ) -> Result<String, OriginCliError> {
        let remote_url = match context {
            Some(context) => Some(context.remote_url.clone()),
            None => match host.resolve_primary_remote_name(cwd.to_string()).await {
                Ok(remote) => host
                    .read_config_value(cwd.to_string(), format!("remote.{remote}.url"))
                    .await
                    .unwrap_or_default(),
                Err(_) => None,
            },
        };
        remote_url
            .filter(|url| {
                parse_git_remote_host(url)
                    .is_some_and(|remote| remote.hostname == CURSOR_ORIGIN_GIT_HOST)
            })
            .and_then(|url| repository_path_from_remote_url(Some(&url)))
            .filter(|repository| !repository.is_empty())
            .ok_or_else(|| {
                OriginCliError::new(
                    "resolveRepository",
                    cwd,
                    OriginCliErrorReason::NotFound,
                    "This checkout has no Cursor Origin remote.",
                )
            })
    }

    async fn run(
        &self,
        cwd: &str,
        operation: &str,
        args: &[&str],
    ) -> Result<SourceControlProcessOutput, OriginCliError> {
        (self.process_run)(SourceControlProcessInput {
            operation: format!("CursorOrigin.{operation}"),
            command: ORIGIN_COMMAND.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            cwd: cwd.to_string(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: Some(HashMap::from([(
                "NO_COLOR".to_string(),
                Some("1".to_string()),
            )])),
            allow_non_zero_exit: Some(true),
            timeout_ms: Some(DEFAULT_TIMEOUT_MS),
            max_output_bytes: Some(MAX_OUTPUT_BYTES),
            output_mode: Some("error".to_string()),
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        })
        .await
        .map_err(|cause| {
            let missing = cause.get("_tag").and_then(Value::as_str) == Some("VcsProcessSpawnError")
                && cause.pointer("/cause/reason/_tag").and_then(Value::as_str) == Some("NotFound");
            let (reason, detail) = if missing {
                (
                    OriginCliErrorReason::MissingTool,
                    "Cursor Origin CLI (`origin`) is required but not available on PATH.",
                )
            } else {
                (
                    OriginCliErrorReason::Failed,
                    "Cursor Origin CLI could not be run.",
                )
            };
            OriginCliError {
                cause: Some(cause),
                ..OriginCliError::new(operation, cwd, reason, detail)
            }
        })
    }

    /// Runs `origin …args` and fails with a classified error on a non-zero exit.
    pub async fn execute(
        &self,
        cwd: &str,
        operation: &str,
        args: &[&str],
    ) -> Result<String, OriginCliError> {
        let result = self.run(cwd, operation, args).await?;
        if result.exit_code.as_i64() != Some(0) {
            return Err(classify_origin_failure(
                operation,
                cwd,
                &result.stdout,
                &result.stderr,
            ));
        }
        Ok(result.stdout)
    }

    /// The CLI's session token, kept a few minutes or until Origin refuses it, with its read number.
    async fn current_token(&self, cwd: &str) -> Result<(Redacted, u64), OriginCliError> {
        let mut session = self.session.lock().await;
        if let Some(token) = &session.token
            && session.token_expires_at > (self.now)()
        {
            return token.clone().map(|token| (token, session.generation));
        }
        let read = self
            .execute(cwd, "authToken", &["auth", "token"])
            .await
            .and_then(|stdout| {
                let read = js_trim(&stdout);
                if read.is_empty() {
                    return Err(OriginCliError::new(
                        "authToken",
                        cwd,
                        OriginCliErrorReason::Unauthenticated,
                        UNAUTHENTICATED_DETAIL,
                    ));
                }
                Ok(Redacted::make(read.to_string()))
            });
        session.generation += 1;
        session.token_expires_at = (self.now)()
            + if read.is_ok() {
                SESSION_TTL_MS
            } else {
                MISSING_TOKEN_TTL_MS
            };
        session.token = Some(read.clone());
        read.map(|token| (token, session.generation))
    }

    /// A late 401 from an old request must not discard another request's fresh token.
    async fn forget_session(&self, refused: u64) {
        let mut session = self.session.lock().await;
        if session.generation == refused && matches!(session.token, Some(Ok(_))) {
            session.token = None;
            session.viewer_account = None;
        }
    }

    async fn send(
        &self,
        input: &OriginApiInput,
        bearer: Redacted,
    ) -> Result<OriginHttpResponse, OriginCliError> {
        let request = OriginHttpRequest {
            method: input.method.clone().unwrap_or_else(|| "GET".to_string()),
            url: format!("{API_BASE_URL}{}", input.path),
            bearer: Some(bearer),
            body: input.body.clone(),
        };
        let failed = |detail: &str| {
            OriginCliError::new(
                &input.operation,
                &input.cwd,
                OriginCliErrorReason::Failed,
                detail,
            )
        };
        let unreachable = |cause: String| OriginCliError {
            cause: Some(Value::String(cause)),
            ..failed("Could not reach Cursor Origin.")
        };
        let response = tokio::time::timeout(
            Duration::from_millis(DEFAULT_TIMEOUT_MS),
            (self.http_client)(request),
        )
        .await
        .map_err(|elapsed| unreachable(elapsed.to_string()))?
        .map_err(unreachable)?;
        if response.truncated {
            return Err(failed("Cursor Origin sent a response too large to read."));
        }
        Ok(response)
    }

    /// One REST request, decoded as `T`.
    pub async fn api<T: DeserializeOwned>(
        &self,
        input: OriginApiInput,
    ) -> Result<T, OriginCliError> {
        let (bearer, read) = self.current_token(&input.cwd).await?;
        let mut exchange = self.send(&input, bearer).await?;
        // A refused token may have been rotated by `origin auth login`; read it again once.
        if exchange.status == 401 {
            self.forget_session(read).await;
            let (bearer, _) = self.current_token(&input.cwd).await?;
            exchange = self.send(&input, bearer).await?;
        }
        if !(200..300).contains(&exchange.status) {
            return Err(classify_origin_response(
                &input.operation,
                &input.cwd,
                exchange.status,
                &exchange.body,
                &exchange.headers,
                (self.now)(),
            ));
        }
        let body = if js_trim(&exchange.body).is_empty() {
            "{}"
        } else {
            &exchange.body
        };
        serde_json::from_str(body).map_err(|cause| OriginCliError {
            cause: Some(Value::String(cause.to_string())),
            ..OriginCliError::new(
                &input.operation,
                &input.cwd,
                OriginCliErrorReason::InvalidResponse,
                "Cursor Origin returned a response this version cannot read.",
            )
        })
    }

    async fn auth_status(&self, cwd: &str) -> Result<OriginAuthStatus, OriginCliError> {
        let result = self
            .run(cwd, "authStatus", &["auth", "status", "--json"])
            .await?;
        if let Some(status) = parse_origin_auth_status(&result.stdout) {
            return Ok(status);
        }
        Err(if result.exit_code.as_i64() != Some(0) {
            classify_origin_failure("authStatus", cwd, &result.stdout, &result.stderr)
        } else {
            OriginCliError::new(
                "authStatus",
                cwd,
                OriginCliErrorReason::InvalidResponse,
                "Cursor Origin returned an unreadable auth status.",
            )
        })
    }

    /// A session's first question is who is signed in, which the CLI answers in most of a second.
    /// The token read and the API connection's TLS handshake happen meanwhile, so the request that
    /// follows starts warm. The API's root takes no credentials and counts against no limit.
    async fn warm_up(&self, cwd: &str) {
        let connect = (self.http_client)(OriginHttpRequest {
            method: "GET".to_string(),
            url: API_BASE_URL.to_string(),
            bearer: None,
            body: None,
        });
        // Only a head start: the request that follows reports any failure.
        let _ = tokio::time::timeout(Duration::from_millis(DEFAULT_TIMEOUT_MS), async {
            tokio::join!(self.current_token(cwd), connect)
        })
        .await;
    }

    /// The signed-in account, held until the session's token is refused.
    pub async fn viewer(self: &Arc<Self>, cwd: &str) -> Result<String, OriginCliError> {
        {
            let session = self.session.lock().await;
            if let Some(account) = &session.viewer_account
                && session.viewer_expires_at > (self.now)()
            {
                return Ok(account.clone());
            }
        }
        let service = Arc::clone(self);
        let warm_cwd = cwd.to_string();
        tokio::spawn(async move { service.warm_up(&warm_cwd).await });
        let status = self.auth_status(cwd).await?;
        let Some(account) = origin_account(Some(&status)) else {
            return Err(OriginCliError::new(
                "viewer",
                cwd,
                OriginCliErrorReason::Unauthenticated,
                UNAUTHENTICATED_DETAIL,
            ));
        };
        let mut session = self.session.lock().await;
        session.viewer_account = Some(account.clone());
        session.viewer_expires_at = (self.now)() + SESSION_TTL_MS;
        Ok(account)
    }

    /// The signed-in user's own namespace slug, which owns their repositories and pull requests.
    pub async fn personal_namespace(&self, cwd: &str) -> Result<String, OriginCliError> {
        let list: OriginNamespaceList = self
            .api(OriginApiInput {
                cwd: cwd.to_string(),
                operation: "personalNamespace".to_string(),
                path: "/v1/origin/namespaces".to_string(),
                ..OriginApiInput::default()
            })
            .await?;
        list.namespaces
            .into_iter()
            .flatten()
            .find(|entry| entry.namespace.kind == "user")
            .map(|entry| entry.namespace.slug)
            .filter(|slug| !slug.is_empty())
            .ok_or_else(|| {
                OriginCliError::new(
                    "personalNamespace",
                    cwd,
                    OriginCliErrorReason::NotFound,
                    "This Cursor account has no Origin namespace. Claim one at cursor.com/codebase.",
                )
            })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn reads_the_signed_in_account() {
        let status = |raw: &str| origin_account(parse_origin_auth_status(raw).as_ref());
        assert_eq!(
            status(r#"{"authenticated":true,"account":{"email":" a@b.dev "}}"#).as_deref(),
            Some("a@b.dev")
        );
        assert_eq!(
            status(r#"{"authenticated":true,"tokenValid":false,"account":{"email":"a@b.dev"}}"#),
            None
        );
        assert_eq!(status(r#"{"authenticated":false}"#), None);
        assert_eq!(status("nope"), None);
    }

    #[test]
    fn escapes_each_segment_of_a_repository_path() {
        assert_eq!(
            origin_repository_path("an owner/re#po"),
            "/v1/origin/repos/an%20owner/re%23po"
        );
    }

    #[test]
    fn classifies_command_failures() {
        let failed = |stderr: &str, stdout: &str| {
            let error = classify_origin_failure("execute", "/repo", stdout, stderr);
            (error.reason.as_str(), error.detail)
        };
        assert_eq!(
            failed("Error: not signed in", ""),
            ("unauthenticated", UNAUTHENTICATED_DETAIL.to_string())
        );
        assert_eq!(failed("HTTP 429", "").0, "rate-limited");
        assert_eq!(failed("Error: not_found", "").0, "not-found");
        assert_eq!(
            failed("\n Error: boom\r\n", ""),
            ("failed", "boom".to_string())
        );
        assert_eq!(failed("x", r#"{"error":{"message":"why"}}"#).1, "why");
        assert_eq!(failed("", "").1, "Cursor Origin CLI command failed.");
        assert_eq!(
            classify_origin_failure("authToken", "/repo", "", "boom").detail,
            "Cursor Origin CLI could not hand over a session token. Check `origin auth status`."
        );
    }

    #[test]
    fn classifies_responses() {
        let headers = HashMap::from([("x-ratelimit-reset".to_string(), "20".to_string())]);
        let limited = classify_origin_response("op", "/repo", 429, "", &headers, 1_000);
        assert_eq!(limited.retry_at, Some(20_000.0));
        assert_eq!(limited.detail, "Cursor Origin API rate limit exceeded.");
        let missing = classify_origin_response("op", "/repo", 404, "", &headers, 1_000);
        assert_eq!(missing.reason, OriginCliErrorReason::NotFound);
        assert_eq!(missing.retry_at, None);
        assert_eq!(missing.detail, "Cursor Origin request failed (HTTP 404).");
        assert_eq!(
            missing.message(),
            "Cursor Origin failed in op: Cursor Origin request failed (HTTP 404)."
        );
    }

    #[tokio::test]
    async fn reads_the_token_again_once_after_a_refusal() {
        let reads = Arc::new(Mutex::new(0));
        let counted = reads.clone();
        let run: ProcessRun = Arc::new(move |_| {
            let mut reads = counted.lock().unwrap();
            *reads += 1;
            let stdout = format!("token-{reads}\n");
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        });
        let http: OriginHttpClient = Arc::new(|request: OriginHttpRequest| {
            let fresh = request
                .bearer
                .as_ref()
                .is_some_and(|b| b.value() == "token-2");
            Box::pin(async move {
                Ok(OriginHttpResponse {
                    status: if fresh { 200 } else { 401 },
                    body: r#"{"namespaces":[{"namespace":{"slug":"me","type":"user"}}]}"#
                        .to_string(),
                    ..OriginHttpResponse::default()
                })
            })
        });
        let cli = OriginCli::make(run, http, Arc::new(|| 0));
        assert_eq!(cli.personal_namespace("/repo").await.unwrap(), "me");
        assert_eq!(cli.personal_namespace("/repo").await.unwrap(), "me");
        assert_eq!(*reads.lock().unwrap(), 2);
    }
}
