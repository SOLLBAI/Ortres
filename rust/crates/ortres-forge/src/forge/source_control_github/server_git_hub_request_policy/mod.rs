//! Port of `packages/source-control-github/src/server/GitHubRequestPolicy.ts`.
//!
//! The `Context.Reference`s the TS reads from the fiber are passed in as `GitHubRequestContext`.
#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokio::sync::Semaphore;
use tracing::Span;

use super::server_git_hub_app_sign_in::{GitHubAppSessionError, GitHubAppSignIn};
use super::server_git_hub_credentials::{
    GitHubCredentialSource, GitHubCredentialUnavailableError, GitHubCredentials, Redacted,
};
use super::server_git_hub_quota::{GitHubQuota, header_number};
use crate::forge::source_control_core::server_source_control_rate_limit::{
    RateLimitKey, RateLimitLease, SourceControlRateLimit, SourceControlRateLimitPausedError,
    retry_at_from_header,
};
use crate::server_pull_request_utils::normalize_host;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// GitHub's secondary limits penalize concurrent bursts.
const CONCURRENCY: usize = 8;
const REQUEST_HEADERS: [(&str, &str); 2] = [
    ("x-github-api-version", "2022-11-28"),
    ("user-agent", "t3code"),
];

/// Pin requests to this host's credential across account switches. Keep it out of RPCs/cache keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedGitHubCredential {
    pub host: String,
    pub token: Redacted,
    pub credential_fingerprint: String,
    pub source: Option<GitHubCredentialSource>,
}

/// The references a request reads: `PinnedGitHubCredential`,
/// `SourceControlRateLimit.CredentialScope` and `SourceControlRateLimit.Interactive`.
#[derive(Debug, Clone, Default)]
pub struct GitHubRequestContext {
    pub pinned: Option<PinnedGitHubCredential>,
    pub credential_scope: String,
    pub interactive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubApiRequestError {
    pub host: String,
    pub operation: String,
    /// Never carries a URL, header or response body.
    pub cause: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubApiAuthenticationError {
    pub host: String,
    pub operation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubApiRateLimitError {
    pub host: String,
    pub operation: String,
    pub retry_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubApiNotFoundError {
    pub host: String,
    pub operation: String,
    pub github_errors: Option<Vec<String>>,
    /// The source of the credential the refused request carried, when known.
    pub credential: Option<GitHubCredentialSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubApiResponseError {
    pub host: String,
    pub operation: String,
    pub status: u16,
    pub github_errors: Option<Vec<String>>,
    pub github_error_types: Option<Vec<Option<String>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GitHubApiError {
    CredentialUnavailable(GitHubCredentialUnavailableError),
    AppSession(GitHubAppSessionError),
    Request(GitHubApiRequestError),
    Authentication(GitHubApiAuthenticationError),
    RateLimit(GitHubApiRateLimitError),
    NotFound(GitHubApiNotFoundError),
    Response(GitHubApiResponseError),
    RateLimitPaused(SourceControlRateLimitPausedError),
}

impl GitHubApiError {
    /// `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::CredentialUnavailable(error) => error.tag(),
            Self::AppSession(_) => "GitHubAppSessionError",
            Self::Request(_) => "GitHubApiRequestError",
            Self::Authentication(_) => "GitHubApiAuthenticationError",
            Self::RateLimit(_) => "GitHubApiRateLimitError",
            Self::NotFound(_) => "GitHubApiNotFoundError",
            Self::Response(_) => "GitHubApiResponseError",
            Self::RateLimitPaused(error) => error.tag(),
        }
    }

    pub fn message(&self) -> String {
        let said = |errors: &Option<Vec<String>>| {
            errors
                .as_ref()
                .filter(|errors| !errors.is_empty())
                .map(|errors| errors.join("; "))
        };
        match self {
            Self::CredentialUnavailable(error) => error.message(),
            Self::AppSession(error) => error.message(),
            Self::Request(error) => format!("Could not reach GitHub at {}.", error.host),
            Self::Authentication(GitHubApiAuthenticationError { host, .. }) => format!(
                "GitHub refused the credential for {host}. Run `gh auth login --hostname {host}` and retry."
            ),
            Self::RateLimit(_) => "GitHub API rate limit exceeded.".to_string(),
            Self::NotFound(error) => {
                let missing = "GitHub could not find the requested resource, or the credential cannot see it.";
                match said(&error.github_errors) {
                    Some(errors) => format!("{missing} GitHub said: {errors}"),
                    None => missing.to_string(),
                }
            }
            Self::Response(error) => match said(&error.github_errors) {
                Some(errors) => format!("GitHub returned an error: {errors}"),
                None => format!("GitHub returned HTTP {}.", error.status),
            },
            Self::RateLimitPaused(error) => error.message(),
        }
    }
}

impl std::fmt::Display for GitHubApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for GitHubApiError {}

impl From<GitHubCredentialUnavailableError> for GitHubApiError {
    fn from(error: GitHubCredentialUnavailableError) -> Self {
        Self::CredentialUnavailable(error)
    }
}

impl From<GitHubAppSessionError> for GitHubApiError {
    fn from(error: GitHubAppSessionError) -> Self {
        Self::AppSession(error)
    }
}

impl From<SourceControlRateLimitPausedError> for GitHubApiError {
    fn from(error: SourceControlRateLimitPausedError) -> Self {
        Self::RateLimitPaused(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubApiUrls {
    pub rest: String,
    pub graphql: String,
}

pub fn git_hub_api_urls(host: &str) -> GitHubApiUrls {
    let normalized = normalize_host(host);
    if normalized == "github.com" {
        return GitHubApiUrls {
            rest: "https://api.github.com".to_string(),
            graphql: "https://api.github.com/graphql".to_string(),
        };
    }
    if normalized.ends_with(".ghe.com") {
        return GitHubApiUrls {
            rest: format!("https://api.{normalized}"),
            graphql: format!("https://api.{normalized}/graphql"),
        };
    }
    GitHubApiUrls {
        rest: format!("https://{normalized}/api/v3"),
        graphql: format!("https://{normalized}/api/graphql"),
    }
}

/// `rateLimitAttributes`: annotates `span` instead of returning the attributes.
fn rate_limit_attributes(span: &Span, headers: &HashMap<String, String>) {
    for (header, name) in [
        ("x-ratelimit-limit", "github.ratelimit.limit"),
        ("x-ratelimit-remaining", "github.ratelimit.remaining"),
        ("x-ratelimit-used", "github.ratelimit.used"),
        ("x-ratelimit-reset", "github.ratelimit.reset"),
    ] {
        let value = header_number(headers, header);
        if value.is_finite() {
            span.record(name, value);
        }
    }
    if let Some(resource) = headers.get("x-ratelimit-resource") {
        span.record("github.ratelimit.resource", resource.as_str());
    }
}

const GITHUB_SECONDARY_INITIAL_COOLDOWN: Duration = Duration::from_secs(60);

/// A 403 whose quota is not spent is GitHub's secondary limit, not the hourly quota.
fn is_secondary_limit(status: Option<u16>, headers: &HashMap<String, String>) -> bool {
    status == Some(403) && headers.get("x-ratelimit-remaining").map(String::as_str) != Some("0")
}

fn retry_at_from<A>(answer: &GitHubAnswer<A>, now: i64) -> Option<i64> {
    let headers = &answer.headers;
    let from_retry_after =
        retry_at_from_header(headers.get("retry-after").map(String::as_str), now);
    if from_retry_after.is_some() {
        return from_retry_after;
    }
    // The reset belongs to the primary quota; it says nothing about a secondary limit.
    if is_secondary_limit(answer.status, headers) {
        return None;
    }
    let reset = header_number(headers, "x-ratelimit-reset") * 1_000.0;
    (reset.is_finite() && reset > now as f64).then_some(reset as i64)
}

/// The argument of `is_rate_limited`.
pub struct RateLimitInput<'a> {
    pub status: u16,
    pub headers: &'a HashMap<String, String>,
    /// The `errors` of a GraphQL answer.
    pub graphql_errors: Option<&'a [Value]>,
    pub body: Option<&'a str>,
}

/// HTTP 200 GraphQL rate limits use RATE_LIMITED or untyped errors with quota headers. A 403 is a
/// limit only when its quota, body or GraphQL errors name one (older hosts say "abuse detection
/// mechanism"): a proxy in front of GitHub Enterprise can refuse with `Retry-After` alone.
pub fn is_rate_limited(input: &RateLimitInput<'_>) -> bool {
    let exhausted = input
        .headers
        .get("x-ratelimit-remaining")
        .is_some_and(|remaining| remaining == "0");
    let message = |error: &Value| {
        error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    input.status == 429
        || input.graphql_errors.is_some_and(|errors| {
            exhausted
                || errors.iter().any(|error| {
                    error.get("type").and_then(Value::as_str) == Some("RATE_LIMITED")
                        || message(error).is_some_and(|message| {
                            let message = message.to_ascii_lowercase();
                            message.contains("rate limit exceeded")
                                || message.contains("rate limit already exceeded")
                        })
                })
        })
        || (input.status == 403
            && (exhausted
                || names_limit(input.body)
                || input
                    .graphql_errors
                    .unwrap_or_default()
                    .iter()
                    .any(|error| names_limit(message(error).as_deref()))))
}

fn names_limit(text: Option<&str>) -> bool {
    text.is_some_and(|text| {
        let text = text.to_ascii_lowercase();
        text.contains("rate limit") || text.contains("abuse detection mechanism")
    })
}

/// The tagged half of `GitHubAnswer`.
#[derive(Debug, Clone, PartialEq)]
pub enum GitHubAnswerOutcome<A> {
    Ok {
        value: A,
        /// GitHub left part of the answer out as not found or forbidden for this credential.
        withheld: bool,
    },
    RateLimited,
    Unauthorized,
    NotFound,
    Failed {
        messages: Option<Vec<String>>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubAnswer<A> {
    pub status: Option<u16>,
    /// Keyed by lowercase name.
    pub headers: HashMap<String, String>,
    pub outcome: GitHubAnswerOutcome<A>,
}

#[derive(Debug, Clone)]
pub struct GitHubRequest {
    pub host: String,
    pub operation: String,
    /// The quota the request spends: `core` for REST, `graphql` for GraphQL.
    pub resource: String,
    pub allow_reserve: bool,
    /// Covers sending and reading the answer. Defaults to 30 seconds.
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubHeldCredential {
    pub source: Option<GitHubCredentialSource>,
    pub token: Redacted,
    pub fingerprint: String,
}

struct ChosenCredential {
    held: GitHubHeldCredential,
    from_app: bool,
}

/// The app reaches only repositories where it is installed. A not-found or "not accessible by
/// integration" answer to its token is worth one more try with the user's own credential.
fn refused_to_app<A>(answer: &GitHubAnswer<A>) -> bool {
    match &answer.outcome {
        GitHubAnswerOutcome::NotFound => true,
        GitHubAnswerOutcome::Ok { withheld, .. } => *withheld,
        GitHubAnswerOutcome::Failed { messages } => {
            answer.status == Some(403)
                && messages.iter().flatten().any(|message| {
                    message
                        .to_ascii_lowercase()
                        .contains("not accessible by integration")
                })
        }
        GitHubAnswerOutcome::RateLimited | GitHubAnswerOutcome::Unauthorized => false,
    }
}

/// `Retry` hands an app-refused request to the user's credential.
enum Attempt<A> {
    Done(A),
    Retry(ChosenCredential),
}

/// REST/GraphQL share credentials, slots, quota reserves and host-wide pauses.
pub struct GitHubRequestPolicy {
    credentials: Arc<GitHubCredentials>,
    app_sign_in: Arc<GitHubAppSignIn>,
    quota: Arc<GitHubQuota>,
    limits: Arc<SourceControlRateLimit>,
    slots: Semaphore,
    /// `Clock.currentTimeMillis`.
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl GitHubRequestPolicy {
    /// `make`.
    pub fn make(
        credentials: Arc<GitHubCredentials>,
        app_sign_in: Arc<GitHubAppSignIn>,
        quota: Arc<GitHubQuota>,
        limits: Arc<SourceControlRateLimit>,
    ) -> Self {
        let now = Box::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as i64)
        });
        Self::make_with_clock(credentials, app_sign_in, quota, limits, now)
    }

    /// `make` under another clock.
    pub fn make_with_clock(
        credentials: Arc<GitHubCredentials>,
        app_sign_in: Arc<GitHubAppSignIn>,
        quota: Arc<GitHubQuota>,
        limits: Arc<SourceControlRateLimit>,
        now: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self {
            credentials,
            app_sign_in,
            quota,
            limits,
            slots: Semaphore::new(CONCURRENCY),
            now,
        }
    }

    async fn personal_credential(
        &self,
        host: &str,
    ) -> Result<ChosenCredential, GitHubCredentialUnavailableError> {
        let held = self.credentials.get(host).await?;
        Ok(ChosenCredential {
            held: GitHubHeldCredential {
                source: Some(held.source),
                token: held.token,
                fingerprint: held.fingerprint,
            },
            from_app: false,
        })
    }

    /// The app sign-in's own credential, whatever else outranks it; none when not signed in.
    pub async fn app_credential(
        &self,
        host: &str,
    ) -> Result<Option<GitHubHeldCredential>, GitHubAppSessionError> {
        let host = normalize_host(host);
        let token = self.app_sign_in.token(&host).await?;
        Ok(token.map(|token| GitHubHeldCredential {
            source: Some(GitHubCredentialSource::App),
            fingerprint: self.credentials.fingerprint(&host, &token),
            token: Redacted::make(token),
        }))
    }

    async fn choose(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        personal: bool,
    ) -> Result<ChosenCredential, GitHubApiError> {
        if let Some(pinned) = &context.pinned {
            if pinned.host != host {
                return Err(GitHubApiError::Authentication(
                    GitHubApiAuthenticationError {
                        host: host.to_string(),
                        operation: "credential".to_string(),
                    },
                ));
            }
            return Ok(ChosenCredential {
                held: GitHubHeldCredential {
                    source: pinned.source,
                    token: pinned.token.clone(),
                    fingerprint: pinned.credential_fingerprint.clone(),
                },
                from_app: false,
            });
        }
        if let Some(saved) = self.credentials.saved(host).await? {
            return Ok(ChosenCredential {
                held: GitHubHeldCredential {
                    source: Some(saved.source),
                    token: saved.token,
                    fingerprint: saved.fingerprint,
                },
                from_app: false,
            });
        }
        if personal {
            return Ok(self.personal_credential(host).await?);
        }
        match self.app_credential(host).await {
            // An app session that cannot refresh right now steps aside for the user's own credential.
            Err(failure) => self
                .personal_credential(host)
                .await
                .map_err(|_| GitHubApiError::AppSession(failure)),
            Ok(None) => Ok(self.personal_credential(host).await?),
            Ok(Some(held)) => Ok(ChosenCredential {
                held,
                from_app: true,
            }),
        }
    }

    /// The credential requests to `host` use: a token saved in Settings, else the app sign-in,
    /// else `GH_TOKEN` or `gh`. `personal` skips the app, for repositories it cannot reach.
    pub async fn credential(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        personal: bool,
    ) -> Result<GitHubHeldCredential, GitHubApiError> {
        self.choose(context, &normalize_host(host), personal)
            .await
            .map(|chosen| chosen.held)
    }

    /// `send` receives auth/version headers and the source of the credential they carry; its
    /// failures pass through unchanged. `span` is the caller's transport span, which owns the
    /// request and quota metadata.
    pub async fn request<A, E, F, Sending>(
        &self,
        span: &Span,
        context: &GitHubRequestContext,
        input: &GitHubRequest,
        send: F,
    ) -> Result<A, E>
    where
        E: From<GitHubApiError>,
        F: Fn(Vec<(String, String)>, Option<GitHubCredentialSource>) -> Sending,
        Sending: Future<Output = Result<GitHubAnswer<A>, E>>,
    {
        let host = normalize_host(&input.host);
        span.record("github.host", host.as_str());
        span.record("github.operation", input.operation.as_str());
        // Only an app credential is handed on, so this runs at most twice.
        let mut held = self.choose(context, &host, false).await?;
        loop {
            match self
                .attempt(span, context, input, &host, held, &send)
                .await?
            {
                Attempt::Done(value) => return Ok(value),
                Attempt::Retry(personal) => held = personal,
            }
        }
    }

    /// One send under `chosen`.
    async fn attempt<A, E, F, Sending>(
        &self,
        span: &Span,
        context: &GitHubRequestContext,
        input: &GitHubRequest,
        host: &str,
        chosen: ChosenCredential,
        send: &F,
    ) -> Result<Attempt<A>, E>
    where
        E: From<GitHubApiError>,
        F: Fn(Vec<(String, String)>, Option<GitHubCredentialSource>) -> Sending,
        Sending: Future<Output = Result<GitHubAnswer<A>, E>>,
    {
        // The rate-limit scope follows the credential, so a pause on one account never blocks another.
        let scope = if context.credential_scope.is_empty() {
            chosen.held.fingerprint.as_str()
        } else {
            context.credential_scope.as_str()
        };
        // The semaphore is never closed.
        let _permit = self.slots.acquire().await.ok();
        // A refusal pauses the whole host, whichever quota it spent: the key PullRequestService
        // records its own backoff under.
        let key = RateLimitKey {
            provider: "github".to_string(),
            host: host.to_string(),
        };
        let lease = self
            .quota
            .admit(host, &input.resource, input.allow_reserve, scope)
            .and_then(|()| self.limits.check(&key, input.allow_reserve, scope))
            .map_err(|paused| {
                span.record("github.paused", true);
                span.record("github.retry_at", paused.retry_at);
                GitHubApiError::from(paused)
            })?;
        let lease = RateLimitLease {
            provider: key.provider,
            host: key.host,
            lease,
        };
        let mut headers: Vec<(String, String)> = REQUEST_HEADERS
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        headers.push((
            "authorization".to_string(),
            format!("Bearer {}", chosen.held.token.value()),
        ));
        // One deadline covers the headers and the body: a host that answers headers and then
        // stalls must not hold a shared slot.
        let answer = tokio::time::timeout(
            input.timeout.unwrap_or(DEFAULT_TIMEOUT),
            send(headers, chosen.held.source),
        )
        .await
        .map_err(|_| {
            GitHubApiError::Request(GitHubApiRequestError {
                host: host.to_string(),
                operation: input.operation.clone(),
                cause: "TimeoutError".to_string(),
            })
        })??;
        if chosen.from_app
            && refused_to_app(&answer)
            && let Ok(personal) = self.personal_credential(host).await
        {
            self.quota.observe(host, &answer.headers, scope);
            self.limits.record_success(&lease, scope);
            span.record("github.app_refused", true);
            return Ok(Attempt::Retry(personal));
        }
        let value = self
            .settle(span, input, &lease, answer, &chosen.held, scope)
            .await?;
        Ok(Attempt::Done(value))
    }

    /// Settlement annotates the request span with status and rate-limit attributes.
    async fn settle<A>(
        &self,
        span: &Span,
        input: &GitHubRequest,
        lease: &RateLimitLease,
        answer: GitHubAnswer<A>,
        held: &GitHubHeldCredential,
        scope: &str,
    ) -> Result<A, GitHubApiError> {
        let host = lease.host.clone();
        let operation = input.operation.clone();
        self.quota.observe(&host, &answer.headers, scope);
        if let Some(status) = answer.status {
            span.record("http.response.status_code", status);
        }
        rate_limit_attributes(span, &answer.headers);
        match answer.outcome {
            GitHubAnswerOutcome::Ok { value, .. } => {
                self.limits.record_success(lease, scope);
                Ok(value)
            }
            GitHubAnswerOutcome::RateLimited => {
                let retry_at = retry_at_from(&answer, (self.now)());
                let initial_cooldown = is_secondary_limit(answer.status, &answer.headers)
                    .then_some(GITHUB_SECONDARY_INITIAL_COOLDOWN);
                let retry_at = self.limits.record_rate_limit_with_cooldown(
                    lease,
                    retry_at,
                    initial_cooldown,
                    scope,
                );
                span.record("github.rate_limited", true);
                if let Some(retry_at) = retry_at {
                    span.record("github.retry_at", retry_at);
                }
                Err(GitHubApiError::RateLimit(GitHubApiRateLimitError {
                    host,
                    operation,
                    retry_at,
                }))
            }
            GitHubAnswerOutcome::Unauthorized => {
                // The source may hold a newer token than the one that was refused.
                self.app_sign_in.invalidate(&host, held.token.value()).await;
                self.credentials.invalidate(&host).await;
                Err(GitHubApiError::Authentication(
                    GitHubApiAuthenticationError { host, operation },
                ))
            }
            GitHubAnswerOutcome::NotFound => {
                Err(GitHubApiError::NotFound(GitHubApiNotFoundError {
                    host,
                    operation,
                    github_errors: None,
                    credential: held.source,
                }))
            }
            GitHubAnswerOutcome::Failed { messages } => {
                Err(GitHubApiError::Response(GitHubApiResponseError {
                    host,
                    operation,
                    status: answer.status.unwrap_or(200),
                    github_errors: messages,
                    github_error_types: None,
                }))
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_core::server_source_control_rate_limit;
    use crate::forge::source_control_github::server_git_hub_app_sign_in::Dependencies;
    use crate::forge::source_control_github::server_git_hub_credentials::{
        BoxFuture, HostSettings,
    };
    use crate::forge::source_control_github::server_git_hub_quota;

    const NOW: i64 = 1_000_000;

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

    /// Signed in through `GH_TOKEN`, without the app.
    fn policy() -> GitHubRequestPolicy {
        GitHubRequestPolicy::make_with_clock(
            Arc::new(GitHubCredentials::make(
                Arc::new(NoSettings),
                Arc::new(|_| Box::pin(async { Err(json!({})) })),
                HashMap::from([("GH_TOKEN".to_string(), "env-token".to_string())]),
                "/".to_string(),
            )),
            Arc::new(GitHubAppSignIn::make(Dependencies {
                settings: Arc::new(NoSettings),
                http_client: Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
                client_id: None,
                now: Arc::new(|| 0.0),
                sleep: Arc::new(|_| Box::pin(async {})),
            })),
            Arc::new(server_git_hub_quota::make()),
            Arc::new(server_source_control_rate_limit::make_with_clock(Box::new(
                || NOW,
            ))),
            Box::new(|| NOW),
        )
    }

    fn input() -> GitHubRequest {
        GitHubRequest {
            host: " GitHub.com ".to_string(),
            operation: "test".to_string(),
            resource: "core".to_string(),
            allow_reserve: false,
            timeout: None,
        }
    }

    fn headers(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn answer(
        status: u16,
        entries: &[(&str, &str)],
        outcome: GitHubAnswerOutcome<u32>,
    ) -> GitHubAnswer<u32> {
        GitHubAnswer {
            status: Some(status),
            headers: headers(entries),
            outcome,
        }
    }

    async fn ask(
        policy: &GitHubRequestPolicy,
        context: &GitHubRequestContext,
        input: &GitHubRequest,
        answer: GitHubAnswer<u32>,
    ) -> Result<u32, GitHubApiError> {
        policy
            .request(&Span::none(), context, input, |_, _| {
                let answer = answer.clone();
                async move { Ok(answer) }
            })
            .await
    }

    #[test]
    fn builds_the_api_roots_per_kind_of_host() {
        for (host, rest, graphql) in [
            (
                " GitHub.com",
                "https://api.github.com",
                "https://api.github.com/graphql",
            ),
            (
                "acme.ghe.com",
                "https://api.acme.ghe.com",
                "https://api.acme.ghe.com/graphql",
            ),
            (
                "git.acme.test:8443",
                "https://git.acme.test:8443/api/v3",
                "https://git.acme.test:8443/api/graphql",
            ),
        ] {
            let urls = git_hub_api_urls(host);
            assert_eq!((urls.rest.as_str(), urls.graphql.as_str()), (rest, graphql));
        }
    }

    #[test]
    fn tells_rate_limits_from_other_refusals() {
        let limited = |status, entries: &[(&str, &str)], errors: Option<Value>, body| {
            is_rate_limited(&RateLimitInput {
                status,
                headers: &headers(entries),
                graphql_errors: errors.as_ref().and_then(Value::as_array).map(Vec::as_slice),
                body,
            })
        };
        let exhausted = [("x-ratelimit-remaining", "0")];
        assert!(limited(429, &[], None, None));
        assert!(limited(200, &exhausted, Some(json!([{}])), None));
        assert!(!limited(200, &exhausted, None, None));
        assert!(limited(
            200,
            &[],
            Some(json!([{ "type": "RATE_LIMITED" }])),
            None
        ));
        assert!(limited(
            200,
            &[],
            Some(json!([{ "message": "API Rate Limit already exceeded" }])),
            None
        ));
        assert!(!limited(
            200,
            &[],
            Some(json!([{ "message": "rate limit" }])),
            None
        ));
        assert!(limited(403, &exhausted, None, None));
        assert!(limited(403, &[], None, Some("Secondary Rate Limit")));
        assert!(limited(
            403,
            &[],
            None,
            Some("an abuse detection mechanism")
        ));
        assert!(limited(
            403,
            &[],
            Some(json!([{ "message": "rate limit" }])),
            None
        ));
        assert!(!limited(403, &[("retry-after", "5")], None, Some("nginx")));
    }

    #[test]
    fn retries_after_the_header_then_the_quota_reset() {
        let answer = |entries: &[(&str, &str)]| GitHubAnswer::<u32> {
            status: Some(403),
            headers: headers(entries),
            outcome: GitHubAnswerOutcome::RateLimited,
        };
        let reset = ("x-ratelimit-reset", "2000");
        let exhausted = ("x-ratelimit-remaining", "0");
        assert_eq!(
            retry_at_from(&answer(&[("retry-after", "60"), reset, exhausted]), NOW),
            Some(NOW + 60_000)
        );
        assert_eq!(
            retry_at_from(&answer(&[reset, exhausted]), NOW),
            Some(2_000_000)
        );
        assert_eq!(
            retry_at_from(&answer(&[("x-ratelimit-reset", "1"), exhausted]), NOW),
            None
        );
        assert_eq!(retry_at_from(&answer(&[]), NOW), None);
        assert_eq!(
            retry_at_from(&answer(&[reset, ("x-ratelimit-remaining", "4900")]), NOW),
            None
        );
    }

    #[tokio::test]
    async fn a_secondary_limit_with_quota_left_pauses_briefly_while_primary_waits_for_reset() {
        let context = GitHubRequestContext::default();
        let ok = || {
            answer(
                200,
                &[],
                GitHubAnswerOutcome::Ok {
                    value: 1,
                    withheld: false,
                },
            )
        };
        let secondary = policy();
        let limited = answer(
            403,
            &[
                ("x-ratelimit-remaining", "4900"),
                ("x-ratelimit-reset", "2000"),
            ],
            GitHubAnswerOutcome::RateLimited,
        );
        assert_eq!(
            ask(&secondary, &context, &input(), limited).await,
            Err(GitHubApiError::RateLimit(GitHubApiRateLimitError {
                host: "github.com".to_string(),
                operation: "test".to_string(),
                retry_at: Some(NOW + 60_000),
            }))
        );
        let paused = ask(&secondary, &context, &input(), ok()).await.unwrap_err();
        assert!(matches!(
            paused,
            GitHubApiError::RateLimitPaused(error) if error.retry_at == NOW + 60_000
        ));

        let primary = policy();
        let exhausted = answer(
            403,
            &[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", "2000"),
            ],
            GitHubAnswerOutcome::RateLimited,
        );
        assert_eq!(
            ask(&primary, &context, &input(), exhausted).await,
            Err(GitHubApiError::RateLimit(GitHubApiRateLimitError {
                host: "github.com".to_string(),
                operation: "test".to_string(),
                retry_at: Some(2_000_000),
            }))
        );
        let paused = ask(&primary, &context, &input(), ok()).await.unwrap_err();
        assert!(matches!(
            paused,
            GitHubApiError::RateLimitPaused(error) if error.retry_at == 2_000_000
        ));
    }

    #[test]
    fn hands_on_only_what_the_app_was_refused() {
        let failed = |status, message: &str| {
            refused_to_app(&answer(
                status,
                &[],
                GitHubAnswerOutcome::Failed {
                    messages: Some(vec![message.to_string()]),
                },
            ))
        };
        assert!(failed(403, "Resource not accessible by integration"));
        assert!(!failed(422, "Resource not accessible by integration"));
        assert!(!failed(403, "Forbidden"));
        assert!(refused_to_app(&answer(
            404,
            &[],
            GitHubAnswerOutcome::NotFound
        )));
        for (withheld, expected) in [(true, true), (false, false)] {
            let ok = GitHubAnswerOutcome::Ok { value: 1, withheld };
            assert_eq!(refused_to_app(&answer(200, &[], ok)), expected);
        }
        assert!(!refused_to_app(&answer(
            401,
            &[],
            GitHubAnswerOutcome::Unauthorized
        )));
        assert!(!refused_to_app(&answer(
            429,
            &[],
            GitHubAnswerOutcome::RateLimited
        )));
    }

    #[tokio::test]
    async fn sends_the_credential_and_version_headers() {
        let sent = Mutex::new(Vec::new());
        let value = policy()
            .request(
                &Span::none(),
                &GitHubRequestContext::default(),
                &input(),
                |headers, source| {
                    sent.lock().unwrap().push((headers, source));
                    async {
                        Ok::<_, GitHubApiError>(answer(
                            200,
                            &[],
                            GitHubAnswerOutcome::Ok {
                                value: 7,
                                withheld: false,
                            },
                        ))
                    }
                },
            )
            .await;
        assert_eq!(value, Ok(7));
        let pair = |name: &str, value: &str| (name.to_string(), value.to_string());
        assert_eq!(
            *sent.lock().unwrap(),
            [(
                vec![
                    pair("x-github-api-version", "2022-11-28"),
                    pair("user-agent", "t3code"),
                    pair("authorization", "Bearer env-token"),
                ],
                Some(GitHubCredentialSource::Env)
            )]
        );
    }

    #[tokio::test]
    async fn maps_each_refusal_to_its_error() {
        let policy = policy();
        let context = GitHubRequestContext::default();
        let missing = ask(
            &policy,
            &context,
            &input(),
            answer(404, &[], GitHubAnswerOutcome::NotFound),
        )
        .await
        .unwrap_err();
        assert_eq!(
            missing,
            GitHubApiError::NotFound(GitHubApiNotFoundError {
                host: "github.com".to_string(),
                operation: "test".to_string(),
                github_errors: None,
                credential: Some(GitHubCredentialSource::Env),
            })
        );
        assert_eq!(
            missing.message(),
            "GitHub could not find the requested resource, or the credential cannot see it."
        );
        let failed = |messages| GitHubAnswerOutcome::Failed { messages };
        let refused = ask(
            &policy,
            &context,
            &input(),
            answer(422, &[], failed(Some(vec!["a".into(), "b".into()]))),
        )
        .await
        .unwrap_err();
        assert_eq!(refused.message(), "GitHub returned an error: a; b");
        let silent = ask(&policy, &context, &input(), answer(500, &[], failed(None)))
            .await
            .unwrap_err();
        assert_eq!(silent.message(), "GitHub returned HTTP 500.");
        let unauthorized = ask(
            &policy,
            &context,
            &input(),
            answer(401, &[], GitHubAnswerOutcome::Unauthorized),
        )
        .await
        .unwrap_err();
        assert_eq!(
            unauthorized.message(),
            "GitHub refused the credential for github.com. Run `gh auth login --hostname github.com` and retry."
        );
    }

    #[tokio::test]
    async fn a_pause_follows_the_scope_it_was_recorded_under() {
        let policy = policy();
        let context = GitHubRequestContext::default();
        let limited = answer(
            429,
            &[("retry-after", "60")],
            GitHubAnswerOutcome::RateLimited,
        );
        let ok = || {
            answer(
                200,
                &[],
                GitHubAnswerOutcome::Ok {
                    value: 1,
                    withheld: false,
                },
            )
        };
        assert_eq!(
            ask(&policy, &context, &input(), limited).await,
            Err(GitHubApiError::RateLimit(GitHubApiRateLimitError {
                host: "github.com".to_string(),
                operation: "test".to_string(),
                retry_at: Some(NOW + 60_000),
            }))
        );
        let paused = ask(&policy, &context, &input(), ok()).await.unwrap_err();
        assert_eq!(paused.tag(), "SourceControlRateLimitPausedError");
        let other = GitHubRequestContext {
            credential_scope: "other".to_string(),
            ..GitHubRequestContext::default()
        };
        assert_eq!(ask(&policy, &other, &input(), ok()).await, Ok(1));
        let reserve = GitHubRequest {
            allow_reserve: true,
            ..input()
        };
        assert_eq!(ask(&policy, &context, &reserve, ok()).await, Ok(1));
    }

    #[tokio::test]
    async fn keeps_the_quota_reserve_for_interactive_requests() {
        let policy = policy();
        let context = GitHubRequestContext::default();
        let low = [
            ("x-ratelimit-resource", "core"),
            ("x-ratelimit-limit", "5000"),
            ("x-ratelimit-remaining", "10"),
            ("x-ratelimit-reset", "4090312800"),
        ];
        let ok = || {
            answer(
                200,
                &low,
                GitHubAnswerOutcome::Ok {
                    value: 1,
                    withheld: false,
                },
            )
        };
        assert_eq!(ask(&policy, &context, &input(), ok()).await, Ok(1));
        let paused = ask(&policy, &context, &input(), ok()).await.unwrap_err();
        assert_eq!(paused.tag(), "SourceControlRateLimitPausedError");
        let reserve = GitHubRequest {
            allow_reserve: true,
            ..input()
        };
        assert_eq!(ask(&policy, &context, &reserve, ok()).await, Ok(1));
    }

    #[tokio::test]
    async fn a_stalled_answer_fails_at_the_deadline() {
        let input = GitHubRequest {
            timeout: Some(Duration::from_millis(1)),
            ..input()
        };
        let error = policy()
            .request(
                &Span::none(),
                &GitHubRequestContext::default(),
                &input,
                |_, _| std::future::pending::<Result<GitHubAnswer<u32>, GitHubApiError>>(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "GitHubApiRequestError");
        assert_eq!(error.message(), "Could not reach GitHub at github.com.");
    }

    #[tokio::test]
    async fn a_pinned_credential_stays_on_its_host_and_out_of_debug_output() {
        let policy = policy();
        let context = GitHubRequestContext {
            pinned: Some(PinnedGitHubCredential {
                host: "github.com".to_string(),
                token: Redacted::make("pinned-token".to_string()),
                credential_fingerprint: "github.com:pinned".to_string(),
                source: None,
            }),
            ..GitHubRequestContext::default()
        };
        let held = policy
            .credential(&context, "GitHub.com", false)
            .await
            .unwrap();
        assert_eq!(held.token.value(), "pinned-token");
        assert_eq!(held.source, None);
        assert!(!format!("{context:?} {held:?}").contains("pinned-token"));
        let error = policy
            .credential(&context, "git.acme.internal", false)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            GitHubApiError::Authentication(GitHubApiAuthenticationError {
                host: "git.acme.internal".to_string(),
                operation: "credential".to_string(),
            })
        );
    }

    #[tokio::test]
    async fn has_no_app_credential_when_signed_out() {
        assert_eq!(policy().app_credential("github.com").await, Ok(None));
    }
}
