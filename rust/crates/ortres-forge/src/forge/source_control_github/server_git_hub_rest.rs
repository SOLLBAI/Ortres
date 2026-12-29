//! Port of `packages/source-control-github/src/server/GitHubRest.ts`.
//!
//! The `HttpClient` is passed in. A server runs with `fetch_http_client(reqwest_http(client))`,
//! which follows redirects like the `fetch` behind the TS `FetchHttpClient`.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use futures::stream::BoxStream;
use ortres_shared::feature_flags::FeatureFlags;
use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::Value;
use tracing::Instrument;

use super::server_git_hub_app_sign_in::{self, Dependencies, GitHubAppSignIn, present};
use super::server_git_hub_credentials::{BoxFuture, GitHubCredentials, HostSettingsOf, ProcessRun};
use super::server_git_hub_http_client;
use super::server_git_hub_quota::{self, GitHubQuota};
use super::server_git_hub_request_policy::{
    GitHubAnswer, GitHubAnswerOutcome, GitHubApiError, GitHubApiRequestError, GitHubHeldCredential,
    GitHubRequest, GitHubRequestContext, GitHubRequestPolicy, RateLimitInput, git_hub_api_urls,
    is_rate_limited,
};
use crate::forge::source_control_core::server_source_control_rate_limit::SourceControlRateLimit;
use crate::node_calls::NodeCalls;
use crate::server_pull_request_utils::normalize_host;
use crate::server_source_control_host::SourceControlHost;

pub(in crate::forge) const DEFAULT_MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// `fetch` gives up after this many redirects.
const MAX_REDIRECTS: usize = 20;

/// `HttpClientRequest`. No `Debug`: the headers hold a token.
#[derive(Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    /// Lowercase names.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// `HttpClientResponse`.
pub struct HttpResponse {
    pub status: u16,
    /// Keyed by lowercase name.
    pub headers: HashMap<String, String>,
    pub body: BoxStream<'static, Result<Vec<u8>, String>>,
}

/// Errors must not name the URL or any header.
pub type HttpClient =
    Arc<dyn Fn(HttpRequest) -> BoxFuture<'static, Result<HttpResponse, String>> + Send + Sync>;

async fn send_with_reqwest(
    client: reqwest::Client,
    request: HttpRequest,
    describe: fn(reqwest::Error) -> String,
) -> Result<HttpResponse, String> {
    let mut builder = client.request(request.method, &request.url);
    for (name, value) in &request.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| error.to_string())?;
        let mut value = HeaderValue::from_str(value).map_err(|error| error.to_string())?;
        value.set_sensitive(name == AUTHORIZATION);
        builder = builder.header(name, value);
    }
    if let Some(body) = request.body {
        builder = builder.body(body);
    }
    let response = builder.send().await.map_err(describe)?;
    let mut headers: HashMap<String, String> = HashMap::new();
    for (name, value) in response.headers() {
        // Header bytes read as Latin-1, and a repeated header is one comma-separated value.
        let value: String = value.as_bytes().iter().copied().map(char::from).collect();
        headers
            .entry(name.as_str().to_string())
            .and_modify(|joined| {
                joined.push_str(", ");
                joined.push_str(&value);
            })
            .or_insert(value);
    }
    Ok(HttpResponse {
        status: response.status().as_u16(),
        headers,
        body: response
            .bytes_stream()
            .map(|chunk| {
                chunk
                    .map(|bytes| bytes.to_vec())
                    .map_err(|error| error.without_url().to_string())
            })
            .boxed(),
    })
}

/// Sends through `client`. Build it with `redirect::Policy::none()`, so that only
/// `fetch_http_client` decides where a request goes next.
pub fn reqwest_http(client: reqwest::Client) -> HttpClient {
    reqwest_http_describing(client, |error| error.without_url().to_string())
}

/// [`reqwest_http`] with its own text for a request that could not be sent, which must not name
/// the URL or any header either.
pub fn reqwest_http_describing(
    client: reqwest::Client,
    describe: fn(reqwest::Error) -> String,
) -> HttpClient {
    Arc::new(move |request| Box::pin(send_with_reqwest(client.clone(), request, describe)))
}

/// [`reqwest_http`] over a client of its own. When that client cannot be built every request
/// fails, so none goes out through one that follows redirects.
pub fn direct_http_client() -> HttpClient {
    let client = ortres_provider::outbound_client::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .build();
    match client {
        Ok(client) => reqwest_http(client),
        Err(error) => {
            let reason = error.to_string();
            Arc::new(move |_| Box::pin(std::future::ready(Err(reason.clone()))))
        }
    }
}

fn without(headers: &mut Vec<(String, String)>, names: &[&str]) {
    headers.retain(|(name, _)| !names.contains(&name.as_str()));
}

/// `fetch`'s redirect rules over a client that follows none: a hop to another origin loses the
/// credentials, and a 301, 302 or 303 can turn into a bodyless GET.
pub fn fetch_http_client(transport: HttpClient) -> HttpClient {
    Arc::new(move |mut request| {
        let transport = Arc::clone(&transport);
        Box::pin(async move {
            let mut url = Url::parse(&request.url).map_err(|_| "Invalid URL".to_string())?;
            let mut redirects = 0;
            loop {
                let response = transport(request.clone()).await?;
                if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                    return Ok(response);
                }
                let Some(location) = response.headers.get("location") else {
                    return Ok(response);
                };
                let destination = url
                    .join(location)
                    .map_err(|_| "Invalid redirect location".to_string())?;
                if !matches!(destination.scheme(), "http" | "https") {
                    return Err("URL scheme must be a HTTP(S) scheme".to_string());
                }
                if redirects == MAX_REDIRECTS {
                    return Err("redirect count exceeded".to_string());
                }
                redirects += 1;
                if destination.origin() != url.origin() {
                    if !destination.username().is_empty() || destination.password().is_some() {
                        return Err(
                            "cross origin not allowed for request mode \"cors\"".to_string()
                        );
                    }
                    without(
                        &mut request.headers,
                        &["authorization", "proxy-authorization", "cookie", "host"],
                    );
                }
                let becomes_get = match response.status {
                    301 | 302 => request.method == Method::POST,
                    303 => request.method != Method::GET && request.method != Method::HEAD,
                    _ => false,
                };
                if becomes_get {
                    request.method = Method::GET;
                    request.body = None;
                    without(
                        &mut request.headers,
                        &[
                            "content-encoding",
                            "content-language",
                            "content-location",
                            "content-type",
                            "content-length",
                        ],
                    );
                }
                request.url = destination.to_string();
                url = destination;
            }
        })
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRestResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: String,
    pub truncated: bool,
    /// Invalid UTF-8 indicates a binary raw file.
    pub invalid_utf8: bool,
}

#[derive(Debug, Clone, Default)]
pub struct GitHubRestInput {
    pub host: String,
    pub operation: String,
    /// Defaults to GET.
    pub method: Option<Method>,
    /// Relative to the API root, including query string.
    pub path: String,
    pub body: Option<Value>,
    /// Defaults to `application/vnd.github+json`.
    pub accept: Option<String>,
    /// Revalidate cached answers; 304 returns successfully without spending quota.
    pub if_none_match: Option<String>,
    pub max_response_bytes: Option<usize>,
    /// Defaults to 30 seconds; a whole pull request's patch may need longer.
    pub timeout: Option<Duration>,
    /// Overrides `GitHubRequestContext::interactive` for this one request.
    pub allow_reserve: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RestErrorDetail {
    Text(String),
    Fields {
        #[serde(default, deserialize_with = "present")]
        message: Option<String>,
        #[serde(default, deserialize_with = "present")]
        field: Option<String>,
        #[serde(default, deserialize_with = "present")]
        code: Option<String>,
    },
}

#[derive(Deserialize)]
struct RestErrors {
    #[serde(default, deserialize_with = "present")]
    message: Option<String>,
    #[serde(default, deserialize_with = "present")]
    errors: Option<Vec<RestErrorDetail>>,
}

fn decode_rest_errors(body: &str) -> Option<RestErrors> {
    let value: Value = serde_json::from_str(body).ok()?;
    // serde would also read a struct from an array.
    if !value.is_object() {
        return None;
    }
    serde_json::from_value(value).ok()
}

fn rest_error_messages(body: &str) -> Option<Vec<String>> {
    let decoded = decode_rest_errors(body)?;
    let details = decoded
        .errors
        .unwrap_or_default()
        .into_iter()
        .filter_map(|error| match error {
            RestErrorDetail::Text(text) => Some(text),
            RestErrorDetail::Fields {
                message: Some(message),
                ..
            } => Some(message),
            RestErrorDetail::Fields {
                field: Some(field),
                code: Some(code),
                ..
            } => Some(format!("{field} {code}")),
            RestErrorDetail::Fields { .. } => None,
        });
    let messages: Vec<String> = decoded.message.into_iter().chain(details).collect();
    (!messages.is_empty()).then_some(messages)
}

/// Accept 304 only for cache revalidation.
fn classify(
    answer: GitHubRestResponse,
    accept_not_modified: bool,
) -> GitHubAnswer<GitHubRestResponse> {
    let status = answer.status;
    let headers = answer.headers.clone();
    let limited = is_rate_limited(&RateLimitInput {
        status,
        headers: &headers,
        graphql_errors: None,
        body: Some(&answer.body),
    });
    let outcome = if limited {
        GitHubAnswerOutcome::RateLimited
    } else if status == 401 {
        GitHubAnswerOutcome::Unauthorized
    } else if status == 404 {
        GitHubAnswerOutcome::NotFound
    } else if (200..300).contains(&status) || (status == 304 && accept_not_modified) {
        GitHubAnswerOutcome::Ok {
            value: answer,
            withheld: false,
        }
    } else {
        GitHubAnswerOutcome::Failed {
            messages: rest_error_messages(&answer.body),
        }
    };
    GitHubAnswer {
        status: Some(status),
        headers,
        outcome,
    }
}

/// `collectUint8StreamText`: the text, whether it was cut short, and whether it is not UTF-8.
/// Keeps draining after truncation.
pub(in crate::forge) async fn collect_uint8_stream_text(
    mut stream: BoxStream<'static, Result<Vec<u8>, String>>,
    max_bytes: usize,
) -> Result<(String, bool, bool), String> {
    let mut bytes: Vec<u8> = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if truncated {
            continue;
        }
        let remaining = max_bytes - bytes.len();
        truncated = remaining == 0 || chunk.len() > remaining;
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) => (text, truncated, false),
        Err(error) => (
            String::from_utf8_lossy(error.as_bytes()).into_owned(),
            truncated,
            true,
        ),
    })
}

/// The first 8 MB of an answer's text as `fetch` decodes it, and whether there was more. What is
/// over is left unread, since it may never end.
pub(in crate::forge) async fn read_limited_text(
    mut stream: BoxStream<'static, Result<Vec<u8>, String>>,
) -> Result<(String, bool), String> {
    let mut bytes: Vec<u8> = Vec::new();
    while bytes.len() <= DEFAULT_MAX_RESPONSE_BYTES
        && let Some(chunk) = stream.next().await
    {
        bytes.extend_from_slice(&chunk?);
    }
    let truncated = bytes.len() > DEFAULT_MAX_RESPONSE_BYTES;
    bytes.truncate(DEFAULT_MAX_RESPONSE_BYTES);
    let text = String::from_utf8_lossy(&bytes);
    // `TextDecoder` drops a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned();
    Ok((text, truncated))
}

pub struct GitHubRest {
    http_client: HttpClient,
    policy: Arc<GitHubRequestPolicy>,
}

impl GitHubRest {
    /// `make`.
    pub fn make(http_client: HttpClient, policy: Arc<GitHubRequestPolicy>) -> Self {
        Self {
            http_client,
            policy,
        }
    }

    /// `layer`: over the `GitHubRequestPolicy.layer` of these services.
    pub fn layer(
        http_client: HttpClient,
        credentials: Arc<GitHubCredentials>,
        app_sign_in: Arc<GitHubAppSignIn>,
        quota: Arc<GitHubQuota>,
        limits: Arc<SourceControlRateLimit>,
    ) -> Self {
        let policy = GitHubRequestPolicy::make(credentials, app_sign_in, quota, limits);
        Self::make(http_client, Arc::new(policy))
    }

    async fn send(
        &self,
        context: &GitHubRequestContext,
        request: HttpRequest,
        policy_request: GitHubRequest,
        max_response_bytes: usize,
        accept_not_modified: bool,
    ) -> Result<GitHubRestResponse, GitHubApiError> {
        let failed = |cause: String| {
            GitHubApiError::Request(GitHubApiRequestError {
                host: policy_request.host.clone(),
                operation: policy_request.operation.clone(),
                cause,
            })
        };
        let url = Url::parse(&request.url).map_err(|_| failed("Invalid URL".to_string()))?;
        // Query strings can expose SHAs or branches in traces.
        let span = tracing::info_span!(
            "GitHubRest.send",
            github.kind = "rest",
            http.request.method = request.method.as_str(),
            url.path = url.path(),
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
        self.policy
            .request(&span, context, &policy_request, |headers, _source| {
                let mut request = request.clone();
                request.headers.extend(headers);
                let response = (self.http_client)(request);
                let failed = &failed;
                async move {
                    let response = response.await.map_err(failed)?;
                    let (body, truncated, invalid_utf8) =
                        collect_uint8_stream_text(response.body, max_response_bytes)
                            .await
                            .map_err(failed)?;
                    let answer = GitHubRestResponse {
                        status: response.status,
                        headers: response.headers,
                        body,
                        truncated,
                        invalid_utf8,
                    };
                    Ok(classify(answer, accept_not_modified))
                }
            })
            .instrument(span.clone())
            .await
    }

    pub async fn rest(
        &self,
        context: &GitHubRequestContext,
        input: GitHubRestInput,
    ) -> Result<GitHubRestResponse, GitHubApiError> {
        let url = format!(
            "{}/{}",
            git_hub_api_urls(&input.host).rest,
            input.path.trim_start_matches('/')
        );
        let accept = input
            .accept
            .unwrap_or_else(|| "application/vnd.github+json".to_string());
        let mut headers = vec![("accept".to_string(), accept)];
        let accept_not_modified = input.if_none_match.is_some();
        if let Some(etag) = input.if_none_match {
            headers.push(("if-none-match".to_string(), etag));
        }
        let body = input.body.map(|body| {
            headers.push(("content-type".to_string(), "application/json".to_string()));
            body.to_string().into_bytes()
        });
        self.send(
            context,
            HttpRequest {
                method: input.method.unwrap_or(Method::GET),
                url,
                headers,
                body,
            },
            GitHubRequest {
                host: normalize_host(&input.host),
                operation: input.operation,
                // All current paths spend `core`; search would need a different resource.
                resource: "core".to_string(),
                allow_reserve: input.allow_reserve.unwrap_or(context.interactive),
                timeout: input.timeout,
            },
            input
                .max_response_bytes
                .unwrap_or(DEFAULT_MAX_RESPONSE_BYTES),
            accept_not_modified,
        )
        .await
    }

    /// `GitHubRequestPolicy.credential`.
    pub async fn credential(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        personal: bool,
    ) -> Result<GitHubHeldCredential, GitHubApiError> {
        self.policy.credential(context, host, personal).await
    }

    /// `GitHubRequestPolicy.appCredential`.
    pub async fn app_credential(
        &self,
        host: &str,
    ) -> Result<Option<GitHubHeldCredential>, server_git_hub_app_sign_in::GitHubAppSessionError>
    {
        self.policy.app_credential(host).await
    }
}

/// What `layerWithDependencies` needs from the server.
pub struct GitHubRestServices {
    /// The Node server, which alone refreshes the app sign-in.
    pub node: Arc<NodeCalls>,
    pub host: Arc<dyn SourceControlHost>,
    /// Built with `redirect::Policy::none()`; see `reqwest_http`.
    pub client: reqwest::Client,
    /// Every host's change request reads share the server's rate-limit pause.
    pub limits: Arc<SourceControlRateLimit>,
    pub feature_flags: FeatureFlags,
    pub environment: HashMap<String, String>,
    pub working_directory: String,
}

/// The services `layerWithDependencies` provides.
pub struct GitHubRestLayer {
    pub rest: Arc<GitHubRest>,
    pub policy: Arc<GitHubRequestPolicy>,
    pub credentials: Arc<GitHubCredentials>,
    pub app_sign_in: Arc<GitHubAppSignIn>,
    pub quota: Arc<GitHubQuota>,
    /// What REST sends through; GraphQL takes the same one.
    pub http_client: HttpClient,
    /// For `GitHubMediaFetch::make`: follows no redirect.
    pub media_http_client: HttpClient,
}

/// REST and the request policy, with the credential and quota reserve the policy reads through.
/// Built once, so every GitHub reader shares one view of each quota per host. The rate-limit pause
/// comes from the server, which every host's change request reads share.
pub async fn layer_with_dependencies(services: GitHubRestServices) -> GitHubRestLayer {
    layer_over(
        reqwest_http(services.client),
        services.node,
        services.host,
        services.limits,
        services.feature_flags,
        services.environment,
        services.working_directory,
    )
    .await
}

/// `layer_with_dependencies` over a client that follows no redirects, such as
/// `direct_http_client`.
pub async fn layer_over(
    direct: HttpClient,
    node: Arc<NodeCalls>,
    source_control_host: Arc<dyn SourceControlHost>,
    limits: Arc<SourceControlRateLimit>,
    feature_flags: FeatureFlags,
    environment: HashMap<String, String>,
    working_directory: String,
) -> GitHubRestLayer {
    let host = Arc::clone(&source_control_host);
    let run: ProcessRun = Arc::new(move |input| {
        let host = Arc::clone(&host);
        Box::pin(async move { host.run(input).await })
    });
    let http = server_git_hub_http_client::layer(
        fetch_http_client(Arc::clone(&direct)),
        direct,
        run,
        working_directory.clone(),
    )
    .await;
    let credentials = Arc::new(GitHubCredentials::layer(
        Arc::clone(&source_control_host),
        environment,
        working_directory,
    ));
    let app_sign_in = Arc::new(
        GitHubAppSignIn::make(Dependencies {
            settings: Arc::new(HostSettingsOf(source_control_host)),
            http_client: server_git_hub_app_sign_in::over_http(Arc::clone(&http.api)),
            client_id: feature_flags.0.github_app_client_id,
            now: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
            }),
            sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
        })
        .through_node(node, server_git_hub_app_sign_in::NODE_TIMEOUT),
    );
    let quota = Arc::new(server_git_hub_quota::layer());
    let policy = Arc::new(GitHubRequestPolicy::make(
        Arc::clone(&credentials),
        Arc::clone(&app_sign_in),
        Arc::clone(&quota),
        limits,
    ));
    GitHubRestLayer {
        rest: Arc::new(GitHubRest::make(Arc::clone(&http.api), Arc::clone(&policy))),
        http_client: http.api,
        media_http_client: http.media,
        policy,
        credentials,
        app_sign_in,
        quota,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tracing::field::{Field, Visit};
    use tracing::span;

    use super::*;
    use crate::forge::source_control_core::server_source_control_rate_limit;
    use crate::forge::source_control_github::server_git_hub_credentials::{
        GitHubCredentialSource, HostSettings, Redacted, environment_token,
    };
    use crate::forge::source_control_github::server_git_hub_request_policy::PinnedGitHubCredential;
    use crate::server_source_control_host::SourceControlProcessOutput;

    /// `Date.parse("2026-10-05T12:00:00.000Z")`.
    const NOW: i64 = 1_791_201_600_000;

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

    type Requests = Arc<Mutex<Vec<HttpRequest>>>;

    struct Harness {
        rest: GitHubRest,
        requests: Requests,
        /// Times gh was asked for a token: once, then once more per dropped token.
        gh_reads: Arc<AtomicUsize>,
    }

    fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
        request
            .headers
            .iter()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value.as_str())
    }

    fn response(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> HttpResponse {
        HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: futures::stream::iter([Ok(body.into())]).boxed(),
        }
    }

    fn json_response(status: u16, headers: &[(&str, &str)], body: Value) -> HttpResponse {
        response(status, headers, body.to_string())
    }

    fn recording(
        requests: &Requests,
        respond: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) -> HttpClient {
        let requests = Arc::clone(requests);
        Arc::new(move |request| {
            let answer = respond(&request);
            requests.lock().unwrap().push(request);
            Box::pin(async move { Ok(answer) })
        })
    }

    fn gh_output(stdout: &str) -> SourceControlProcessOutput {
        SourceControlProcessOutput {
            exit_code: json!(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: None,
            stderr_invalid_utf8: None,
        }
    }

    fn credentials(run: ProcessRun) -> GitHubCredentials {
        GitHubCredentials::make(Arc::new(NoSettings), run, HashMap::new(), "/".to_string())
    }

    fn harness(respond: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> Harness {
        let requests = Requests::default();
        let gh_reads = Arc::new(AtomicUsize::new(0));
        let reads = gh_reads.clone();
        let gh: ProcessRun = Arc::new(move |_| {
            let token = ["first", "second"][reads.fetch_add(1, Ordering::SeqCst)];
            Box::pin(async move { Ok(gh_output(token)) })
        });
        let app_signed_out = GitHubAppSignIn::make(Dependencies {
            settings: Arc::new(NoSettings),
            http_client: Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
            client_id: None,
            now: Arc::new(|| 0.0),
            sleep: Arc::new(|_| Box::pin(async {})),
        });
        let policy = GitHubRequestPolicy::make_with_clock(
            Arc::new(credentials(gh)),
            Arc::new(app_signed_out),
            Arc::new(server_git_hub_quota::layer()),
            Arc::new(server_source_control_rate_limit::make_with_clock(Box::new(
                || NOW,
            ))),
            Box::new(|| NOW),
        );
        Harness {
            rest: GitHubRest::make(recording(&requests, respond), Arc::new(policy)),
            requests,
            gh_reads,
        }
    }

    fn read(host: &str, operation: &str, path: &str) -> GitHubRestInput {
        GitHubRestInput {
            host: host.to_string(),
            operation: operation.to_string(),
            path: path.to_string(),
            ..GitHubRestInput::default()
        }
    }

    impl Harness {
        async fn rest(&self, input: GitHubRestInput) -> Result<GitHubRestResponse, GitHubApiError> {
            self.rest
                .rest(&GitHubRequestContext::default(), input)
                .await
        }

        fn sent(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
    }

    #[test]
    fn environment_token_follows_ghs_precedence_per_kind_of_host() {
        let env = |entries: &[(&str, &str)]| -> HashMap<String, String> {
            entries
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect()
        };
        let all = [
            ("GH_TOKEN", "gh"),
            ("GITHUB_TOKEN", "github"),
            ("GH_ENTERPRISE_TOKEN", "ghe"),
        ];
        let token = |host, entries: &[(&str, &str)]| environment_token(host, &env(entries));
        assert_eq!(token("github.com", &all).as_deref(), Some("gh"));
        assert_eq!(
            token("acme.ghe.com", &[("GITHUB_TOKEN", "github")]).as_deref(),
            Some("github")
        );
        assert_eq!(token("git.acme.internal", &all), None);
        let named = [all.as_slice(), &[("GH_HOST", "git.acme.internal")]].concat();
        assert_eq!(token("git.acme.internal", &named).as_deref(), Some("ghe"));
        assert_eq!(token("git.acme.internal", &[("GH_TOKEN", "gh")]), None);
    }

    /// A span's name and fields.
    type LoggedSpan = (&'static str, HashMap<String, String>);

    /// Every span opened.
    #[derive(Clone, Default)]
    struct Spans(Arc<Mutex<Vec<LoggedSpan>>>);

    struct Fields<'a>(&'a mut HashMap<String, String>);

    impl Visit for Fields<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0
                .insert(field.name().to_string(), format!("{value:?}"));
        }
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_string(), value.to_string());
        }
        fn record_f64(&mut self, field: &Field, value: f64) {
            self.0.insert(field.name().to_string(), value.to_string());
        }
    }

    impl tracing::Subscriber for Spans {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, attributes: &span::Attributes<'_>) -> span::Id {
            let mut fields = HashMap::new();
            attributes.record(&mut Fields(&mut fields));
            let mut log = self.0.lock().unwrap();
            log.push((attributes.metadata().name(), fields));
            span::Id::from_u64(log.len() as u64)
        }
        fn record(&self, id: &span::Id, values: &span::Record<'_>) {
            let mut log = self.0.lock().unwrap();
            let index = id.into_u64() as usize - 1;
            values.record(&mut Fields(&mut log[index].1));
        }
        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}
        fn event(&self, _event: &tracing::Event<'_>) {}
        fn enter(&self, _id: &span::Id) {}
        fn exit(&self, _id: &span::Id) {}
    }

    #[tokio::test]
    async fn traces_the_operation_path_and_quota_never_the_query_string_or_the_token() {
        let spans = Spans::default();
        // With a single dispatcher alive, tracing asks only the thread that reaches a span first,
        // so a test running beside this one would turn the span off for good.
        let _second = tracing::Dispatch::new(Spans::default());
        let _tracer = tracing::subscriber::set_default(spans.clone());
        let harness = harness(|_| {
            json_response(
                200,
                &[("x-ratelimit-remaining", "4800")],
                json!({ "ok": true }),
            )
        });
        harness
            .rest(read(
                "github.com",
                "listWorkflowRuns",
                "repos/acme/web/actions/runs?head_sha=abc123&branch=feat%2Fx",
            ))
            .await
            .unwrap();
        let log = spans.0.lock().unwrap();
        let (_, send) = log
            .iter()
            .find(|(name, _)| *name == "GitHubRest.send")
            .unwrap();
        for (name, value) in [
            ("github.operation", "listWorkflowRuns"),
            ("github.kind", "rest"),
            ("url.path", "/repos/acme/web/actions/runs"),
            ("http.response.status_code", "200"),
            ("github.ratelimit.remaining", "4800"),
        ] {
            assert_eq!(send.get(name).map(String::as_str), Some(value), "{name}");
        }
        for (_, fields) in log.iter() {
            assert!(!fields.contains_key("url.full"));
            for value in fields.values() {
                assert!(!value.contains("head_sha"));
                assert!(!value.contains("first"));
            }
        }
    }

    #[tokio::test]
    async fn lets_an_interactive_request_through_a_pause_a_background_read_recorded() {
        let reset = (NOW / 1000 + 600).to_string();
        let calls = AtomicUsize::new(0);
        let harness = harness(move |_| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                json_response(
                    403,
                    &[
                        ("x-ratelimit-remaining", "0"),
                        ("x-ratelimit-reset", &reset),
                    ],
                    json!({ "message": "API rate limit exceeded" }),
                )
            } else {
                json_response(200, &[], json!({ "ok": true }))
            }
        });
        let sweep = || read("github.com", "sweep", "repos/acme/web/pulls");
        harness.rest(sweep()).await.unwrap_err();
        let paused = harness.rest(sweep()).await.unwrap_err();
        assert_eq!(paused.tag(), "SourceControlRateLimitPausedError");
        let interactive = GitHubRequestContext {
            interactive: true,
            ..GitHubRequestContext::default()
        };
        let merge = GitHubRestInput {
            method: Some(Method::PUT),
            ..read("github.com", "merge", "repos/acme/web/pulls/7/merge")
        };
        let merged = harness.rest.rest(&interactive, merge).await.unwrap();
        assert_eq!(merged.status, 200);
        assert_eq!(harness.sent(), 2);
    }

    #[tokio::test]
    async fn maps_403_with_an_exhausted_quota_to_a_rate_limit_and_304_to_an_answer() {
        let calls = AtomicUsize::new(0);
        let harness = harness(move |_| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                response(304, &[], "")
            } else {
                json_response(
                    403,
                    &[("retry-after", "60")],
                    json!({ "message": "API rate limit exceeded" }),
                )
            }
        });
        let checks = || read("github.com", "checks", "repos/acme/web/pulls/7");
        let not_modified = harness
            .rest(GitHubRestInput {
                if_none_match: Some("\"abc\"".to_string()),
                ..checks()
            })
            .await
            .unwrap();
        assert_eq!(not_modified.status, 304);
        match harness.rest(checks()).await.unwrap_err() {
            GitHubApiError::RateLimit(error) => assert_eq!(error.retry_at, Some(NOW + 60_000)),
            other => assert_eq!(other.tag(), "GitHubApiRateLimitError"),
        }
    }

    #[tokio::test]
    async fn reads_a_proxys_403_with_retry_after_as_a_refusal_and_keeps_the_host_open() {
        let pages = [
            "<html><head><title>403 Forbidden</title></head><body>nginx</body></html>",
            "<html><body>Request blocked by proxy abuse detection; contact your administrator</body></html>",
        ];
        let calls = AtomicUsize::new(0);
        let harness = harness(move |_| {
            response(
                403,
                &[("content-type", "text/html"), ("retry-after", "5")],
                pages[calls.fetch_add(1, Ordering::SeqCst)],
            )
        });
        for _ in 0..2 {
            let refused = harness
                .rest(read(
                    "ghes.example.internal",
                    "checks",
                    "repos/acme/web/pulls/7",
                ))
                .await
                .unwrap_err();
            assert_eq!(refused.tag(), "GitHubApiResponseError");
            assert_eq!(refused.message(), "GitHub returned HTTP 403.");
        }
        assert_eq!(harness.sent(), 2);
    }

    #[tokio::test]
    async fn pauses_the_host_on_an_abuse_detection_403_that_never_says_rate_limit() {
        let harness = harness(|_| {
            json_response(
                403,
                &[("retry-after", "60"), ("x-ratelimit-remaining", "4878")],
                json!({
                    "message": "You have triggered an abuse detection mechanism. Please wait before retrying.",
                    "documentation_url": "https://docs.github.com/rest/overview/resources-in-the-rest-api#abuse-rate-limits",
                }),
            )
        });
        let checks = || read("github.com", "checks", "repos/acme/web/pulls/7");
        match harness.rest(checks()).await.unwrap_err() {
            GitHubApiError::RateLimit(error) => assert_eq!(error.retry_at, Some(NOW + 60_000)),
            other => assert_eq!(other.tag(), "GitHubApiRateLimitError"),
        }
        let paused = harness.rest(checks()).await.unwrap_err();
        assert_eq!(paused.tag(), "SourceControlRateLimitPausedError");
        assert_eq!(harness.sent(), 1);
    }

    #[tokio::test]
    async fn drops_a_refused_token_so_the_next_request_asks_the_source_again() {
        let harness = harness(|request| {
            if header(request, "authorization") == Some("Bearer first") {
                response(401, &[], "")
            } else {
                json_response(200, &[], json!({ "ok": true }))
            }
        });
        let user = || read("github.com", "user", "user");
        let refused = harness.rest(user()).await.unwrap_err();
        assert_eq!(refused.tag(), "GitHubApiAuthenticationError");
        assert_eq!(harness.gh_reads.load(Ordering::SeqCst), 1);
        assert_eq!(harness.rest(user()).await.unwrap().status, 200);
        assert_eq!(harness.gh_reads.load(Ordering::SeqCst), 2);
        let requests = harness.requests.lock().unwrap();
        let sent: Vec<_> = requests
            .iter()
            .map(|request| header(request, "authorization"))
            .collect();
        assert_eq!(sent, [Some("Bearer first"), Some("Bearer second")]);
    }

    #[tokio::test]
    async fn refuses_to_send_a_pinned_credential_to_another_host() {
        let harness = harness(|_| json_response(200, &[], json!({})));
        let pinned = GitHubRequestContext {
            pinned: Some(PinnedGitHubCredential {
                host: "github.com".to_string(),
                token: Redacted::make("pinned".to_string()),
                credential_fingerprint: "github.com:pinned".to_string(),
                source: None,
            }),
            ..GitHubRequestContext::default()
        };
        let error = harness
            .rest
            .rest(&pinned, read("git.acme.internal", "user", "user"))
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "GitHubApiAuthenticationError");
        assert_eq!(harness.sent(), 0);
    }

    #[tokio::test]
    async fn reports_a_gh_timeout_as_a_timeout_and_does_not_cache_it() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let credentials = credentials(Arc::new(move |_| {
            let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
            Box::pin(async move {
                if first {
                    Err(json!({ "_tag": "VcsProcessTimeoutError", "timeoutMs": 10_000 }))
                } else {
                    Ok(gh_output("token\n"))
                }
            })
        }));
        let first = credentials.get("github.com").await.unwrap_err();
        assert_eq!(first.tag(), "GitHubCliTimeoutError");
        assert!(!first.message().contains("gh auth status"));
        let second = credentials.get("github.com").await.unwrap();
        assert_eq!(second.source, GitHubCredentialSource::Gh);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn fails_with_not_signed_in_when_gh_prints_no_token() {
        let credentials = credentials(Arc::new(|_| Box::pin(async { Ok(gh_output("\n")) })));
        let error = credentials.get("git.acme.internal").await.unwrap_err();
        assert_eq!(error.tag(), "GitHubNotSignedInError");
    }

    #[tokio::test]
    async fn sends_the_method_url_headers_and_json_body() {
        let harness = harness(|_| json_response(201, &[], json!({})));
        let input = GitHubRestInput {
            method: Some(Method::POST),
            body: Some(json!({ "b": 1, "a": 2 })),
            ..read(
                "git.acme.test:8443",
                "comment",
                "//repos/acme/web/issues?x=1",
            )
        };
        harness.rest(input).await.unwrap();
        let requests = harness.requests.lock().unwrap();
        let request = &requests[0];
        assert_eq!(request.method, Method::POST);
        assert_eq!(
            request.url,
            "https://git.acme.test:8443/api/v3/repos/acme/web/issues?x=1"
        );
        assert_eq!(
            request.body.as_deref(),
            Some(br#"{"b":1,"a":2}"#.as_slice())
        );
        for (name, value) in [
            ("accept", "application/vnd.github+json"),
            ("content-type", "application/json"),
            ("user-agent", "t3code"),
            ("x-github-api-version", "2022-11-28"),
            ("authorization", "Bearer first"),
        ] {
            assert_eq!(header(request, name), Some(value));
        }
    }

    #[tokio::test]
    async fn reports_what_github_said_and_cuts_a_long_answer_short() {
        let refused = harness(|_| {
            json_response(
                422,
                &[],
                json!({
                    "message": "Validation Failed",
                    "errors": ["plain", { "message": "said" }, { "field": "head", "code": "invalid" }, {}],
                }),
            )
        });
        let error = refused
            .rest(read("github.com", "x", "x"))
            .await
            .unwrap_err();
        assert_eq!(
            error.message(),
            "GitHub returned an error: Validation Failed; plain; said; head invalid"
        );
        let long = harness(|_| response(200, &[], b"ab\xffcd".to_vec()));
        for (limit, body, truncated, invalid_utf8) in [
            (Some(2), "ab", true, false),
            (Some(5), "ab\u{fffd}cd", false, true),
            (None, "ab\u{fffd}cd", false, true),
        ] {
            let input = GitHubRestInput {
                max_response_bytes: limit,
                ..read("github.com", "raw", "raw")
            };
            let answer = long.rest(input).await.unwrap();
            assert_eq!(
                (answer.body.as_str(), answer.truncated, answer.invalid_utf8),
                (body, truncated, invalid_utf8)
            );
        }
    }

    /// Sends `method https://api.github.com/start` with a body unless it is a GET.
    async fn fetch(
        requests: &Requests,
        method: Method,
        respond: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) -> Result<HttpResponse, String> {
        let client = fetch_http_client(recording(requests, respond));
        client(HttpRequest {
            body: (method != Method::GET).then(|| b"{}".to_vec()),
            method,
            url: "https://api.github.com/start".to_string(),
            headers: vec![
                (
                    "authorization".to_string(),
                    "Bearer placeholder".to_string(),
                ),
                ("content-type".to_string(), "application/json".to_string()),
            ],
        })
        .await
    }

    #[tokio::test]
    async fn keeps_the_token_on_a_same_origin_redirect_and_drops_it_on_any_other() {
        for (location, url, token) in [
            (
                "user?per_page=1",
                "https://api.github.com/user?per_page=1",
                Some("Bearer placeholder"),
            ),
            (
                "https://redirect.acme.test:8443/user",
                "https://redirect.acme.test:8443/user",
                None,
            ),
            (
                "http://api.github.com/user",
                "http://api.github.com/user",
                None,
            ),
            (
                "//api.github.com:8443/user",
                "https://api.github.com:8443/user",
                None,
            ),
        ] {
            let requests = Requests::default();
            let answer = fetch(&requests, Method::GET, move |request| {
                if request.url.ends_with("/start") {
                    response(301, &[("location", location)], "")
                } else {
                    response(200, &[], "")
                }
            })
            .await
            .unwrap();
            assert_eq!(answer.status, 200);
            let requests = requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[1].url, url);
            assert_eq!(header(&requests[1], "authorization"), token);
        }
    }

    #[tokio::test]
    async fn a_token_dropped_on_one_hop_does_not_come_back_on_the_next() {
        let requests = Requests::default();
        fetch(&requests, Method::GET, |request| {
            match request.url.as_str() {
                "https://api.github.com/start" => {
                    response(302, &[("location", "https://redirect.acme.test/")], "")
                }
                "https://redirect.acme.test/" => {
                    response(302, &[("location", "https://api.github.com/user")], "")
                }
                _ => response(200, &[], ""),
            }
        })
        .await
        .unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(requests[2].url, "https://api.github.com/user");
        assert_eq!(header(&requests[2], "authorization"), None);
    }

    #[tokio::test]
    async fn a_redirected_post_becomes_a_get_unless_the_status_keeps_it() {
        for (status, method, has_body) in [
            (301, Method::GET, false),
            (302, Method::GET, false),
            (303, Method::GET, false),
            (307, Method::POST, true),
            (308, Method::POST, true),
        ] {
            let requests = Requests::default();
            fetch(&requests, Method::POST, move |request| {
                if request.url.ends_with("/start") {
                    response(status, &[("location", "/user")], "")
                } else {
                    response(200, &[], "")
                }
            })
            .await
            .unwrap();
            let requests = requests.lock().unwrap();
            assert_eq!(requests[1].method, method);
            assert_eq!(requests[1].body.is_some(), has_body);
            assert_eq!(header(&requests[1], "content-type").is_some(), has_body);
        }
    }

    #[tokio::test]
    async fn gives_up_on_a_loop_and_on_a_location_that_is_not_http() {
        let looped = Requests::default();
        let error = fetch(&looped, Method::GET, |_| {
            response(302, &[("location", "/start")], "")
        })
        .await
        .err();
        assert_eq!(error.as_deref(), Some("redirect count exceeded"));
        assert_eq!(looped.lock().unwrap().len(), MAX_REDIRECTS + 1);
        let error = fetch(&Requests::default(), Method::GET, |_| {
            response(302, &[("location", "file:///etc/passwd")], "")
        })
        .await
        .err();
        assert_eq!(
            error.as_deref(),
            Some("URL scheme must be a HTTP(S) scheme")
        );
        let error = fetch(&Requests::default(), Method::GET, |_| {
            response(302, &[("location", "https://user:pw@acme.test/")], "")
        })
        .await
        .err();
        assert_eq!(
            error.as_deref(),
            Some("cross origin not allowed for request mode \"cors\"")
        );
        let missing = fetch(&Requests::default(), Method::GET, |_| {
            response(302, &[], "")
        })
        .await
        .unwrap();
        assert_eq!(missing.status, 302);
    }

    #[tokio::test]
    async fn a_transport_failure_is_a_request_error() {
        let mut harness = harness(|_| response(200, &[], ""));
        harness.rest.http_client = Arc::new(|_| {
            Box::pin(async {
                Ok(HttpResponse {
                    status: 200,
                    headers: HashMap::new(),
                    body: futures::stream::iter([Err("connection reset".to_string())]).boxed(),
                })
            })
        });
        let error = harness
            .rest(read("github.com", "user", "user"))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            GitHubApiError::Request(GitHubApiRequestError {
                host: "github.com".to_string(),
                operation: "user".to_string(),
                cause: "connection reset".to_string(),
            })
        );
    }
}
