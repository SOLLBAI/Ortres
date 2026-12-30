//! Port of `packages/source-control-gitcafe/src/server/GitCafeApi.ts`.
//!
//! `layer` is `GitCafeApi::make`. The span annotations are not ported.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::Duration;

use ortres_shared::js_text::{is_js_space, js_trim};
use reqwest::{Method, Url};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::server_git_cafe_credentials::{GitCafeCredentialUnavailableError, GitCafeCredentials};
use super::server_git_cafe_hosts::{GITCAFE_HOSTS, git_cafe_host};
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, read_limited_text,
};

const MAX_REDIRECTS: usize = 3;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitCafeApiFailure {
    MissingTool,
    Unauthenticated,
    RateLimited,
    NotFound,
    Failed,
}

impl GitCafeApiFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingTool => "missing-tool",
            Self::Unauthenticated => "unauthenticated",
            Self::RateLimited => "rate-limited",
            Self::NotFound => "not-found",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag", rename_all = "camelCase")]
pub struct GitCafeApiError {
    pub host: String,
    pub operation: String,
    pub status: Option<u16>,
    pub reason: GitCafeApiFailure,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_facing_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl GitCafeApiError {
    pub fn message(&self) -> String {
        format!(
            "GitCafe {} failed on {}: {}",
            self.operation, self.host, self.detail
        )
    }

    /// The error as another error's `cause`.
    pub fn to_cause(&self) -> String {
        match serde_json::to_value(self) {
            Ok(mut cause) => {
                cause["message"] = Value::from(self.message());
                cause.to_string()
            }
            Err(_) => self.message(),
        }
    }
}

impl std::fmt::Display for GitCafeApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for GitCafeApiError {}

#[derive(Debug, Clone)]
pub struct GitCafeApiRequest {
    pub host: String,
    pub operation: String,
    pub method: Method,
    pub path: String,
    pub body: Option<Value>,
}

/// `Schema.optional`: the key may be missing, but null is refused.
pub(super) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// `encodeURIComponent`.
pub(super) fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `URLSearchParams.toString`.
pub(super) fn search_params(params: &[(&str, String)]) -> String {
    let encode = |value: &str| -> String {
        value
            .bytes()
            .map(|byte| match byte {
                b' ' => "+".to_string(),
                _ if byte.is_ascii_alphanumeric() || b"*-._".contains(&byte) => {
                    char::from(byte).to_string()
                }
                _ => format!("%{byte:02X}"),
            })
            .collect()
    };
    params
        .iter()
        .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

#[derive(Deserialize)]
struct Problem {
    #[serde(default, deserialize_with = "present")]
    title: Option<String>,
    #[serde(default, deserialize_with = "present")]
    detail: Option<String>,
}

fn decode_problem(text: &str) -> Option<Problem> {
    serde_json::from_str(text).ok()
}

fn reason_for_status(status: u16) -> GitCafeApiFailure {
    match status {
        401 => GitCafeApiFailure::Unauthenticated,
        429 => GitCafeApiFailure::RateLimited,
        404 => GitCafeApiFailure::NotFound,
        _ => GitCafeApiFailure::Failed,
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

fn credential_failure(error: &GitCafeCredentialUnavailableError) -> GitCafeApiFailure {
    match error {
        GitCafeCredentialUnavailableError::GitCafeCliMissingError { .. } => {
            GitCafeApiFailure::MissingTool
        }
        GitCafeCredentialUnavailableError::GitCafeNotSignedInError { .. }
        | GitCafeCredentialUnavailableError::SettingsSecretUnresolvedError(_) => {
            GitCafeApiFailure::Unauthenticated
        }
        _ => GitCafeApiFailure::Failed,
    }
}

const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];
/// 307 and 308 keep the method and body; the others only safely repeat a read.
const METHOD_PRESERVING: [u16; 2] = [307, 308];

struct Answer {
    status: u16,
    location: Option<String>,
    text: String,
    truncated: bool,
}

fn redirect_target(method: &Method, origin: &str, from: &str, response: &Answer) -> Option<String> {
    if !REDIRECTS.contains(&response.status) {
        return None;
    }
    let location = response.location.as_deref()?;
    if *method != Method::GET && !METHOD_PRESERVING.contains(&response.status) {
        return None;
    }
    let target = Url::parse(from).ok()?.join(location).ok()?;
    (target.origin().ascii_serialization() == origin
        && target.username().is_empty()
        && target.password().unwrap_or_default().is_empty()
        && target.path().starts_with("/api/"))
    .then(|| target.to_string())
}

pub struct GitCafeApi {
    http_client: HttpClient,
    credentials: Arc<GitCafeCredentials>,
}

impl GitCafeApi {
    /// `make`. `http_client` must follow no redirect itself, or it would carry the bearer token
    /// to any target.
    pub fn make(http_client: HttpClient, credentials: Arc<GitCafeCredentials>) -> Self {
        Self {
            http_client,
            credentials,
        }
    }

    async fn send(
        &self,
        method: &Method,
        url: &str,
        token: &str,
        body: Option<&Value>,
    ) -> Result<Answer, String> {
        let mut headers = vec![
            ("authorization".to_string(), format!("Bearer {token}")),
            ("accept".to_string(), "application/json".to_string()),
            ("user-agent".to_string(), "t3code".to_string()),
        ];
        if body.is_some() {
            headers.push(("content-type".to_string(), "application/json".to_string()));
        }
        let request = HttpRequest {
            method: method.clone(),
            url: url.to_string(),
            headers,
            body: body.map(|body| body.to_string().into_bytes()),
        };
        let exchange = async {
            let response = (self.http_client)(request).await?;
            let (text, truncated) = read_limited_text(response.body).await?;
            Ok::<_, String>(Answer {
                status: response.status,
                location: response.headers.get("location").cloned(),
                text,
                truncated,
            })
        };
        tokio::time::timeout(TIMEOUT, exchange)
            .await
            .unwrap_or_else(|elapsed| Err(elapsed.to_string()))
    }

    pub async fn request(&self, input: GitCafeApiRequest) -> Result<String, GitCafeApiError> {
        let fail = |status, reason, detail, cause| GitCafeApiError {
            host: input.host.clone(),
            operation: input.operation.clone(),
            status,
            reason,
            detail,
            user_facing_detail: None,
            cause,
        };
        // Remote URLs must not send tokens outside GitCafe's hosts.
        let Some(host) = git_cafe_host(&input.host) else {
            let detail = format!(
                "GitCafe lives on {}, not {}.",
                GITCAFE_HOSTS.join(" and "),
                input.host
            );
            return Err(fail(None, GitCafeApiFailure::Failed, detail, None));
        };
        let credential = self.credentials.get(host).await.map_err(|cause| {
            let message = cause.message();
            fail(
                None,
                credential_failure(&cause),
                message.clone(),
                Some(message),
            )
        })?;
        let unreachable = |cause| {
            fail(
                None,
                GitCafeApiFailure::Failed,
                "Could not reach GitCafe.".to_string(),
                Some(cause),
            )
        };
        let origin = format!("https://{host}");
        let method = &input.method;
        let (token, body) = (credential.token.value(), input.body.as_ref());
        // A renumbered pull request (provisional number replaced by the synced GitHub one)
        // answers with a redirect; follow it only within this host's API.
        let mut url = format!("{origin}/api{}", input.path);
        let mut response = self
            .send(method, &url, token, body)
            .await
            .map_err(unreachable)?;
        for _ in 0..MAX_REDIRECTS {
            let Some(next) = redirect_target(method, &origin, &url, &response) else {
                break;
            };
            url = next;
            response = self
                .send(method, &url, token, body)
                .await
                .map_err(unreachable)?;
        }
        let Answer {
            status,
            text,
            truncated,
            ..
        } = response;
        if (200..300).contains(&status) {
            if truncated {
                let detail = "GitCafe sent a response too large to read.".to_string();
                return Err(fail(Some(status), GitCafeApiFailure::Failed, detail, None));
            }
            return Ok(text);
        }
        // The source may hold a newer token than the one that was refused.
        if status == 401 {
            self.credentials.invalidate(host);
        }
        let problem = decode_problem(&text);
        let told = problem
            .as_ref()
            .and_then(|problem| problem.detail.as_deref().or(problem.title.as_deref()));
        let detail = bounded_problem_text(told)
            .unwrap_or_else(|| format!("GitCafe answered HTTP {status}."));
        Err(fail(Some(status), reason_for_status(status), detail, None))
    }
}

/// A GitCafe that answers from a table of `"METHOD /path"` routes, for this folder's tests.
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod testing {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::{StreamExt, stream};
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_github::server_git_hub_credentials::{
        BoxFuture, HostSettings,
    };
    use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;

    #[derive(Debug, Clone)]
    pub struct SentRequest {
        pub method: String,
        pub path: String,
        pub query: Vec<(String, String)>,
        pub host: String,
        pub body: Option<Value>,
    }

    impl SentRequest {
        pub fn query(&self, name: &str) -> Option<&str> {
            self.query
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }

        pub fn line(&self) -> String {
            format!("{} {}", self.method, self.path)
        }

        pub fn body(&self) -> &Value {
            self.body.as_ref().expect("a request body")
        }
    }

    pub enum Reply {
        Json(Value),
        Raw {
            status: u16,
            location: Option<String>,
            text: String,
        },
    }

    pub type Route = Box<dyn Fn(&SentRequest) -> Reply + Send + Sync>;
    pub type Routes = Vec<(String, Route)>;

    pub fn route(
        line: &str,
        answer: impl Fn(&SentRequest) -> Value + Send + Sync + 'static,
    ) -> (String, Route) {
        (
            line.to_string(),
            Box::new(move |request| Reply::Json(answer(request))),
        )
    }

    pub fn fixed(line: &str, answer: Value) -> (String, Route) {
        route(line, move |_| answer.clone())
    }

    pub fn refused(line: &str, status: u16, text: &str) -> (String, Route) {
        let text = text.to_string();
        let answer: Route = Box::new(move |_| Reply::Raw {
            status,
            location: None,
            text: text.clone(),
        });
        (line.to_string(), answer)
    }

    pub fn moved(line: &str, status: u16, location: &str) -> (String, Route) {
        let location = location.to_string();
        let answer: Route = Box::new(move |_| Reply::Raw {
            status,
            location: Some(location.clone()),
            text: String::new(),
        });
        (line.to_string(), answer)
    }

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

    pub struct FakeGitCafe {
        pub api: Arc<GitCafeApi>,
        sent: Arc<Mutex<Vec<SentRequest>>>,
    }

    impl FakeGitCafe {
        pub fn new(routes: Routes) -> Self {
            Self::with(routes, 200, &[("CAFE_TOKEN", "env-token")])
        }

        /// Later routes win. `status` answers every JSON route.
        pub fn with(routes: Routes, status: u16, env: &[(&str, &str)]) -> Self {
            let sent: Arc<Mutex<Vec<SentRequest>>> = Arc::default();
            let recorded = Arc::clone(&sent);
            let client: HttpClient = Arc::new(move |request| {
                let url = Url::parse(&request.url).unwrap();
                let authorization = request
                    .headers
                    .iter()
                    .find(|(name, _)| name == "authorization");
                assert_eq!(authorization.unwrap().1, "Bearer env-token");
                let entry = SentRequest {
                    method: request.method.to_string(),
                    path: url.path().strip_prefix("/api").unwrap().to_string(),
                    query: url
                        .query_pairs()
                        .map(|(name, value)| (name.into_owned(), value.into_owned()))
                        .collect(),
                    host: url.host_str().unwrap().to_string(),
                    body: request
                        .body
                        .map(|body| serde_json::from_slice(&body).unwrap()),
                };
                recorded.lock().unwrap().push(entry.clone());
                let line = entry.line();
                let answer = routes.iter().rev().find(|(name, _)| *name == line);
                let reply = answer.map_or_else(
                    || Reply::Raw {
                        status: 404,
                        location: None,
                        text: json!({ "type": "https://cafe.sh/errors/not-found" }).to_string(),
                    },
                    |(_, answer)| answer(&entry),
                );
                let (status, location, text) = match reply {
                    Reply::Json(value) => (status, None, value.to_string()),
                    Reply::Raw {
                        status,
                        location,
                        text,
                    } => (status, location, text),
                };
                let headers = location
                    .map(|location| ("location".to_string(), location))
                    .into_iter()
                    .collect();
                Box::pin(async move {
                    Ok(HttpResponse {
                        status,
                        headers,
                        body: stream::iter([Ok(text.into_bytes())]).boxed(),
                    })
                })
            });
            let env: HashMap<String, String> = env
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            let credentials = GitCafeCredentials::make(
                Arc::new(NoSettings),
                Arc::new(|input| panic!("unexpected process {}", input.command)),
                env,
                "/server".to_string(),
            );
            Self {
                api: Arc::new(GitCafeApi::make(client, Arc::new(credentials))),
                sent,
            }
        }

        pub fn sent(&self) -> Vec<SentRequest> {
            self.sent.lock().unwrap().clone()
        }

        pub fn last(&self) -> SentRequest {
            self.sent().pop().expect("a sent request")
        }

        pub fn lines(&self) -> Vec<String> {
            self.sent().iter().map(SentRequest::line).collect()
        }

        pub fn writes(&self) -> Vec<String> {
            self.sent()
                .iter()
                .filter(|request| request.method != "GET")
                .map(SentRequest::line)
                .collect()
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::testing::{FakeGitCafe, Routes, fixed, moved, refused};
    use super::*;
    use crate::forge::source_control_github::server_git_hub_rest::DEFAULT_MAX_RESPONSE_BYTES;

    async fn request(
        server: &FakeGitCafe,
        host: &str,
        method: Method,
    ) -> Result<String, GitCafeApiError> {
        let body = (method != Method::GET).then(|| json!({ "a": 1 }));
        server
            .api
            .request(GitCafeApiRequest {
                host: host.to_string(),
                operation: "read".to_string(),
                method,
                path: "/thing".to_string(),
                body,
            })
            .await
    }

    async fn error(routes: Routes) -> GitCafeApiError {
        let server = FakeGitCafe::new(routes);
        request(&server, "git.cafe", Method::GET).await.unwrap_err()
    }

    #[tokio::test]
    async fn refuses_a_host_that_is_not_git_cafes() {
        let server = FakeGitCafe::new(Vec::new());
        let error = request(&server, "github.com", Method::GET)
            .await
            .unwrap_err();
        assert_eq!(
            error.message(),
            "GitCafe read failed on github.com: GitCafe lives on git.cafe and staging.git.cafe, not github.com."
        );
        assert_eq!(
            (error.status, error.reason),
            (None, GitCafeApiFailure::Failed)
        );
        assert!(server.sent().is_empty());
    }

    #[tokio::test]
    async fn names_the_problem_and_the_reason_of_a_refusal() {
        for (status, reason) in [
            (401, GitCafeApiFailure::Unauthenticated),
            (429, GitCafeApiFailure::RateLimited),
            (404, GitCafeApiFailure::NotFound),
            (500, GitCafeApiFailure::Failed),
        ] {
            let error = error(vec![refused("GET /thing", status, "{}")]).await;
            assert_eq!((error.status, error.reason), (Some(status), reason));
            assert_eq!(error.detail, format!("GitCafe answered HTTP {status}."));
        }
        for (problem, detail) in [
            (json!({ "title": "T", "detail": " a \n b " }), "a b"),
            (json!({ "title": "T" }), "T"),
            (
                json!({ "title": "T", "detail": "" }),
                "GitCafe answered HTTP 409.",
            ),
            (
                json!({ "title": "T", "detail": null }),
                "GitCafe answered HTTP 409.",
            ),
        ] {
            let error = error(vec![refused("GET /thing", 409, &problem.to_string())]).await;
            assert_eq!(error.detail, detail);
        }
        let problem = json!({ "detail": "x".repeat(MAX_PROBLEM_TEXT + 1) }).to_string();
        let error = error(vec![refused("GET /thing", 409, &problem)]).await;
        assert_eq!(error.detail, format!("{}…", "x".repeat(MAX_PROBLEM_TEXT)));
    }

    #[tokio::test]
    async fn refuses_an_answer_over_the_limit_and_says_so() {
        let whole = "x".repeat(DEFAULT_MAX_RESPONSE_BYTES);
        let server = FakeGitCafe::new(vec![refused("GET /thing", 200, &whole)]);
        let text = request(&server, "git.cafe", Method::GET).await.unwrap();
        assert_eq!(text.len(), whole.len());

        let over = format!("{whole}x");
        let refusal = error(vec![refused("GET /thing", 200, &over)]).await;
        assert_eq!(refusal.detail, "GitCafe sent a response too large to read.");
        assert_eq!(refusal.reason, GitCafeApiFailure::Failed);
        // A refusal keeps its own reason, however long its page is.
        let refusal = error(vec![refused("GET /thing", 404, &over)]).await;
        assert_eq!(refusal.reason, GitCafeApiFailure::NotFound);
    }

    #[tokio::test]
    async fn repeats_a_write_only_over_a_redirect_that_keeps_its_method() {
        for (status, sent) in [(301, 1), (302, 1), (303, 1), (307, 2), (308, 2)] {
            let server = FakeGitCafe::new(vec![
                moved("POST /thing", status, "/api/other"),
                fixed("POST /other", json!({})),
            ]);
            let result = request(&server, "git.cafe", Method::POST).await;
            assert_eq!(result.is_ok(), sent == 2, "{status}");
            let requests = server.sent();
            assert_eq!(requests.len(), sent, "{status}");
            assert!(
                requests
                    .iter()
                    .all(|request| *request.body() == json!({ "a": 1 }))
            );
        }
    }

    #[tokio::test]
    async fn stops_following_redirects_after_three_and_refuses_credentials_in_one() {
        let server = FakeGitCafe::new(vec![moved("GET /thing", 302, "/api/thing")]);
        let error = request(&server, "git.cafe", Method::GET).await.unwrap_err();
        assert_eq!(error.status, Some(302));
        assert_eq!(server.sent().len(), 1 + MAX_REDIRECTS);

        let server = FakeGitCafe::new(vec![moved(
            "GET /thing",
            302,
            "https://user:pass@git.cafe/api/other",
        )]);
        assert!(request(&server, "git.cafe", Method::GET).await.is_err());
        assert_eq!(server.sent().len(), 1);
    }

    #[test]
    fn tells_a_missing_cli_from_a_missing_sign_in() {
        let host = "git.cafe".to_string();
        for (error, reason) in [
            (
                GitCafeCredentialUnavailableError::GitCafeCliMissingError { host: host.clone() },
                GitCafeApiFailure::MissingTool,
            ),
            (
                GitCafeCredentialUnavailableError::GitCafeNotSignedInError { host: host.clone() },
                GitCafeApiFailure::Unauthenticated,
            ),
            (
                GitCafeCredentialUnavailableError::GitCafeCliFailedError {
                    host,
                    cause: Value::Null,
                },
                GitCafeApiFailure::Failed,
            ),
        ] {
            assert_eq!(credential_failure(&error), reason);
        }
    }
}
