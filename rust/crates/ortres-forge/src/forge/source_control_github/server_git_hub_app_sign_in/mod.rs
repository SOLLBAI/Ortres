//! Port of `packages/source-control-github/src/server/GitHubAppSignIn.ts`.
//!
//! `layer` is `GitHubAppSignIn::make`. HTTP, clock and sleep are passed in.
//! `through_node` leaves the refresh, and every write of a session, to the Node server, as ortresd
//! must.
#![allow(dead_code)]

use super::server_git_hub_rest::{self, HttpRequest};
use crate::node_calls::{NodeCallError, NodeCalls};
use futures::TryStreamExt;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use super::server_git_hub_credentials::{BoxFuture, HostSettings, read_settings};

/// The public client ID of the Ortres for GitHub app, which the device flow needs (no secret).
/// Unset turns the app sign-in off: no app tokens, no sign-in, nothing for clients to show.
pub const CLIENT_ID_VARIABLE: &str = "ORTRES_GITHUB_APP_CLIENT_ID";

const KIND: &str = "github";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// How long Node gets for one token, which may mean a refresh and a save.
pub const NODE_TIMEOUT: Duration = Duration::from_secs(35);
/// Refresh ahead of expiry so a token never lapses between the check and a long request.
const REFRESH_MARGIN_MS: f64 = 5.0 * 60.0 * 1_000.0;
/// `GitHubClient.APP_SIGN_IN`.
const APP_NAME: &str = "Ortres for GitHub";
const APP_HOSTS: [&str; 1] = ["github.com"];

fn whole_as_integer<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) if value.fract() == 0.0 && value.abs() < 9.0e15 => {
            serializer.serialize_i64(*value as i64)
        }
        other => other.serialize(serializer),
    }
}

/// Milliseconds as Node prints them, without a fraction.
fn whole_number<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    whole_as_integer(&Some(*value), serializer)
}

/// `Schema.optional`: the key may be absent but not `null`.
pub(super) fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// No `Debug`: it holds tokens. The `deserialize_with` makes each nullable key required.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubAppSession {
    pub access_token: String,
    /// Null when the app hands out tokens that do not expire.
    #[serde(
        deserialize_with = "Option::deserialize",
        serialize_with = "whole_as_integer"
    )]
    pub access_token_expires_at: Option<f64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub refresh_token: Option<String>,
    #[serde(
        deserialize_with = "Option::deserialize",
        serialize_with = "whole_as_integer"
    )]
    pub refresh_token_expires_at: Option<f64>,
}

/// `GitHubAppSessionJson` decoding.
pub fn decode_session(text: &str) -> Option<GitHubAppSession> {
    serde_json::from_str(text).ok()
}

/// `GitHubAppSessionJson` encoding.
pub fn encode_session(session: &GitHubAppSession) -> String {
    json!(session).to_string()
}

/// GitHub answers both token grants with HTTP 200 and puts refusals in `error`.
#[derive(Clone, Deserialize)]
pub struct TokenResponse {
    #[serde(default, deserialize_with = "present")]
    pub access_token: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub expires_in: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    pub refresh_token: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub refresh_token_expires_in: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    pub interval: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    pub error: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub error_description: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct DeviceCodeResponse {
    #[serde(default, deserialize_with = "present")]
    pub device_code: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub user_code: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub verification_uri: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub expires_in: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    pub interval: Option<f64>,
    #[serde(default, deserialize_with = "present")]
    pub error: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub error_description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubAppSessionError {
    pub host: String,
    /// Never carries a response body.
    pub cause: String,
}

impl GitHubAppSessionError {
    pub fn message(&self) -> String {
        format!(
            "Could not refresh the {APP_NAME} sign-in for {}. Check the server's connection to GitHub, or sign in again in Settings → Source control & issues.",
            self.host
        )
    }
}

/// `SourceControlSignInFailure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceControlSignInFailure {
    Unsupported,
    NotStarted,
    Cancelled,
    Denied,
    Expired,
    Failed,
}

impl SourceControlSignInFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::NotStarted => "not-started",
            Self::Cancelled => "cancelled",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Failed => "failed",
        }
    }
}

/// `SourceControlSignInError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceControlSignInError {
    pub provider: &'static str,
    pub host: String,
    pub reason: SourceControlSignInFailure,
    pub detail: String,
    pub cause: Option<String>,
}

/// `SourceControlSignInPrompt`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceControlSignInPrompt {
    pub user_code: String,
    pub verification_uri: String,
    #[serde(serialize_with = "whole_number")]
    pub expires_at: f64,
}

/// A form POST with `accept: application/json` and `user-agent: t3code`.
pub struct FormRequest {
    pub url: String,
    pub form: Vec<(&'static str, String)>,
}

/// Sends the form and answers with the status and body.
pub type HttpClient =
    Arc<dyn Fn(FormRequest) -> BoxFuture<'static, Result<(u16, Vec<u8>), String>> + Send + Sync>;

/// The form POST over the `HttpClient` REST and GraphQL send through, so that gh's Unix socket
/// carries the sign-in too.
pub fn over_http(client: server_git_hub_rest::HttpClient) -> HttpClient {
    Arc::new(move |request| {
        let client = Arc::clone(&client);
        Box::pin(async move {
            let mut encoded = reqwest::Url::parse(&request.url).map_err(|_| "Invalid URL")?;
            encoded
                .query_pairs_mut()
                .clear()
                .extend_pairs(&request.form);
            let body = encoded.query().unwrap_or_default().as_bytes().to_vec();
            let response = client(HttpRequest {
                method: reqwest::Method::POST,
                url: request.url,
                headers: [
                    ("accept", "application/json"),
                    ("user-agent", "t3code"),
                    ("content-type", "application/x-www-form-urlencoded"),
                ]
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .to_vec(),
                body: Some(body),
            })
            .await?;
            let status = response.status;
            let chunks: Vec<Vec<u8>> = response.body.try_collect().await?;
            Ok((status, chunks.concat()))
        })
    })
}

pub struct Dependencies {
    pub settings: Arc<dyn HostSettings>,
    pub http_client: HttpClient,
    /// `FeatureFlags.githubAppClientId`.
    pub client_id: Option<String>,
    /// `Clock.currentTimeMillis`.
    pub now: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub sleep: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
}

type Outcome = Result<(), SourceControlSignInError>;
type Deferred = Arc<watch::Sender<Option<Outcome>>>;

/// Completes `deferred` unless it already is.
fn complete(deferred: &Deferred, outcome: Outcome) {
    deferred.send_if_modified(|current| {
        let open = current.is_none();
        if open {
            *current = Some(outcome);
        }
        open
    });
}

struct PendingSignIn {
    deferred: Deferred,
    fiber: AbortHandle,
}

fn sign_in_error(
    host: &str,
    reason: SourceControlSignInFailure,
    detail: impl Into<String>,
) -> SourceControlSignInError {
    SourceControlSignInError {
        provider: KIND,
        host: host.to_string(),
        reason,
        detail: detail.into(),
        cause: None,
    }
}

fn failed_because(host: &str, detail: &str, cause: String) -> SourceControlSignInError {
    SourceControlSignInError {
        cause: Some(cause),
        ..sign_in_error(host, SourceControlSignInFailure::Failed, detail)
    }
}

fn normalized(host: &str) -> String {
    js_trim(host).to_lowercase()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn session_from(now: f64, access_token: String, response: &TokenResponse) -> GitHubAppSession {
    GitHubAppSession {
        access_token,
        access_token_expires_at: response.expires_in.map(|seconds| now + seconds * 1_000.0),
        refresh_token: response.refresh_token.clone(),
        refresh_token_expires_at: response
            .refresh_token_expires_in
            .map(|seconds| now + seconds * 1_000.0),
    }
}

fn is_fresh(session: &GitHubAppSession, now: f64) -> bool {
    session
        .access_token_expires_at
        .is_none_or(|expires_at| now < expires_at - REFRESH_MARGIN_MS)
}

fn usable_token(session: &GitHubAppSession, refused: bool, now: f64) -> Option<String> {
    (!refused
        && session
            .access_token_expires_at
            .is_none_or(|expires_at| now < expires_at))
    .then(|| session.access_token.clone())
}

type Token = Result<Option<String>, GitHubAppSessionError>;
type Flight = Arc<tokio::sync::OnceCell<Token>>;

struct ThroughNode {
    calls: Arc<NodeCalls>,
    timeout: Duration,
    /// Requests in the air by host and refused token, which later callers join.
    flights: Mutex<HashMap<(String, Option<String>), Flight>>,
}

impl ThroughNode {
    async fn token(&self, host: &str, rejected: Option<String>) -> Token {
        let key = (host.to_string(), rejected);
        let flight = Arc::clone(lock(&self.flights).entry(key.clone()).or_default());
        let token = flight
            .get_or_init(|| self.ask(host, key.1.as_deref()))
            .await
            .clone();
        let mut flights = lock(&self.flights);
        if flights
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &flight))
        {
            flights.remove(&key);
        }
        token
    }

    /// A failure is never "not signed in". Its cause quotes nothing Node sent.
    async fn ask(&self, host: &str, rejected: Option<&str>) -> Token {
        let failed = |cause: &str| GitHubAppSessionError {
            host: host.to_string(),
            cause: cause.to_string(),
        };
        let mut payload = json!({ "host": host });
        if let Some(rejected) = rejected {
            payload["rejected"] = json!(rejected);
        }
        let answer = self
            .calls
            .call("githubAppToken", payload, self.timeout)
            .await
            .map_err(|error| {
                failed(match error {
                    NodeCallError::NotConnected => "the Node server is not connected",
                    NodeCallError::Busy => "the Node server is busy",
                    NodeCallError::Disconnected => "the Node server disconnected",
                    NodeCallError::TimedOut => "the Node server did not answer in time",
                    NodeCallError::Failed(_) => "the Node server could not read the sign-in",
                })
            })?;
        match answer.get("token") {
            Some(Value::Null) => Ok(None),
            Some(Value::String(token)) if !token.is_empty() => Ok(Some(token.clone())),
            _ => Err(failed("the Node server's answer did not decode")),
        }
    }
}

/// Saves a session through the Node server, which owns the settings file.
struct NodeWriter {
    calls: Arc<NodeCalls>,
    timeout: Duration,
    /// One save at a time, so that a sign-out cannot overtake a sign-in still being written.
    order: Arc<tokio::sync::Mutex<()>>,
}

impl NodeWriter {
    /// `session` is `None` to sign out. The failure quotes nothing that was sent or answered.
    async fn save(&self, host: &str, session: Option<String>) -> Result<(), Value> {
        let turn = Arc::clone(&self.order).lock_owned().await;
        let (calls, timeout) = (Arc::clone(&self.calls), self.timeout);
        let payload = json!({ "host": host, "session": session });
        // A task of its own: a cancelled poll must not give up its turn with the write in the air.
        let call = tokio::spawn(async move {
            let _turn = turn;
            calls.call("githubAppSaveSignIn", payload, timeout).await
        });
        match call.await {
            Ok(Ok(_)) => Ok(()),
            _ => Err(
                json!({ "name": "Error", "message": "The Node server could not save the sign-in." }),
            ),
        }
    }
}

struct Make {
    node: OnceLock<NodeWriter>,
    dependencies: Dependencies,
    client_id: String,
    refresh_lock: tokio::sync::Mutex<()>,
    refused: Mutex<HashSet<String>>,
    pending: Mutex<HashMap<String, PendingSignIn>>,
}

impl Make {
    fn is_app_host(&self, host: &str) -> bool {
        !self.client_id.is_empty() && APP_HOSTS.contains(&normalized(host).as_str())
    }

    async fn read_sign_ins(&self) -> HashMap<String, String> {
        self.dependencies
            .settings
            .get()
            .await
            .map(|settings| read_settings(&settings).sign_ins)
            .unwrap_or_default()
    }

    async fn read_session(&self, host: &str) -> Option<GitHubAppSession> {
        decode_session(self.read_sign_ins().await.get(host)?)
    }

    async fn write_session(
        &self,
        host: &str,
        session: Option<&GitHubAppSession>,
    ) -> Result<(), Value> {
        if let Some(node) = self.node.get() {
            return node.save(host, session.map(encode_session)).await;
        }
        let mut sign_ins = self.read_sign_ins().await;
        match session {
            None => sign_ins.remove(host),
            Some(session) => sign_ins.insert(host.to_string(), encode_session(session)),
        };
        self.dependencies
            .settings
            .update(json!({ "sourceControlHosts": { KIND: { "signIns": sign_ins } } }))
            .await
            .map(|_| ())
    }

    /// Writes `next` only while the stored session is still the one a refresh started from, so a
    /// sign-out or a newer sign-in during the request is not undone.
    async fn replace_session(
        &self,
        host: &str,
        from: &GitHubAppSession,
        next: Option<&GitHubAppSession>,
    ) -> Result<bool, Value> {
        match self.read_session(host).await {
            Some(current) if current.access_token == from.access_token => {
                self.write_session(host, next).await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn post_form<T: serde::de::DeserializeOwned>(
        &self,
        host: &str,
        path: &str,
        form: Vec<(&'static str, String)>,
    ) -> Result<T, String> {
        let request = (self.dependencies.http_client)(FormRequest {
            url: format!("https://{host}{path}"),
            form,
        });
        let (status, body) = tokio::time::timeout(REQUEST_TIMEOUT, request)
            .await
            .map_err(|_| "the request timed out".to_string())??;
        if !(200..300).contains(&status) {
            return Err(format!("GitHub answered with status {status}"));
        }
        // serde's own message can quote a value, which here may be a token.
        serde_json::from_slice(&body).map_err(|_| "GitHub's answer did not decode".to_string())
    }

    async fn refresh(
        &self,
        host: &str,
        session: GitHubAppSession,
    ) -> Result<Option<String>, GitHubAppSessionError> {
        let now = (self.dependencies.now)();
        let refresh_token = session.refresh_token.clone().filter(|_| {
            session
                .refresh_token_expires_at
                .is_none_or(|expires_at| expires_at > now)
        });
        let Some(refresh_token) = refresh_token else {
            // A failed write leaves the dead session, which reads the same way next time.
            let _ = self.replace_session(host, &session, None).await;
            return Ok(None);
        };
        let response: TokenResponse = self
            .post_form(
                host,
                "/login/oauth/access_token",
                vec![
                    ("client_id", self.client_id.clone()),
                    ("grant_type", "refresh_token".to_string()),
                    ("refresh_token", refresh_token),
                ],
            )
            .await
            .map_err(|cause| GitHubAppSessionError {
                host: host.to_string(),
                cause,
            })?;
        if let Some(error @ ("bad_refresh_token" | "incorrect_client_credentials")) =
            response.error.as_deref()
        {
            // Final: the user revoked the app, the session lapsed, or this server's client cannot refresh it.
            tracing::warn!(
                host,
                error,
                "GitHub refused the app sign-in refresh; signing out."
            );
            let _ = self.replace_session(host, &session, None).await;
            return Ok(None);
        }
        let Some(access_token) = response.access_token.clone() else {
            let reason = response.error.as_deref().unwrap_or("no token");
            return Err(GitHubAppSessionError {
                host: host.to_string(),
                cause: format!("GitHub did not refresh the sign-in ({reason})."),
            });
        };
        let next = session_from(now, access_token, &response);
        // GitHub has retired the old pair, so an unsaved new one is still the only usable token.
        let mut saved = self.replace_session(host, &session, Some(&next)).await;
        for _ in 0..2 {
            if saved.is_ok() {
                break;
            }
            (self.dependencies.sleep)(Duration::from_millis(250)).await;
            saved = self.replace_session(host, &session, Some(&next)).await;
        }
        let saved = saved.unwrap_or_else(|cause| {
            tracing::error!(
                host,
                %cause,
                "Could not save the refreshed app sign-in; using it unsaved."
            );
            true
        });
        if saved {
            return Ok(Some(next.access_token));
        }
        // Signed out or signed in again meanwhile: serve whatever is stored now.
        Ok(self
            .read_session(host)
            .await
            .map(|current| current.access_token))
    }

    async fn poll(
        &self,
        host: &str,
        device_code: String,
        expires_at: f64,
        initial_interval: f64,
    ) -> Outcome {
        let mut interval = initial_interval;
        let expired = || {
            sign_in_error(
                host,
                SourceControlSignInFailure::Expired,
                "The sign-in code expired. Start again.",
            )
        };
        loop {
            (self.dependencies.sleep)(
                Duration::try_from_secs_f64(interval.max(0.0)).unwrap_or(Duration::MAX),
            )
            .await;
            if (self.dependencies.now)() >= expires_at {
                return Err(expired());
            }
            let answer = self
                .post_form::<TokenResponse>(
                    host,
                    "/login/oauth/access_token",
                    vec![
                        ("client_id", self.client_id.clone()),
                        ("device_code", device_code.clone()),
                        (
                            "grant_type",
                            "urn:ietf:params:oauth:grant-type:device_code".to_string(),
                        ),
                    ],
                )
                .await;
            // A dropped poll is retried on the next tick; the code stays valid until it expires.
            let Ok(response) = answer else {
                continue;
            };
            if let Some(access_token) = response.access_token.clone() {
                let session = session_from((self.dependencies.now)(), access_token, &response);
                return self
                    .write_session(host, Some(&session))
                    .await
                    .map_err(|cause| {
                        failed_because(
                            host,
                            "The server could not save the sign-in.",
                            cause.to_string(),
                        )
                    });
            }
            match response.error.as_deref() {
                Some("authorization_pending") => {}
                Some("slow_down") => interval = response.interval.unwrap_or(interval + 5.0),
                Some("expired_token") => return Err(expired()),
                Some("access_denied") => {
                    return Err(sign_in_error(
                        host,
                        SourceControlSignInFailure::Denied,
                        "The sign-in was cancelled on GitHub.",
                    ));
                }
                error => {
                    let detail = response.error_description.clone().unwrap_or_else(|| {
                        format!(
                            "GitHub refused the sign-in ({}).",
                            error.unwrap_or("no reason given")
                        )
                    });
                    return Err(sign_in_error(
                        host,
                        SourceControlSignInFailure::Failed,
                        detail,
                    ));
                }
            }
        }
    }
}

pub struct GitHubAppSignIn {
    make: Arc<Make>,
    node: Option<ThroughNode>,
}

impl Drop for GitHubAppSignIn {
    /// The polls live no longer than the service (`Effect.scope`).
    fn drop(&mut self) {
        for current in lock(&self.make.pending).values() {
            complete(
                &current.deferred,
                Err(sign_in_error(
                    "",
                    SourceControlSignInFailure::Cancelled,
                    "The sign-in was cancelled.",
                )),
            );
            current.fiber.abort();
        }
    }
}

impl GitHubAppSignIn {
    /// `make`.
    pub fn make(dependencies: Dependencies) -> Self {
        let client_id = dependencies.client_id.clone().unwrap_or_default();
        Self {
            make: Arc::new(Make {
                node: OnceLock::new(),
                dependencies,
                client_id,
                refresh_lock: tokio::sync::Mutex::new(()),
                refused: Mutex::default(),
                pending: Mutex::default(),
            }),
            node: None,
        }
    }

    /// Leaves every refresh and every write of a session to the Node server: a refresh
    /// retires the old refresh token, so a second process doing it would sign the user out.
    pub fn through_node(mut self, calls: Arc<NodeCalls>, timeout: Duration) -> Self {
        // Set once, here, before anything can write.
        let _ = self.make.node.set(NodeWriter {
            calls: Arc::clone(&calls),
            timeout,
            order: Arc::default(),
        });
        self.node = Some(ThroughNode {
            calls,
            timeout,
            flights: Mutex::default(),
        });
        self
    }

    /// `token` where Node refreshes: the saved token while it is good, else Node's answer.
    async fn token_through(&self, node: &ThroughNode, host: &str) -> Token {
        let make = &self.make;
        let saved = match make.dependencies.settings.get().await {
            // Node reads the same file, so it can still say.
            Err(_) => return node.token(host, None).await,
            Ok(settings) => read_settings(&settings).sign_ins.remove(host),
        };
        let Some(session) = saved.as_deref().and_then(decode_session) else {
            return Ok(None);
        };
        let now = (make.dependencies.now)();
        let refused = lock(&make.refused).contains(&session.access_token);
        if is_fresh(&session, now) && !refused {
            return Ok(Some(session.access_token));
        }
        let usable = usable_token(&session, refused, now);
        let rejected = refused.then_some(session.access_token);
        match node.token(host, rejected).await {
            Err(error) => usable.map(Some).ok_or(error),
            answer => answer,
        }
    }

    /// Whether the server is configured with the app's client ID.
    pub fn enabled(&self) -> bool {
        !self.make.client_id.is_empty()
    }

    /// Changes whenever the saved sign-in for `host` does, including by Node's hand. A hash,
    /// since the value holds tokens.
    pub async fn saved_sign_in_fingerprint(&self, raw_host: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.make
            .read_sign_ins()
            .await
            .get(&normalized(raw_host))
            .hash(&mut hasher);
        hasher.finish()
    }

    /// The signed-in access token for `host`, refreshed when due; none when not signed in.
    pub async fn token(&self, raw_host: &str) -> Result<Option<String>, GitHubAppSessionError> {
        let make = &self.make;
        let host = normalized(raw_host);
        if !make.is_app_host(&host) {
            return Ok(None);
        }
        if let Some(node) = &self.node {
            return self.token_through(node, &host).await;
        }
        let Some(session) = make.read_session(&host).await else {
            return Ok(None);
        };
        if is_fresh(&session, (make.dependencies.now)())
            && !lock(&make.refused).contains(&session.access_token)
        {
            return Ok(Some(session.access_token));
        }
        let _permit = make.refresh_lock.lock().await;
        // Another request may have refreshed while this one queued.
        let Some(current) = make.read_session(&host).await else {
            return Ok(None);
        };
        let refused = lock(&make.refused).contains(&current.access_token);
        let now = (make.dependencies.now)();
        if is_fresh(&current, now) && !refused {
            return Ok(Some(current.access_token));
        }
        let usable = usable_token(&current, refused, now);
        // A refresh ahead of expiry that fails leaves the still-valid token in use.
        match make.refresh(&host, current).await {
            Err(error) => usable.map(Some).ok_or(error),
            refreshed => refreshed,
        }
    }

    /// Refreshes on the next `token` when `rejected` is the token GitHub just refused.
    pub async fn invalidate(&self, raw_host: &str, rejected: &str) {
        let session = self.make.read_session(&normalized(raw_host)).await;
        // A refused fallback token says nothing about the app session.
        if session.is_some_and(|session| session.access_token == rejected) {
            lock(&self.make.refused).insert(rejected.to_string());
        }
    }

    /// Saves an encoded session that another process got, or drops it for `None`.
    pub async fn save(&self, raw_host: &str, encoded: Option<&str>) -> Outcome {
        let refused =
            |detail: &str| sign_in_error(raw_host, SourceControlSignInFailure::Failed, detail);
        let session = match encoded {
            None => None,
            // Never the value: it holds tokens.
            Some(encoded) => Some(
                decode_session(encoded)
                    .ok_or_else(|| refused("The app sign-in session did not decode."))?,
            ),
        };
        let host = normalized(raw_host);
        let written = self.make.write_session(&host, session.as_ref()).await;
        written.map_err(|_| refused("The server could not save the sign-in."))?;
        if session.is_some() {
            lock(&self.make.refused).clear();
        }
        Ok(())
    }

    pub async fn start(
        &self,
        raw_host: &str,
    ) -> Result<SourceControlSignInPrompt, SourceControlSignInError> {
        let make = &self.make;
        let host = normalized(raw_host);
        let unsupported =
            |detail: String| sign_in_error(&host, SourceControlSignInFailure::Unsupported, detail);
        if !self.enabled() {
            return Err(unsupported(format!(
                "This server is not set up to sign in with {APP_NAME}."
            )));
        }
        if !make.is_app_host(&host) {
            return Err(unsupported(format!(
                "{APP_NAME} only signs in to {}. Use a token or the GitHub CLI for {host}.",
                APP_HOSTS.join(", ")
            )));
        }
        let code: DeviceCodeResponse = make
            .post_form(
                &host,
                "/login/device/code",
                vec![("client_id", make.client_id.clone())],
            )
            .await
            .map_err(|cause| {
                failed_because(
                    &host,
                    "The server could not reach GitHub to start the sign-in.",
                    cause,
                )
            })?;
        let (Some(device_code), Some(user_code), Some(verification_uri), Some(expires_in)) = (
            code.device_code,
            code.user_code,
            code.verification_uri,
            code.expires_in,
        ) else {
            let detail = code.error_description.unwrap_or_else(|| {
                format!(
                    "GitHub would not start the sign-in ({}).",
                    code.error.as_deref().unwrap_or("no reason given")
                )
            });
            return Err(sign_in_error(
                &host,
                SourceControlSignInFailure::Failed,
                detail,
            ));
        };
        let expires_at = (make.dependencies.now)() + expires_in * 1_000.0;
        let deferred: Deferred = Arc::new(watch::channel(None).0);
        let interval = code.interval.unwrap_or(5.0);
        let fiber = tokio::spawn({
            let make = make.clone();
            let host = host.clone();
            let deferred = deferred.clone();
            async move {
                let outcome = make.poll(&host, device_code, expires_at, interval).await;
                if outcome.is_ok() {
                    lock(&make.refused).clear();
                }
                complete(&deferred, outcome);
            }
        })
        .abort_handle();
        let previous = lock(&make.pending).insert(host.clone(), PendingSignIn { deferred, fiber });
        if let Some(previous) = previous {
            complete(
                &previous.deferred,
                Err(sign_in_error(
                    &host,
                    SourceControlSignInFailure::Failed,
                    "A newer sign-in replaced this one.",
                )),
            );
            previous.fiber.abort();
        }
        Ok(SourceControlSignInPrompt {
            user_code,
            verification_uri,
            expires_at,
        })
    }

    /// Resolves once the sign-in `start` began has saved a session.
    pub async fn wait(&self, raw_host: &str) -> Outcome {
        let host = normalized(raw_host);
        let not_started = || {
            sign_in_error(
                &host,
                SourceControlSignInFailure::NotStarted,
                "No sign-in is in progress. Start again.",
            )
        };
        let mut receiver = lock(&self.make.pending)
            .get(&host)
            .map(|current| current.deferred.subscribe())
            .ok_or_else(not_started)?;
        let outcome = receiver
            .wait_for(Option::is_some)
            .await
            .map_err(|_| not_started())?
            .clone();
        outcome.unwrap_or_else(|| Err(not_started()))
    }

    pub async fn cancel(&self, raw_host: &str) {
        let host = normalized(raw_host);
        if let Some(current) = lock(&self.make.pending).get(&host) {
            complete(
                &current.deferred,
                Err(sign_in_error(
                    &host,
                    SourceControlSignInFailure::Cancelled,
                    "The sign-in was cancelled.",
                )),
            );
            current.fiber.abort();
        }
    }

    /// Drops the saved session for `host`; the saved token in Settings is separate and stays.
    /// Signed out locally only: revoking the app on GitHub itself is the user's call there.
    pub async fn sign_out(&self, raw_host: &str) -> Outcome {
        let host = normalized(raw_host);
        self.cancel(&host).await;
        self.make.write_session(&host, None).await.map_err(|cause| {
            failed_because(
                &host,
                "The server could not drop the saved sign-in.",
                cause.to_string(),
            )
        })
    }
}

/// The TS cases that go through `GitHubRest` and `GitHubAppAccess`.
#[cfg(test)]
mod request_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {

    use super::*;
    use crate::node_calls::ChunkStream;
    use futures::{FutureExt, StreamExt};
    use ortres_protocol::Exit;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) const HOUR: f64 = 3_600_000.0;

    pub(super) struct FakeSettings {
        pub(super) value: Mutex<Value>,
        pub(super) writes_fail: bool,
    }

    impl HostSettings for FakeSettings {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            let value = lock(&self.value).clone();
            Box::pin(async move { Ok(value) })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
        fn update(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            if self.writes_fail {
                return Box::pin(async { Err(json!({ "_tag": "ServerSettingsError" })) });
            }
            // The only patch sent replaces the sign-ins.
            lock(&self.value)["sourceControlHosts"]["github"]["signIns"] =
                patch["sourceControlHosts"]["github"]["signIns"].clone();
            self.get()
        }
    }

    #[derive(Default)]
    struct Options {
        sign_ins: Option<String>,
        token: Option<&'static str>,
        writes_fail: bool,
        /// Keeps the poll asleep, so nothing is sent after the device code.
        never_wakes: bool,
        /// Signs out in the settings while a request is open.
        signs_out_during_request: bool,
    }

    type Sent = Arc<Mutex<Vec<(String, HashMap<&'static str, String>)>>>;

    struct Harness {
        sign_in: GitHubAppSignIn,
        settings: Arc<FakeSettings>,
        requests: Sent,
    }

    impl Harness {
        fn sign_ins(&self) -> Value {
            lock(&self.settings.value)["sourceControlHosts"]["github"]["signIns"].clone()
        }
    }

    pub(super) fn session(access_token_expires_at: f64) -> String {
        json!({
            "accessToken": "ghu_current",
            "accessTokenExpiresAt": access_token_expires_at as i64,
            "refreshToken": "ghr_current",
            "refreshTokenExpiresAt": (4_000.0 * HOUR) as i64,
        })
        .to_string()
    }

    fn harness(
        options: Options,
        handle: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
    ) -> Harness {
        let sign_ins = options
            .sign_ins
            .map_or_else(|| json!({}), |session| json!({ "github.com": session }));
        let tokens = options
            .token
            .map_or_else(|| json!({}), |token| json!({ "github.com": token }));
        let settings = Arc::new(FakeSettings {
            value: Mutex::new(json!({
                "sourceControlHosts": { "github": { "signIns": sign_ins, "tokens": tokens } }
            })),
            writes_fail: options.writes_fail,
        });
        let requests: Sent = Arc::default();
        let recorded = requests.clone();
        let during = options.signs_out_during_request.then(|| settings.clone());
        let handle = Arc::new(handle);
        let http_client: HttpClient = Arc::new(move |request| {
            let path = request
                .url
                .strip_prefix("https://github.com")
                .unwrap()
                .to_string();
            lock(&recorded).push((path.clone(), request.form.into_iter().collect()));
            if let Some(settings) = &during {
                lock(&settings.value)["sourceControlHosts"]["github"]["signIns"] = json!({});
            }
            let (status, body) = handle(&path);
            Box::pin(async move { Ok((status, body.to_string().into_bytes())) })
        });
        // A sleep advances the clock at once.
        let clock = Arc::new(AtomicU64::new(0));
        let reader = clock.clone();
        let never_wakes = options.never_wakes;
        let sign_in = GitHubAppSignIn::make(Dependencies {
            settings: settings.clone(),
            http_client,
            client_id: Some("Iv-test-client".to_string()),
            now: Arc::new(move || reader.load(Ordering::SeqCst) as f64),
            sleep: Arc::new(move |duration| {
                let clock = clock.clone();
                Box::pin(async move {
                    if never_wakes {
                        std::future::pending::<()>().await;
                    }
                    clock.fetch_add(duration.as_millis() as u64, Ordering::SeqCst);
                })
            }),
        });
        Harness {
            sign_in,
            settings,
            requests,
        }
    }

    fn device_code(expires_in: u32) -> Value {
        json!({
            "device_code": "device-1",
            "user_code": "ABCD-1234",
            "verification_uri": "https://github.com/login/device",
            "expires_in": expires_in,
            "interval": 5,
        })
    }

    fn refreshed() -> Value {
        json!({
            "access_token": "ghu_refreshed",
            "expires_in": 28_800,
            "refresh_token": "ghr_refreshed",
            "refresh_token_expires_in": 15_897_600,
        })
    }

    const NODE_WAIT: Duration = Duration::from_secs(30);

    struct ThroughNodeHarness {
        sign_in: GitHubAppSignIn,
        calls: Arc<NodeCalls>,
        settings: Arc<FakeSettings>,
        github: Sent,
    }

    fn through_node(sign_ins: Option<String>, timeout: Duration) -> ThroughNodeHarness {
        let options = Options {
            sign_ins,
            ..Options::default()
        };
        let Harness {
            sign_in,
            settings,
            requests,
        } = harness(options, |_| (500, json!({})));
        let calls = Arc::new(NodeCalls::default());
        ThroughNodeHarness {
            sign_in: sign_in.through_node(calls.clone(), timeout),
            calls,
            settings,
            github: requests,
        }
    }

    /// Reads one request for Node and answers it with `exit`; the request's tag and payload.
    async fn serve(requests: &mut ChunkStream, calls: &NodeCalls, exit: Exit) -> Value {
        let mut batch = requests.next().await.unwrap().unwrap();
        let request = batch.remove(0);
        calls.answer(request["id"].as_u64().unwrap(), exit);
        json!([request["tag"], request["payload"]])
    }

    fn assert_holds_no_token(error: &GitHubAppSessionError) {
        let text = format!("{error:?} {}", error.message());
        assert!(!text.contains("ghu_") && !text.contains("ghr_"), "{text}");
    }

    #[tokio::test]
    async fn node_refreshes_an_expired_token() {
        let node = through_node(Some(session(0.0)), NODE_WAIT);
        let mut requests = node.calls.subscribe();
        let answer = Exit::Success(json!({ "token": "ghu_next" }));
        let (token, request) = tokio::join!(
            node.sign_in.token(" GitHub.com "),
            serve(&mut requests, &node.calls, answer),
        );
        assert_eq!(token.unwrap().as_deref(), Some("ghu_next"));
        assert_eq!(request, json!(["githubAppToken", { "host": "github.com" }]));
        assert!(lock(&node.github).is_empty());
    }

    #[tokio::test]
    async fn node_is_not_asked_when_the_saved_settings_answer() {
        // Nothing subscribed, so any call would fail.
        let signed_out = through_node(None, NODE_WAIT);
        assert_eq!(signed_out.sign_in.token("github.com").await, Ok(None));
        assert_eq!(signed_out.sign_in.token("ghe.example.com").await, Ok(None));
        let fresh = through_node(Some(session(8.0 * HOUR)), NODE_WAIT);
        assert_eq!(
            fresh.sign_in.token("github.com").await,
            Ok(Some("ghu_current".to_string()))
        );
    }

    #[tokio::test]
    async fn a_refused_token_is_named_to_node() {
        let node = through_node(Some(session(8.0 * HOUR)), NODE_WAIT);
        let saved = lock(&node.settings.value).clone();
        let mut requests = node.calls.subscribe();
        node.sign_in.invalidate("github.com", "ghu_current").await;
        let answer = Exit::Success(json!({ "token": "ghu_next" }));
        let (token, request) = tokio::join!(
            node.sign_in.token("github.com"),
            serve(&mut requests, &node.calls, answer),
        );
        assert_eq!(token.unwrap().as_deref(), Some("ghu_next"));
        assert_eq!(
            request,
            json!(["githubAppToken", { "host": "github.com", "rejected": "ghu_current" }])
        );
        assert_eq!(*lock(&node.settings.value), saved);
    }

    #[tokio::test]
    async fn a_failed_node_call_is_an_error_and_never_signed_out() {
        let answers = [
            Exit::die("Could not read the GitHub app sign-in"),
            Exit::die("ghr_current"),
            Exit::Success(Value::Null),
            Exit::Success(json!({})),
            Exit::Success(json!({ "token": "" })),
            Exit::Success(json!({ "token": 7 })),
        ];
        let node = through_node(Some(session(0.0)), NODE_WAIT);
        let not_connected = node.sign_in.token("github.com").await.unwrap_err();
        assert_eq!(not_connected.cause, "the Node server is not connected");
        assert_holds_no_token(&not_connected);
        let mut requests = node.calls.subscribe();
        for answer in answers {
            let (token, _) = tokio::join!(
                node.sign_in.token("github.com"),
                serve(&mut requests, &node.calls, answer),
            );
            assert_holds_no_token(&token.unwrap_err());
        }
        let (token, ()) = tokio::join!(node.sign_in.token("github.com"), async {
            drop(requests);
        });
        assert_holds_no_token(&token.unwrap_err());

        let silent = through_node(Some(session(0.0)), Duration::from_millis(10));
        let _requests = silent.calls.subscribe();
        let timed_out = silent.sign_in.token("github.com").await.unwrap_err();
        assert_eq!(timed_out.cause, "the Node server did not answer in time");
        assert_holds_no_token(&timed_out);
    }

    #[tokio::test]
    async fn a_still_valid_token_outlasts_a_failed_call_unless_it_was_refused() {
        let node = through_node(Some(session(60_000.0)), NODE_WAIT);
        assert_eq!(
            node.sign_in.token("github.com").await,
            Ok(Some("ghu_current".to_string()))
        );
        node.sign_in.invalidate("github.com", "ghu_current").await;
        assert_holds_no_token(&node.sign_in.token("github.com").await.unwrap_err());
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_call() {
        let node = through_node(Some(session(0.0)), NODE_WAIT);
        let mut requests = node.calls.subscribe();
        let failure = Exit::die("no");
        let (first, second, third, _) = tokio::join!(
            node.sign_in.token("github.com"),
            node.sign_in.token("github.com"),
            node.sign_in.token("github.com"),
            serve(&mut requests, &node.calls, failure),
        );
        assert!(first.is_err());
        assert_eq!(first, second);
        assert_eq!(first, third);
        assert!(requests.next().now_or_never().is_none());
        // The shared failure is not kept: the next caller asks again.
        let answer = Exit::Success(json!({ "token": null }));
        let (token, _) = tokio::join!(
            node.sign_in.token("github.com"),
            serve(&mut requests, &node.calls, answer),
        );
        assert_eq!(token, Ok(None));
    }

    struct UnreadableSettings;

    impl HostSettings for UnreadableSettings {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            Box::pin(async { Err(json!({ "_tag": "ServerSettingsError" })) })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
        fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
    }

    #[tokio::test]
    async fn settings_that_cannot_be_read_are_left_to_node() {
        let calls = Arc::new(NodeCalls::default());
        let sign_in = GitHubAppSignIn::make(Dependencies {
            settings: Arc::new(UnreadableSettings),
            http_client: Arc::new(|_| Box::pin(async { Err("unused".to_string()) })),
            client_id: Some("Iv-test-client".to_string()),
            now: Arc::new(|| 0.0),
            sleep: Arc::new(|_| Box::pin(async {})),
        })
        .through_node(calls.clone(), NODE_WAIT);
        assert!(sign_in.token("github.com").await.is_err());
    }

    #[tokio::test]
    async fn through_node_a_sign_out_is_saved_by_node() {
        let node = through_node(Some(session(8.0 * HOUR)), NODE_WAIT);
        let mut requests = node.calls.subscribe();
        let (signed_out, request) = tokio::join!(
            node.sign_in.sign_out(" GitHub.com "),
            serve(&mut requests, &node.calls, Exit::Success(Value::Null)),
        );
        signed_out.unwrap();
        assert_eq!(
            request,
            json!(["githubAppSaveSignIn", { "host": "github.com", "session": null }])
        );

        let (refused, _) = tokio::join!(
            node.sign_in.sign_out("github.com"),
            serve(&mut requests, &node.calls, Exit::die("ghr_current")),
        );
        let refused = refused.unwrap_err();
        assert_eq!(
            refused.detail,
            "The server could not drop the saved sign-in."
        );
        assert!(!format!("{refused:?}").contains("ghr_"));
    }

    #[tokio::test]
    async fn through_node_a_finished_sign_in_is_saved_by_node() {
        let harness = harness(Options::default(), |path| {
            if path == "/login/device/code" {
                (200, device_code(900))
            } else {
                (200, refreshed())
            }
        });
        let calls = Arc::new(NodeCalls::default());
        let settings = Arc::clone(&harness.settings);
        let sign_in = harness.sign_in.through_node(calls.clone(), NODE_WAIT);
        let mut requests = calls.subscribe();
        sign_in.start("github.com").await.unwrap();
        let (waited, request) = tokio::join!(
            sign_in.wait("github.com"),
            serve(&mut requests, &calls, Exit::Success(Value::Null)),
        );
        waited.unwrap();
        assert_eq!(request[0], "githubAppSaveSignIn");
        let saved = decode_session(request[1]["session"].as_str().unwrap()).unwrap();
        assert_eq!(saved.access_token, "ghu_refreshed");
        // ortresd wrote nothing itself.
        assert_eq!(
            lock(&settings.value)["sourceControlHosts"]["github"]["signIns"],
            json!({})
        );
    }

    #[tokio::test]
    async fn finishes_a_device_flow_sign_in_and_saves_the_session() {
        let answers = Mutex::new(vec![
            json!({ "access_token": "ghu_new", "expires_in": 28_800,
                "refresh_token": "ghr_new", "refresh_token_expires_in": 15_897_600 }),
            json!({ "error": "slow_down", "interval": 10 }),
            json!({ "error": "authorization_pending" }),
        ]);
        let harness = harness(Options::default(), move |path| {
            if path == "/login/device/code" {
                (200, device_code(900))
            } else {
                (200, lock(&answers).pop().unwrap())
            }
        });
        let prompt = harness.sign_in.start("github.com").await.unwrap();
        assert_eq!(
            prompt,
            SourceControlSignInPrompt {
                user_code: "ABCD-1234".into(),
                verification_uri: "https://github.com/login/device".into(),
                expires_at: 900_000.0,
            }
        );
        harness.sign_in.wait("github.com").await.unwrap();
        let requests = lock(&harness.requests);
        let polls: Vec<_> = requests
            .iter()
            .filter(|(path, _)| path == "/login/oauth/access_token")
            .collect();
        assert_eq!(polls.len(), 3);
        assert_eq!(polls[0].1["client_id"], "Iv-test-client");
        assert_eq!(polls[0].1["device_code"], "device-1");
        let saved: Value =
            serde_json::from_str(harness.sign_ins()["github.com"].as_str().unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({
                "accessToken": "ghu_new",
                "accessTokenExpiresAt": 20_000 + 28_800_000_i64,
                "refreshToken": "ghr_new",
                "refreshTokenExpiresAt": 20_000 + 15_897_600_000_i64,
            })
        );
    }

    #[tokio::test]
    async fn reports_a_sign_in_cancelled_on_github_and_saves_nothing() {
        let harness = harness(Options::default(), |path| {
            if path == "/login/device/code" {
                (200, device_code(900))
            } else {
                (200, json!({ "error": "access_denied" }))
            }
        });
        harness.sign_in.start("github.com").await.unwrap();
        let error = harness.sign_in.wait("github.com").await.unwrap_err();
        assert_eq!(error.reason, SourceControlSignInFailure::Denied);
        assert_eq!(harness.sign_ins(), json!({}));
    }

    #[tokio::test]
    async fn expires_a_code_nobody_entered() {
        let harness = harness(Options::default(), |path| {
            if path == "/login/device/code" {
                (200, device_code(12))
            } else {
                (200, json!({ "error": "authorization_pending" }))
            }
        });
        harness.sign_in.start("github.com").await.unwrap();
        let error = harness.sign_in.wait("github.com").await.unwrap_err();
        assert_eq!(error.reason, SourceControlSignInFailure::Expired);
    }

    #[tokio::test]
    async fn cancels_a_sign_in_so_approving_the_code_afterwards_saves_nothing() {
        let options = Options {
            never_wakes: true,
            ..Options::default()
        };
        let harness = harness(options, |_| (200, device_code(900)));
        harness.sign_in.start("github.com").await.unwrap();
        let (outcome, ()) = tokio::join!(
            harness.sign_in.wait("github.com"),
            harness.sign_in.cancel("github.com")
        );
        assert_eq!(
            outcome.unwrap_err().reason,
            SourceControlSignInFailure::Cancelled
        );
        assert_eq!(lock(&harness.requests).len(), 1);
        assert_eq!(harness.sign_ins(), json!({}));
    }

    #[tokio::test]
    async fn signs_out_by_dropping_the_saved_session_and_nothing_else() {
        let options = Options {
            sign_ins: Some(session(8.0 * HOUR)),
            token: Some("saved-pat"),
            ..Options::default()
        };
        let harness = harness(options, |_| (200, json!({})));
        harness.sign_in.sign_out("github.com").await.unwrap();
        assert_eq!(harness.sign_ins(), json!({}));
        assert_eq!(harness.sign_in.token("github.com").await, Ok(None));
        harness.sign_in.sign_out("github.com").await.unwrap();
        harness.sign_in.sign_out("ghe.acme.test").await.unwrap();
        assert!(lock(&harness.requests).is_empty());
        assert_eq!(
            lock(&harness.settings.value)["sourceControlHosts"]["github"]["tokens"],
            json!({ "github.com": "saved-pat" })
        );
    }

    #[tokio::test]
    async fn signing_out_ends_a_sign_in_still_waiting_for_its_code() {
        let options = Options {
            never_wakes: true,
            ..Options::default()
        };
        let harness = harness(options, |_| (200, device_code(900)));
        harness.sign_in.start("github.com").await.unwrap();
        let (outcome, signed_out) = tokio::join!(
            harness.sign_in.wait("github.com"),
            harness.sign_in.sign_out("github.com")
        );
        signed_out.unwrap();
        assert_eq!(
            outcome.unwrap_err().reason,
            SourceControlSignInFailure::Cancelled
        );
        assert_eq!(harness.sign_ins(), json!({}));
    }

    #[tokio::test]
    async fn refuses_hosts_the_app_is_not_registered_on() {
        let harness = harness(Options::default(), |_| (200, json!({})));
        let started = harness.sign_in.start("ghe.acme.test").await.unwrap_err();
        assert_eq!(started.reason, SourceControlSignInFailure::Unsupported);
        let waited = harness.sign_in.wait("github.com").await.unwrap_err();
        assert_eq!(waited.reason, SourceControlSignInFailure::NotStarted);
        assert!(lock(&harness.requests).is_empty());
    }

    #[tokio::test]
    async fn refreshes_an_expiring_token_once_for_concurrent_requests() {
        let options = Options {
            sign_ins: Some(session(3.0 * 60_000.0)),
            ..Options::default()
        };
        let harness = harness(options, |_| (200, refreshed()));
        let (first, second) = tokio::join!(
            harness.sign_in.token("github.com"),
            harness.sign_in.token("github.com")
        );
        assert_eq!(first, Ok(Some("ghu_refreshed".to_string())));
        assert_eq!(second, Ok(Some("ghu_refreshed".to_string())));
        let requests = lock(&harness.requests);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].1["grant_type"], "refresh_token");
        assert_eq!(requests[0].1["refresh_token"], "ghr_current");
    }

    #[tokio::test]
    async fn refreshes_a_token_github_refused_and_only_that_one() {
        let options = Options {
            sign_ins: Some(session(8.0 * HOUR)),
            ..Options::default()
        };
        let harness = harness(options, |_| (200, refreshed()));
        harness.sign_in.invalidate("github.com", "gh-token").await;
        let token = harness.sign_in.token("github.com").await;
        assert_eq!(token, Ok(Some("ghu_current".to_string())));
        harness
            .sign_in
            .invalidate("github.com", "ghu_current")
            .await;
        let token = harness.sign_in.token("github.com").await;
        assert_eq!(token, Ok(Some("ghu_refreshed".to_string())));
        assert_eq!(lock(&harness.requests).len(), 1);
    }

    fn expired() -> Options {
        Options {
            sign_ins: Some(session(0.0)),
            ..Options::default()
        }
    }

    #[tokio::test]
    async fn signs_out_when_github_refuses_the_refresh_token() {
        let harness = harness(expired(), |_| {
            (200, json!({ "error": "bad_refresh_token" }))
        });
        assert_eq!(harness.sign_in.token("github.com").await, Ok(None));
        assert_eq!(harness.sign_ins(), json!({}));
    }

    #[tokio::test]
    async fn keeps_the_session_when_a_refresh_fails_for_another_reason() {
        let harness = harness(expired(), |_| {
            (200, json!({ "error": "unauthorized_client" }))
        });
        let error = harness.sign_in.token("github.com").await.unwrap_err();
        assert_eq!(error.host, "github.com");
        assert!(harness.sign_ins().get("github.com").is_some());
    }

    #[tokio::test]
    async fn does_not_ask_again_after_github_rejects_the_client_credentials() {
        let harness = harness(expired(), |_| {
            (200, json!({ "error": "incorrect_client_credentials" }))
        });
        let _ = harness.sign_in.token("github.com").await;
        let _ = harness.sign_in.token("github.com").await;
        assert_eq!(lock(&harness.requests).len(), 1);
        assert_eq!(harness.sign_ins(), json!({}));
    }

    #[tokio::test]
    async fn serves_the_still_valid_token_when_a_refresh_ahead_of_expiry_fails() {
        let options = Options {
            sign_ins: Some(session(3.0 * 60_000.0)),
            ..Options::default()
        };
        let harness = harness(options, |_| (502, json!({})));
        let token = harness.sign_in.token("github.com").await;
        assert_eq!(token, Ok(Some("ghu_current".to_string())));
    }

    #[tokio::test]
    async fn serves_a_refreshed_token_even_when_saving_it_fails() {
        let options = Options {
            sign_ins: Some(session(3.0 * 60_000.0)),
            writes_fail: true,
            ..Options::default()
        };
        let harness = harness(options, |_| (200, refreshed()));
        let token = harness.sign_in.token("github.com").await;
        assert_eq!(token, Ok(Some("ghu_refreshed".to_string())));
    }

    #[tokio::test]
    async fn does_not_bring_back_a_session_signed_out_while_it_refreshed() {
        let options = Options {
            signs_out_during_request: true,
            ..expired()
        };
        let harness = harness(options, |_| (200, refreshed()));
        assert_eq!(harness.sign_in.token("github.com").await, Ok(None));
        assert_eq!(harness.sign_ins(), json!({}));
    }

    #[tokio::test]
    async fn posts_the_form_through_the_rest_client() {
        let seen: Arc<std::sync::Mutex<Vec<HttpRequest>>> = Arc::default();
        let recorded = Arc::clone(&seen);
        let rest: server_git_hub_rest::HttpClient = Arc::new(move |request| {
            recorded.lock().unwrap().push(request);
            Box::pin(async {
                Ok(server_git_hub_rest::HttpResponse {
                    status: 201,
                    headers: Default::default(),
                    body: Box::pin(futures::stream::iter([
                        Ok(b"{\"a\"".to_vec()),
                        Ok(b":1}".to_vec()),
                    ])),
                })
            })
        });
        let answer = over_http(rest)(FormRequest {
            url: "https://github.com/login/device/code".to_owned(),
            form: vec![("client_id", "Iv a&b".to_owned()), ("x", "~*".to_owned())],
        })
        .await
        .unwrap();
        assert_eq!(answer, (201, b"{\"a\":1}".to_vec()));

        let seen = seen.lock().unwrap();
        let [request] = seen.as_slice() else {
            panic!("expected one request");
        };
        assert_eq!(request.method, reqwest::Method::POST);
        assert_eq!(request.url, "https://github.com/login/device/code");
        assert_eq!(
            request.body.as_deref(),
            Some(b"client_id=Iv+a%26b&x=%7E*".as_slice())
        );
        assert!(request.headers.contains(&(
            "content-type".to_owned(),
            "application/x-www-form-urlencoded".to_owned()
        )));
    }
}
