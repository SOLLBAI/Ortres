#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `packages/source-control-tanstack-source/src/server/TanStackSourceApi.ts`.
//!
//! `layer` is `TanStackSourceApi::make`. The span annotations are not ported.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ortres_shared::js_text::{is_js_space, js_trim};
use reqwest::{Method, Url};
use serde::Serialize;
use serde_json::Value;

use super::server_tan_stack_source_credentials::{
    TanStackSourceCredentialUnavailableError, TanStackSourceCredentials,
};
use super::server_tan_stack_source_hosts::{TANSTACK_SOURCE_HOSTS, tan_stack_source_host};
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, read_limited_text,
};

const MAX_REDIRECTS: usize = 3;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TanStackSourceApiFailure {
    MissingTool,
    Unauthenticated,
    Forbidden,
    RateLimited,
    NotFound,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "_tag", rename_all = "camelCase")]
pub struct TanStackSourceApiError {
    pub host: String,
    pub operation: String,
    pub status: Option<u16>,
    pub reason: TanStackSourceApiFailure,
    pub detail: String,
    /// Epoch milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl TanStackSourceApiError {
    pub fn message(&self) -> String {
        format!(
            "TanStack Source {} failed on {}: {}",
            self.operation, self.host, self.detail
        )
    }
}

impl std::fmt::Display for TanStackSourceApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for TanStackSourceApiError {}

#[derive(Debug, Clone)]
pub struct TanStackSourceApiRequest {
    pub host: String,
    pub operation: String,
    /// `GET` when `None`.
    pub method: Option<Method>,
    /// Below `/api/v1`, starting with `/`.
    pub path: String,
    pub body: Option<Value>,
    pub accept: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TanStackSourceApiResponse {
    pub status: u16,
    /// Keyed by lowercase name.
    pub headers: HashMap<String, String>,
    pub text: String,
}

/// `decodeProblem`: `(error, message)`.
fn decode_problem(text: &str) -> Option<(Option<String>, Option<String>)> {
    let value: Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    let field = |name: &str| match object.get(name) {
        None => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    };
    Some((field("error")?, field("message")?))
}

fn reason_for_status(status: u16) -> TanStackSourceApiFailure {
    match status {
        401 => TanStackSourceApiFailure::Unauthenticated,
        403 => TanStackSourceApiFailure::Forbidden,
        429 => TanStackSourceApiFailure::RateLimited,
        404 => TanStackSourceApiFailure::NotFound,
        _ => TanStackSourceApiFailure::Failed,
    }
}

const MAX_PROBLEM_TEXT: usize = 300;

fn bounded_problem_text(text: Option<&str>) -> Option<String> {
    let line = js_trim(text?)
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if line.is_empty() {
        return None;
    }
    let units: Vec<u16> = line.encode_utf16().collect();
    Some(match units.get(..MAX_PROBLEM_TEXT) {
        Some(head) if units.len() > MAX_PROBLEM_TEXT => {
            format!("{}…", String::from_utf16_lossy(head))
        }
        _ => line,
    })
}

fn credential_failure(
    error: &TanStackSourceCredentialUnavailableError,
) -> TanStackSourceApiFailure {
    match error {
        TanStackSourceCredentialUnavailableError::TanStackSourceCliMissingError { .. } => {
            TanStackSourceApiFailure::MissingTool
        }
        TanStackSourceCredentialUnavailableError::TanStackSourceCliFailedError { .. }
        | TanStackSourceCredentialUnavailableError::TanStackSourceCliTimeoutError { .. } => {
            TanStackSourceApiFailure::Failed
        }
        _ => TanStackSourceApiFailure::Unauthenticated,
    }
}

const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];
/// 307 and 308 keep the method and body; the others only safely repeat a read.
const METHOD_PRESERVING: [u16; 2] = [307, 308];

/// A transferred issue answers 301 with its new place; follow it only within this host's API.
fn redirect_target(
    method: &Method,
    origin: &str,
    from: &str,
    status: u16,
    location: Option<&str>,
) -> Option<String> {
    if !REDIRECTS.contains(&status) {
        return None;
    }
    let location = location?;
    if *method != Method::GET && !METHOD_PRESERVING.contains(&status) {
        return None;
    }
    let target = Url::parse(from).ok()?.join(location).ok()?;
    (target.origin().ascii_serialization() == origin
        && target.username().is_empty()
        && target.password().unwrap_or_default().is_empty()
        && target.path().starts_with("/api/v1/"))
    .then(|| target.to_string())
}

/// JavaScript's `Number(text)` where the answer is finite.
fn finite_number(text: &str) -> Option<f64> {
    let text = js_trim(text);
    if text.is_empty() {
        return Some(0.0);
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = text
            .strip_prefix(prefix)
            .or_else(|| text.strip_prefix(&prefix.to_uppercase()))
        {
            if digits.starts_with('+') {
                return None;
            }
            return u64::from_str_radix(digits, radix)
                .ok()
                .map(|value| value as f64);
        }
    }
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn retry_at_from(headers: &HashMap<String, String>, now: f64) -> Option<f64> {
    let seconds = finite_number(headers.get("retry-after")?)?;
    (seconds >= 0.0).then_some(now + seconds * 1_000.0)
}

fn current_time_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

pub struct TanStackSourceApi {
    http_client: HttpClient,
    credentials: Arc<TanStackSourceCredentials>,
}

impl TanStackSourceApi {
    /// `make`. `http_client` must follow no redirect itself, or it would carry the bearer token
    /// to any target.
    pub fn make(http_client: HttpClient, credentials: Arc<TanStackSourceCredentials>) -> Self {
        Self {
            http_client,
            credentials,
        }
    }

    /// The answer, and whether its text was cut short.
    async fn send(
        &self,
        input: &TanStackSourceApiRequest,
        method: &Method,
        url: &str,
        token: &str,
    ) -> Result<(TanStackSourceApiResponse, bool), String> {
        let mut headers = vec![
            ("authorization".to_string(), format!("Bearer {token}")),
            (
                "accept".to_string(),
                input
                    .accept
                    .clone()
                    .unwrap_or_else(|| "application/json".to_string()),
            ),
            ("user-agent".to_string(), "t3code".to_string()),
        ];
        if input.body.is_some() {
            headers.push(("content-type".to_string(), "application/json".to_string()));
        }
        let request = HttpRequest {
            method: method.clone(),
            url: url.to_string(),
            headers,
            body: input
                .body
                .as_ref()
                .map(|body| body.to_string().into_bytes()),
        };
        let exchange = async {
            let response = (self.http_client)(request).await?;
            let (text, truncated) = read_limited_text(response.body).await?;
            let answer = TanStackSourceApiResponse {
                status: response.status,
                headers: response.headers,
                text,
            };
            Ok::<_, String>((answer, truncated))
        };
        tokio::time::timeout(TIMEOUT, exchange)
            .await
            .unwrap_or_else(|elapsed| Err(elapsed.to_string()))
    }

    /// `request` with the response headers, for routes that answer in them (job logs).
    pub async fn response(
        &self,
        input: TanStackSourceApiRequest,
    ) -> Result<TanStackSourceApiResponse, TanStackSourceApiError> {
        let fail = |status, reason, detail, retry_at, cause| TanStackSourceApiError {
            host: input.host.clone(),
            operation: input.operation.clone(),
            status,
            reason,
            detail,
            retry_at,
            cause,
        };
        // A remote or link may name any host; the token only goes to Source's own.
        let Some(host) = tan_stack_source_host(&input.host) else {
            let detail = format!(
                "TanStack Source lives on {}, not {}.",
                TANSTACK_SOURCE_HOSTS.join(" and "),
                input.host
            );
            return Err(fail(
                None,
                TanStackSourceApiFailure::Failed,
                detail,
                None,
                None,
            ));
        };
        let method = input.method.clone().unwrap_or(Method::GET);
        let credential = self.credentials.get(host).await.map_err(|cause| {
            let message = cause.message();
            fail(
                None,
                credential_failure(&cause),
                message.clone(),
                None,
                Some(message),
            )
        })?;
        let unreachable = |cause| {
            fail(
                None,
                TanStackSourceApiFailure::Failed,
                "Could not reach TanStack Source.".to_string(),
                None,
                Some(cause),
            )
        };
        let origin = format!("https://{host}");
        let token = credential.token.value();
        let mut url = format!("{origin}/api/v1{}", input.path);
        let (mut reply, mut truncated) = self
            .send(&input, &method, &url, token)
            .await
            .map_err(unreachable)?;
        for _ in 0..MAX_REDIRECTS {
            let location = reply.headers.get("location").map(String::as_str);
            let Some(next) = redirect_target(&method, &origin, &url, reply.status, location) else {
                break;
            };
            url = next;
            (reply, truncated) = self
                .send(&input, &method, &url, token)
                .await
                .map_err(unreachable)?;
        }
        let status = reply.status;
        if (200..300).contains(&status) {
            if truncated {
                return Err(fail(
                    Some(status),
                    TanStackSourceApiFailure::Failed,
                    "TanStack Source sent a response too large to read.".to_string(),
                    None,
                    None,
                ));
            }
            return Ok(reply);
        }
        // The source may hold a newer token than the one that was refused.
        if status == 401 {
            self.credentials.invalidate(host).await;
        }
        let problem = decode_problem(&reply.text);
        let told = problem
            .as_ref()
            .and_then(|(error, message)| error.as_deref().or(message.as_deref()));
        let detail = bounded_problem_text(told)
            .unwrap_or_else(|| format!("TanStack Source answered HTTP {status}."));
        let retry_at = if status == 429 {
            retry_at_from(&reply.headers, current_time_millis())
        } else {
            None
        };
        Err(fail(
            Some(status),
            reason_for_status(status),
            detail,
            retry_at,
            None,
        ))
    }

    /// The response text.
    pub async fn request(
        &self,
        input: TanStackSourceApiRequest,
    ) -> Result<String, TanStackSourceApiError> {
        Ok(self.response(input).await?.text)
    }
}

/// Credentials from the environment and a source that answers from a list, for this folder's tests.
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod testing {
    use std::sync::Mutex;

    use futures::{StreamExt, stream};
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_github::server_git_hub_credentials::{
        BoxFuture, HostSettings,
    };
    use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;

    struct NoSettings;

    impl HostSettings for NoSettings {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            Box::pin(async { Ok(json!({})) })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
        fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
    }

    pub fn credentials() -> Arc<TanStackSourceCredentials> {
        Arc::new(TanStackSourceCredentials::make(
            Arc::new(NoSettings),
            Arc::new(|input| panic!("unexpected process {}", input.command)),
            HashMap::from([("SRC_TOKEN".to_string(), "env-token".to_string())]),
            "/server".to_string(),
        ))
    }

    pub type Seen = Arc<Mutex<Vec<HttpRequest>>>;

    /// `(status, headers, body chunks)` per request, in order; a 404 once they run out.
    pub fn source(
        answers: Vec<(u16, Vec<(&'static str, &'static str)>, Vec<String>)>,
    ) -> (HttpClient, Seen) {
        let seen: Seen = Arc::default();
        let recorded = Arc::clone(&seen);
        let answers = Mutex::new(answers.into_iter());
        let client: HttpClient = Arc::new(move |request| {
            recorded.lock().unwrap().push(request);
            let (status, headers, chunks) =
                answers
                    .lock()
                    .unwrap()
                    .next()
                    .unwrap_or((404, Vec::new(), Vec::new()));
            Box::pin(async move {
                Ok(HttpResponse {
                    status,
                    headers: headers
                        .into_iter()
                        .map(|(name, value)| (name.to_string(), value.to_string()))
                        .collect(),
                    body: stream::iter(chunks.into_iter().map(|chunk| Ok(chunk.into_bytes())))
                        .boxed(),
                })
            })
        });
        (client, seen)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::testing::{credentials, source};
    use super::*;
    use crate::forge::source_control_github::server_git_hub_rest::DEFAULT_MAX_RESPONSE_BYTES;

    fn input(host: &str, method: Method) -> TanStackSourceApiRequest {
        TanStackSourceApiRequest {
            host: host.to_string(),
            operation: "read".to_string(),
            body: (method != Method::GET).then(|| json!({ "a": 1 })),
            method: Some(method),
            path: "/thing".to_string(),
            accept: None,
        }
    }

    #[tokio::test]
    async fn refuses_a_host_that_is_not_sources() {
        let (client, seen) = source(Vec::new());
        let api = TanStackSourceApi::make(client, credentials());
        let error = api
            .request(input("github.com", Method::GET))
            .await
            .unwrap_err();
        assert_eq!(
            error.message(),
            "TanStack Source read failed on github.com: TanStack Source lives on source.tanstack.com, not github.com."
        );
        assert_eq!(
            (error.status, error.reason),
            (None, TanStackSourceApiFailure::Failed)
        );
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn names_the_reason_and_the_detail_of_a_refusal() {
        for (status, reason) in [
            (401, TanStackSourceApiFailure::Unauthenticated),
            (403, TanStackSourceApiFailure::Forbidden),
            (429, TanStackSourceApiFailure::RateLimited),
            (404, TanStackSourceApiFailure::NotFound),
            (500, TanStackSourceApiFailure::Failed),
        ] {
            let (client, _) = source(vec![(status, Vec::new(), vec!["{}".to_string()])]);
            let api = TanStackSourceApi::make(client, credentials());
            let error = api
                .request(input("source.tanstack.com", Method::GET))
                .await
                .unwrap_err();
            assert_eq!((error.status, error.reason), (Some(status), reason));
            assert_eq!(
                error.detail,
                format!("TanStack Source answered HTTP {status}.")
            );
            assert_eq!(error.retry_at, None);
        }
        for (problem, detail) in [
            (json!({ "error": " a \n b ", "message": "M" }), "a b"),
            (json!({ "message": "M" }), "M"),
            (
                json!({ "error": "", "message": "M" }),
                "TanStack Source answered HTTP 409.",
            ),
            (
                json!({ "error": null, "message": "M" }),
                "TanStack Source answered HTTP 409.",
            ),
        ] {
            let (client, _) = source(vec![(409, Vec::new(), vec![problem.to_string()])]);
            let api = TanStackSourceApi::make(client, credentials());
            let error = api
                .request(input("source.tanstack.com", Method::GET))
                .await
                .unwrap_err();
            assert_eq!(error.detail, detail);
        }
        assert_eq!(
            bounded_problem_text(Some(&"x".repeat(MAX_PROBLEM_TEXT + 1))),
            Some(format!("{}…", "x".repeat(MAX_PROBLEM_TEXT)))
        );
    }

    #[tokio::test]
    async fn refuses_an_answer_over_the_limit_and_says_so() {
        let whole = "x".repeat(DEFAULT_MAX_RESPONSE_BYTES);
        let over = || vec![whole.clone(), "x".to_string()];
        let (client, _) = source(vec![
            (200, Vec::new(), vec![whole.clone()]),
            (200, Vec::new(), over()),
            (404, Vec::new(), over()),
        ]);
        let api = TanStackSourceApi::make(client, credentials());
        let read = async || api.request(input("source.tanstack.com", Method::GET)).await;
        assert_eq!(read().await.unwrap().len(), whole.len());
        let error = read().await.unwrap_err();
        assert_eq!(
            error.detail,
            "TanStack Source sent a response too large to read."
        );
        assert_eq!(error.reason, TanStackSourceApiFailure::Failed);
        // A refusal keeps its own reason, however long its page is.
        let error = read().await.unwrap_err();
        assert_eq!(error.reason, TanStackSourceApiFailure::NotFound);
    }

    #[test]
    fn reads_retry_after_as_seconds_from_now() {
        let headers = |value: &str| HashMap::from([("retry-after".to_string(), value.to_string())]);
        assert_eq!(retry_at_from(&headers("2"), 1_000.0), Some(3_000.0));
        assert_eq!(retry_at_from(&headers(""), 1_000.0), Some(1_000.0));
        assert_eq!(retry_at_from(&headers("-1"), 1_000.0), None);
        assert_eq!(retry_at_from(&headers("soon"), 1_000.0), None);
        assert_eq!(retry_at_from(&headers("inf"), 1_000.0), None);
        assert_eq!(retry_at_from(&HashMap::new(), 1_000.0), None);
    }

    #[tokio::test]
    async fn follows_a_redirect_only_inside_the_api_and_keeps_writes_whole() {
        for (status, sent) in [(301, 1), (302, 1), (303, 1), (307, 2), (308, 2)] {
            let (client, seen) = source(vec![
                (status, vec![("location", "/api/v1/other")], Vec::new()),
                (200, Vec::new(), vec!["ok".to_string()]),
            ]);
            let api = TanStackSourceApi::make(client, credentials());
            let result = api
                .request(input("source.tanstack.com", Method::POST))
                .await;
            assert_eq!(result.is_ok(), sent == 2, "{status}");
            assert_eq!(seen.lock().unwrap().len(), sent, "{status}");
        }
        for location in [
            "/api/other",
            "https://example.com/api/v1/other",
            "https://user:pass@source.tanstack.com/api/v1/other",
        ] {
            let (client, seen) = source(vec![(302, vec![("location", location)], Vec::new())]);
            let api = TanStackSourceApi::make(client, credentials());
            assert!(
                api.request(input("source.tanstack.com", Method::GET))
                    .await
                    .is_err()
            );
            assert_eq!(seen.lock().unwrap().len(), 1, "{location}");
        }
        let again = || {
            (
                302,
                vec![("location", "/api/v1/thing")],
                Vec::<String>::new(),
            )
        };
        let (client, seen) = source((0..5).map(|_| again()).collect());
        let api = TanStackSourceApi::make(client, credentials());
        let error = api
            .request(input("source.tanstack.com", Method::GET))
            .await
            .unwrap_err();
        assert_eq!(error.status, Some(302));
        assert_eq!(seen.lock().unwrap().len(), 1 + MAX_REDIRECTS);
    }

    #[test]
    fn tells_a_missing_cli_from_a_missing_sign_in() {
        let host = "source.tanstack.com".to_string();
        for (error, reason) in [
            (
                TanStackSourceCredentialUnavailableError::TanStackSourceCliMissingError {
                    host: host.clone(),
                },
                TanStackSourceApiFailure::MissingTool,
            ),
            (
                TanStackSourceCredentialUnavailableError::TanStackSourceHostDisabledError {
                    host: host.clone(),
                },
                TanStackSourceApiFailure::Unauthenticated,
            ),
            (
                TanStackSourceCredentialUnavailableError::TanStackSourceCliFailedError {
                    host,
                    cause: Value::Null,
                },
                TanStackSourceApiFailure::Failed,
            ),
        ] {
            assert_eq!(credential_failure(&error), reason);
        }
    }
}
