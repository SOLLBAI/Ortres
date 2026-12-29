#![allow(dead_code)]

//! Port of `apps/server/src/peer/PeerMcpClient.ts`, with the parts of `PeerLinks.ts` a caller of a
//! linked environment needs.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt};
use ortres_protocol::message::error_defect;
use ortres_shared::host_classification::is_local_loopback_host;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::{
    LINK_EXPIRES_AT_HEADER, MODE_LIMIT_HEADER, OrchestrationV2LinkedSender,
    ProviderInteractionMode, SENDER_THREAD_HEADER,
};
use crate::nested_defect;

/// The only MCP protocol version an Ortres `/mcp` registers.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// A title can be any length; the header carrying it stays well under HTTP header limits.
const SENDER_TITLE_MAX_LENGTH: usize = 200;

pub const LINKED_ENVIRONMENTS_OFF: &str =
    "Linked environments is off on this machine. Turn it on in Settings → Labs.";

/// `PeerLinkError["reason"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerLinkErrorReason {
    Unreachable,
    NotAT3Environment,
    Incompatible,
    OwnEnvironment,
    PairingRejected,
    Expired,
    UnknownLink,
    Storage,
    Disabled,
}

impl PeerLinkErrorReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::NotAT3Environment => "not_a_t3_environment",
            Self::Incompatible => "incompatible",
            Self::OwnEnvironment => "self",
            Self::PairingRejected => "pairing_rejected",
            Self::Expired => "expired",
            Self::UnknownLink => "unknown_link",
            Self::Storage => "storage",
            Self::Disabled => "disabled",
        }
    }

    pub fn parse(reason: &str) -> Option<Self> {
        [
            Self::Unreachable,
            Self::NotAT3Environment,
            Self::Incompatible,
            Self::OwnEnvironment,
            Self::PairingRejected,
            Self::Expired,
            Self::UnknownLink,
            Self::Storage,
            Self::Disabled,
        ]
        .into_iter()
        .find(|known| known.as_str() == reason)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerLinkError {
    pub reason: PeerLinkErrorReason,
    pub message: String,
    /// The environment that answered at the addresses of the one the user picked, when one did.
    pub answered_as: Option<String>,
    /// As `Schema.Defect` sends it. Boxed to keep the error small.
    pub cause: Option<Box<Value>>,
}

impl PeerLinkError {
    pub fn new(reason: PeerLinkErrorReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
            answered_as: None,
            cause: None,
        }
    }

    pub fn caused_by(self, cause: Value) -> Self {
        Self {
            cause: Some(Box::new(cause)),
            ..self
        }
    }

    /// The error as another one's cause.
    pub fn defect(&self) -> Value {
        match &self.cause {
            Some(cause) => {
                nested_defect::caused_by("PeerLinkError", &self.message, (**cause).clone())
            }
            None => error_defect("PeerLinkError", &self.message),
        }
    }

    pub fn encode(&self) -> Value {
        let mut error = json!({
            "_tag": "PeerLinkError",
            "reason": self.reason.as_str(),
            "message": self.message,
        });
        if let Some(answered_as) = &self.answered_as {
            error["answeredAs"] = json!(answered_as);
        }
        if let Some(cause) = &self.cause {
            error["cause"] = (**cause).clone();
        }
        error
    }
}

/// The fields of a `PeerLink` its callers read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerLink {
    pub environment_id: String,
    pub label: String,
    pub urls: Vec<String>,
    /// An `AuthMcpClientAccess`.
    pub access: String,
    /// Epoch milliseconds.
    pub expires_at: i64,
}

/// A usable link: where to reach the peer and the token to send there.
#[derive(Clone)]
pub struct ResolvedPeerLink {
    pub link: PeerLink,
    /// The first address that answered as this peer.
    pub url: String,
    pub token: String,
    /// `capabilities.linkThreadStream`.
    pub link_thread_stream: bool,
    /// `capabilities.linkClientPairing`.
    pub link_client_pairing: bool,
    /// `capabilities.linkPairingForLink`.
    pub link_pairing_for_link: bool,
}

/// The methods of the `PeerLinks` service that calling a linked environment uses.
pub trait PeerLinks: Send + Sync {
    /// Whether the Linked environments beta (Settings → Labs) is on here.
    fn enabled(&self) -> BoxFuture<'_, bool>;
    /// The stored link, without asking the peer whether it answers.
    fn get<'a>(
        &'a self,
        environment_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<PeerLink>, PeerLinkError>>;
    /// An address that answers as the linked peer, with its token, ready to call.
    fn resolve<'a>(
        &'a self,
        environment_id: &'a str,
    ) -> BoxFuture<'a, Result<ResolvedPeerLink, PeerLinkError>>;
    /// Records the outcome of a call, so listing shows whether the peer answered last time.
    fn record_outcome<'a>(
        &'a self,
        environment_id: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, ()>;
    /// Records a later end the peer gives the link's session, in epoch milliseconds.
    fn record_expiry<'a>(&'a self, environment_id: &'a str, expires_at: i64) -> BoxFuture<'a, ()>;
}

/// How long a peer's descriptor or MCP handshake may take before a route counts as unreachable. A
/// tailnet or relayed route to a machine that is waking up takes longer.
pub fn probe_timeout(origin: &str) -> Duration {
    let local = reqwest::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(is_local_loopback_host))
        .unwrap_or(false);
    Duration::from_secs(if local { 3 } else { 10 })
}

#[derive(Clone)]
pub struct PeerRequest {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Option<String>,
}

/// Dropping the body ends the request.
pub struct PeerResponse {
    pub status: u16,
    /// By lowercase name.
    pub headers: HashMap<String, String>,
    pub body: BoxStream<'static, Result<Vec<u8>, String>>,
}

impl PeerResponse {
    pub async fn text(self) -> Result<String, String> {
        let bytes = self.body.try_concat().await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// `HttpClient`: an answer once its headers arrive, or why there is none.
pub trait PeerHttp: Send + Sync {
    fn execute(&self, request: PeerRequest) -> BoxFuture<'static, Result<PeerResponse, String>>;
}

impl PeerHttp for reqwest::Client {
    fn execute(&self, request: PeerRequest) -> BoxFuture<'static, Result<PeerResponse, String>> {
        let mut builder = self.request(request.method, request.url);
        for (name, value) in request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        async move {
            let response = builder.send().await.map_err(|error| error.to_string())?;
            let headers = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                })
                .collect();
            Ok(PeerResponse {
                status: response.status().as_u16(),
                headers,
                body: response
                    .bytes_stream()
                    .map(|chunk| {
                        chunk
                            .map(|bytes| bytes.to_vec())
                            .map_err(|error| error.to_string())
                    })
                    .boxed(),
            })
        }
        .boxed()
    }
}

/// `Effect.sleep`, passed in so tests decide when time passes.
pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

pub fn tokio_sleep() -> Sleep {
    Arc::new(|duration| tokio::time::sleep(duration).boxed())
}

/// `Effect.timeout`; the error is the message of its `TimeoutError`.
pub async fn with_timeout<T>(
    sleep: &Sleep,
    duration: Duration,
    work: impl Future<Output = T>,
) -> Result<T, String> {
    tokio::select! {
        biased;
        done = work => Ok(done),
        () = sleep(duration) => {
            Err(format!("Operation timed out after '{}s'", duration.as_secs()))
        }
    }
}

/// When the peer says the link now ends, in epoch milliseconds.
pub fn link_expiry(headers: &HashMap<String, String>) -> Option<i64> {
    parse_date(headers.get(LINK_EXPIRES_AT_HEADER)?)
}

/// A date a peer sent, in epoch milliseconds.
pub fn parse_date(text: &str) -> Option<i64> {
    crate::iso::parse(text).or_else(|| {
        text.parse::<jiff::Timestamp>()
            .ok()
            .map(|at| at.as_millisecond())
    })
}

/// The limits a call carries to the peer: the calling agent's modes here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCallLimits {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
}

/// `OrchestratorMcpFailure.fields.code`.
const FAILURE_CODES: [&str; 16] = [
    "capability_denied",
    "parent_not_active",
    "provider_unavailable",
    "model_unavailable",
    "runtime_mode_escalation_denied",
    "interaction_mode_escalation_denied",
    "task_not_found",
    "task_not_cancellable",
    "thread_not_found",
    "run_not_found",
    "thread_not_sendable",
    "thread_not_interruptible",
    "invalid_request",
    "orchestration_error",
    "thread_credential_required",
    "target_required",
];

/// The code of a failure a peer answered with, which is one of [`FAILURE_CODES`].
pub fn failure_code(code: &str) -> &'static str {
    let known = FAILURE_CODES.into_iter().find(|known| *known == code);
    known.unwrap_or("orchestration_error")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratorMcpFailure {
    pub code: String,
    pub message: String,
}

fn failure(code: &str, message: impl Into<String>) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: code.to_owned(),
        message: message.into(),
    }
}

/// An optional field that may be left out but not `null`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct ToolCallResponse {
    #[serde(default, deserialize_with = "present")]
    result: Option<ToolCallResult>,
    #[serde(default, deserialize_with = "present")]
    error: Option<ToolCallError>,
}

#[derive(Deserialize)]
struct ToolCallResult {
    content: Vec<ToolCallContent>,
    #[serde(rename = "isError", default, deserialize_with = "present")]
    is_error: Option<bool>,
}

#[derive(Deserialize)]
struct ToolCallContent {
    #[serde(rename = "type")]
    _type: String,
    #[serde(default, deserialize_with = "present")]
    text: Option<String>,
}

#[derive(Deserialize)]
struct ToolCallError {
    #[serde(rename = "code")]
    _code: f64,
    message: String,
}

fn decode_tool_call_response(text: &str) -> Option<ToolCallResponse> {
    serde_json::from_str(text).ok()
}

fn decode_failure(text: &str) -> Option<OrchestratorMcpFailure> {
    #[derive(Deserialize)]
    struct Refusal {
        code: String,
        message: String,
    }
    serde_json::from_str::<Refusal>(text)
        .ok()
        .filter(|refusal| FAILURE_CODES.contains(&refusal.code.as_str()))
        .map(|refusal| failure(&refusal.code, refusal.message))
}

/// A peer link problem, as the agent that asked hears it.
fn from_link_error(error: PeerLinkError) -> OrchestratorMcpFailure {
    let code = match error.reason {
        PeerLinkErrorReason::UnknownLink => "invalid_request",
        PeerLinkErrorReason::Expired | PeerLinkErrorReason::Incompatible => "capability_denied",
        _ => "orchestration_error",
    };
    failure(code, error.message)
}

/// Not final, so a task already running there resumes once the beta is on there again.
fn linked_environments_off_there() -> OrchestratorMcpFailure {
    failure(
        "orchestration_error",
        "The linked environment has Linked environments turned off. Turn it on in its Settings → Labs.",
    )
}

fn stopped_answering() -> OrchestratorMcpFailure {
    failure(
        "orchestration_error",
        "The linked environment stopped answering.",
    )
}

fn no_longer_accepted() -> OrchestratorMcpFailure {
    failure(
        "capability_denied",
        "The linked environment no longer accepts this link. It may have been revoked there; link it again.",
    )
}

/// The body of an MCP response: JSON, or a single server-sent event carrying JSON.
fn response_json(content_type: Option<&str>, text: String) -> String {
    if !content_type.is_some_and(|value| value.contains("text/event-stream")) {
        return text;
    }
    text.split('\n')
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .collect()
}

/// JavaScript's `encodeURIComponent`.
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

/// Why a call has no answer from the peer's tool.
enum CallError {
    Failure(OrchestratorMcpFailure),
    /// The connection failed or timed out: `HttpClientError` or `TimeoutError`, by its message.
    Transport(String),
}

impl From<OrchestratorMcpFailure> for CallError {
    fn from(error: OrchestratorMcpFailure) -> Self {
        Self::Failure(error)
    }
}

pub struct PeerCall {
    pub environment_id: String,
    pub tool: String,
    pub arguments: Map<String, Value>,
    pub limits: PeerCallLimits,
    /// The thread here the call is made for, sent as `T3-Sender-Thread`.
    pub sender: Option<OrchestrationV2LinkedSender>,
}

type Headers = Vec<(&'static str, String)>;

/// Calls a linked environment's T3 MCP tools as this environment's outside agent. Each call carries
/// the calling agent's limits in `T3-Mode-Limit`, so the peer enforces the narrower of those and
/// the link's own access.
pub struct PeerMcpClient {
    links: Arc<dyn PeerLinks>,
    http_client: Arc<dyn PeerHttp>,
    sleep: Sleep,
    /// One MCP session per peer and address, reused across calls. The peer keeps sessions in
    /// memory, so a restart there answers 404 and we start a new one.
    sessions: Mutex<HashMap<String, String>>,
}

pub fn make(
    links: Arc<dyn PeerLinks>,
    http_client: Arc<dyn PeerHttp>,
    sleep: Sleep,
) -> PeerMcpClient {
    PeerMcpClient {
        links,
        http_client,
        sleep,
        sessions: Mutex::default(),
    }
}

impl PeerMcpClient {
    async fn post(
        &self,
        link: &ResolvedPeerLink,
        body: Value,
        headers: Headers,
    ) -> Result<PeerResponse, CallError> {
        let mut all = vec![
            ("accept", "application/json, text/event-stream".to_owned()),
            ("authorization", format!("Bearer {}", link.token)),
            ("content-type", "application/json".to_owned()),
        ];
        all.extend(headers);
        self.http_client
            .execute(PeerRequest {
                method: reqwest::Method::POST,
                url: format!("{}/mcp", link.url),
                headers: all,
                body: Some(body.to_string()),
            })
            .await
            .map_err(CallError::Transport)
    }

    /// A peer that renews a used link says when it now ends; one that does not sends nothing.
    async fn record_link_expiry(&self, link: &PeerLink, headers: &HashMap<String, String>) {
        if let Some(expires_at) = link_expiry(headers).filter(|at| *at != link.expires_at) {
            self.links
                .record_expiry(&link.environment_id, expires_at)
                .await;
        }
    }

    async fn open_session(
        &self,
        resolved: &ResolvedPeerLink,
        limit_header: &Headers,
    ) -> Result<String, CallError> {
        let handshake = async {
            let initialized = self
                .post(
                    resolved,
                    json!({
                        "jsonrpc": "2.0",
                        "id": 0,
                        "method": "initialize",
                        "params": {
                            "protocolVersion": PROTOCOL_VERSION,
                            "capabilities": {},
                            "clientInfo": { "name": "ortres-peer", "version": "1" },
                        },
                    }),
                    limit_header.clone(),
                )
                .await?;
            let status = initialized.status;
            if status == 403 {
                return Err(linked_environments_off_there().into());
            }
            let session_id = match initialized.headers.get("mcp-session-id") {
                Some(session_id) if status == 200 => session_id.clone(),
                _ if status == 401 => return Err(no_longer_accepted().into()),
                _ => {
                    return Err(failure(
                        "orchestration_error",
                        format!(
                            "The linked environment refused to start an MCP session (HTTP {status})."
                        ),
                    )
                    .into());
                }
            };
            self.record_link_expiry(&resolved.link, &initialized.headers)
                .await;
            let mut headers = limit_header.clone();
            headers.push(("mcp-session-id", session_id.clone()));
            headers.push(("mcp-protocol-version", PROTOCOL_VERSION.to_owned()));
            self.post(
                resolved,
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                headers,
            )
            .await?;
            Ok(session_id)
        };
        // Only the handshake is bounded: a forwarded tool call may wait for minutes.
        with_timeout(&self.sleep, probe_timeout(&resolved.url), handshake)
            .await
            .map_err(CallError::Transport)?
    }

    fn keep_session(&self, key: &str, session_id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_owned(), session_id.to_owned());
    }

    /// The outer error is a problem with the link, the inner one the peer's refusal of this call.
    async fn answer<T: DeserializeOwned>(
        &self,
        input: &PeerCall,
        accepts: &(dyn Fn(&T) -> bool + Send + Sync),
    ) -> Result<Result<T, OrchestratorMcpFailure>, CallError> {
        let resolved = self
            .links
            .resolve(&input.environment_id)
            .await
            .map_err(from_link_error)?;
        let limit_header = vec![(
            MODE_LIMIT_HEADER,
            format!(
                "{}/{}",
                input.limits.runtime_mode.as_str(),
                input.limits.interaction_mode.as_str()
            ),
        )];
        let mut call_headers = limit_header.clone();
        if let Some(sender) = &input.sender {
            // Whole characters, so a cut never leaves half an emoji.
            let title: String = sender.title.chars().take(SENDER_TITLE_MAX_LENGTH).collect();
            call_headers.push((
                SENDER_THREAD_HEADER,
                [&sender.environment_id, &sender.thread_id, &title]
                    .map(|part| encode_uri_component(part))
                    .join("/"),
            ));
        }
        call_headers.push(("mcp-protocol-version", PROTOCOL_VERSION.to_owned()));
        let session_key = format!("{} {}", input.environment_id, resolved.url);
        let call_once = |session_id: String| {
            let mut headers = call_headers.clone();
            headers.push(("mcp-session-id", session_id));
            self.post(
                &resolved,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": { "name": input.tool, "arguments": input.arguments },
                }),
                headers,
            )
        };
        let existing = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&session_key)
            .cloned();
        let session_id = match existing {
            Some(session_id) => session_id,
            None => {
                let session_id = self.open_session(&resolved, &limit_header).await?;
                // The initialized session outlives a tool request, including a long wait or
                // cancellation.
                self.keep_session(&session_key, &session_id);
                session_id
            }
        };
        let mut response = call_once(session_id).await?;
        if response.status == 404 {
            let renewed = self.open_session(&resolved, &limit_header).await?;
            self.keep_session(&session_key, &renewed);
            response = call_once(renewed).await?;
        }
        match response.status {
            200 => {}
            401 => return Err(no_longer_accepted().into()),
            403 => return Err(linked_environments_off_there().into()),
            status => {
                return Err(failure(
                    "orchestration_error",
                    format!("The linked environment answered HTTP {status}."),
                )
                .into());
            }
        }
        self.record_link_expiry(&resolved.link, &response.headers)
            .await;
        let content_type = response.headers.get("content-type").cloned();
        let text = response.text().await.map_err(CallError::Transport)?;
        let body = decode_tool_call_response(&response_json(content_type.as_deref(), text))
            .ok_or_else(|| {
                failure(
                    "orchestration_error",
                    "The linked environment answered in an unexpected shape.",
                )
            })?;
        if let Some(error) = body.error {
            return Ok(Err(failure("invalid_request", error.message)));
        }
        let Some(result) = body.result else {
            return Err(failure(
                "invalid_request",
                "The linked environment returned no result.",
            )
            .into());
        };
        let text: String = result
            .content
            .into_iter()
            .filter_map(|part| part.text)
            .collect();
        if result.is_error == Some(true) {
            // A refusal keeps the peer's own code, so the agent sees why it was refused.
            return Ok(Err(decode_failure(&text).unwrap_or_else(|| {
                failure(
                    "orchestration_error",
                    if text.is_empty() {
                        "The linked environment refused the call.".to_owned()
                    } else {
                        text
                    },
                )
            })));
        }
        let decoded = serde_json::from_str(&text).ok().filter(accepts);
        decoded.map(Ok).ok_or_else(|| {
            failure(
                "orchestration_error",
                "The linked environment's answer did not match this version. Update both environments.",
            )
            .into()
        })
    }

    /// Calls `tool` on the peer and decodes its structured result as `T`.
    pub async fn call<T: DeserializeOwned>(
        &self,
        input: PeerCall,
    ) -> Result<T, OrchestratorMcpFailure> {
        self.call_accepting(input, &|_| true).await
    }

    /// [`Self::call`] for a type that takes more than the tool's result: `accepts` says whether an
    /// answer is one.
    pub async fn call_accepting<T: DeserializeOwned>(
        &self,
        input: PeerCall,
        accepts: &(dyn Fn(&T) -> bool + Send + Sync),
    ) -> Result<T, OrchestratorMcpFailure> {
        let answered = self.answer(&input, accepts).await;
        let outcome = match &answered {
            // A refusal is still an answer: the link works, so only this call fails.
            Ok(_) => None,
            Err(CallError::Failure(error)) => Some(error.message.as_str()),
            Err(CallError::Transport(message)) => Some(message.as_str()),
        };
        self.links
            .record_outcome(&input.environment_id, outcome)
            .await;
        match answered {
            Ok(result) => result,
            Err(CallError::Failure(error)) => Err(error),
            // Recorded above with the transport's own message; the agent hears it plainly.
            Err(CallError::Transport(_)) => Err(stopped_answering()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod tests {
    use futures::stream;
    use tokio::sync::{mpsc, oneshot};

    use super::*;
    use crate::auth::pairing_grant_store::AuthMcpClientAccess;
    use crate::mcp::mcp_invocation_context::{ClientModes, McpClientCaller, client_mode_ceiling};

    const BOX: &str = "environment-box";
    const DAY: i64 = 24 * 60 * 60 * 1000;

    #[derive(Debug, PartialEq, Deserialize)]
    struct Modes {
        modes: String,
    }

    /// The links of the environment under test: one link, and what was recorded for it.
    pub struct FakeLinks {
        pub enabled: Mutex<bool>,
        pub resolved: Mutex<ResolvedPeerLink>,
        /// What `resolve` fails with instead.
        pub refusal: Mutex<Option<PeerLinkError>>,
        pub now: Mutex<i64>,
        pub outcomes: Mutex<Vec<Option<String>>>,
        pub expiries: Mutex<Vec<i64>>,
    }

    impl FakeLinks {
        pub fn new(url: &str, link_thread_stream: bool, expires_at: i64) -> Arc<Self> {
            Arc::new(Self {
                enabled: Mutex::new(true),
                resolved: Mutex::new(ResolvedPeerLink {
                    link: PeerLink {
                        environment_id: BOX.to_owned(),
                        label: "Box".to_owned(),
                        urls: vec![url.to_owned()],
                        access: "auto".to_owned(),
                        expires_at,
                    },
                    url: url.to_owned(),
                    token: "fixture".to_owned(),
                    link_thread_stream,
                    link_client_pairing: false,
                    link_pairing_for_link: false,
                }),
                refusal: Mutex::default(),
                now: Mutex::new(0),
                outcomes: Mutex::default(),
                expiries: Mutex::default(),
            })
        }
    }

    impl PeerLinks for FakeLinks {
        fn enabled(&self) -> BoxFuture<'_, bool> {
            let enabled = *self.enabled.lock().unwrap();
            async move { enabled }.boxed()
        }

        fn get<'a>(
            &'a self,
            environment_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<PeerLink>, PeerLinkError>> {
            let link = self.resolved.lock().unwrap().link.clone();
            async move { Ok(Some(link).filter(|link| link.environment_id == environment_id)) }
                .boxed()
        }

        fn resolve<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, Result<ResolvedPeerLink, PeerLinkError>> {
            let resolved = self.resolved.lock().unwrap().clone();
            let answer = match self.refusal.lock().unwrap().clone() {
                Some(refusal) => Err(refusal),
                None if resolved.link.expires_at <= *self.now.lock().unwrap() => Err(
                    PeerLinkError::new(PeerLinkErrorReason::Expired, "expired".to_owned()),
                ),
                None => Ok(resolved),
            };
            async move { answer }.boxed()
        }

        fn record_outcome<'a>(&'a self, _: &'a str, error: Option<&'a str>) -> BoxFuture<'a, ()> {
            self.outcomes.lock().unwrap().push(error.map(str::to_owned));
            async {}.boxed()
        }

        fn record_expiry<'a>(&'a self, _: &'a str, expires_at: i64) -> BoxFuture<'a, ()> {
            self.expiries.lock().unwrap().push(expires_at);
            self.resolved.lock().unwrap().link.expires_at = expires_at;
            async {}.boxed()
        }
    }

    type Answer = Box<
        dyn Fn(usize, PeerRequest) -> BoxFuture<'static, Result<PeerResponse, String>>
            + Send
            + Sync,
    >;

    /// Answers each request with its index, and keeps the requests.
    pub struct FakeHttp {
        pub requests: Mutex<Vec<PeerRequest>>,
        answer: Answer,
    }

    impl FakeHttp {
        pub fn new(
            answer: impl Fn(usize, PeerRequest) -> BoxFuture<'static, Result<PeerResponse, String>>
            + Send
            + Sync
            + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::default(),
                answer: Box::new(answer),
            })
        }
    }

    impl PeerHttp for FakeHttp {
        fn execute(
            &self,
            request: PeerRequest,
        ) -> BoxFuture<'static, Result<PeerResponse, String>> {
            let index = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(request.clone());
                requests.len() - 1
            };
            (self.answer)(index, request)
        }
    }

    pub fn respond(status: u16, headers: &[(&str, &str)], body: &str) -> PeerResponse {
        PeerResponse {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body: stream::iter([Ok(body.as_bytes().to_vec())]).boxed(),
        }
    }

    /// A clock that never moves by itself: each sleep hands out what ends it.
    pub fn manual_sleep() -> (
        Sleep,
        mpsc::UnboundedReceiver<(Duration, oneshot::Sender<()>)>,
    ) {
        let (send, receive) = mpsc::unbounded_channel();
        let sleep: Sleep = Arc::new(move |duration| {
            let (wake, woken) = oneshot::channel();
            let _ = send.send((duration, wake));
            async move {
                if woken.await.is_err() {
                    futures::future::pending::<()>().await;
                }
            }
            .boxed()
        });
        (sleep, receive)
    }

    pub fn header<'a>(request: &'a PeerRequest, name: &str) -> Option<&'a str> {
        request
            .headers
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, value)| value.as_str())
    }

    fn tool_result(text: &str, is_error: bool) -> String {
        json!({ "jsonrpc": "2.0", "id": 1, "result": {
            "content": [{ "type": "text", "text": text }], "isError": is_error,
        } })
        .to_string()
    }

    fn request_body(request: &PeerRequest) -> Value {
        serde_json::from_str(request.body.as_deref().unwrap()).unwrap()
    }

    /// The modes the peer allows a request, for a link with `auto` access.
    fn modes_there(request: &PeerRequest) -> String {
        let (runtime_mode, interaction_mode) = match header(request, "t3-mode-limit").unwrap() {
            "full-access/default" => (RuntimeMode::FullAccess, ProviderInteractionMode::Default),
            "approval-required/plan" => {
                (RuntimeMode::ApprovalRequired, ProviderInteractionMode::Plan)
            }
            other => panic!("unexpected limit {other}"),
        };
        let ceiling = client_mode_ceiling(Some(&McpClientCaller {
            session_id: "session".to_owned(),
            label: "A".to_owned(),
            access: AuthMcpClientAccess::Auto,
            linked: true,
            link_expires_at: None,
            narrowed_to: Some(ClientModes {
                runtime_mode,
                interaction_mode,
            }),
            sender_thread: None,
            hosted_app_url: None,
        }));
        format!(
            "{}/{}",
            ceiling.runtime_mode.as_str(),
            ceiling.interaction_mode.as_str()
        )
    }

    /// A peer's `/mcp`: the handshake, and `tool` for each tool call.
    fn serve_peer(
        tool: impl Fn(PeerRequest) -> BoxFuture<'static, Result<PeerResponse, String>>
        + Send
        + Sync
        + 'static,
    ) -> Arc<FakeHttp> {
        FakeHttp::new(
            move |_, request| match request_body(&request)["method"].as_str().unwrap() {
                "initialize" => {
                    async { Ok(respond(200, &[("mcp-session-id", "session")], "{}")) }.boxed()
                }
                "notifications/initialized" => async { Ok(respond(202, &[], "")) }.boxed(),
                "tools/call" => tool(request),
                method => panic!("unexpected method {method}"),
            },
        )
    }

    fn client(links: &Arc<FakeLinks>, http: &Arc<FakeHttp>) -> PeerMcpClient {
        make(links.clone(), http.clone(), manual_sleep().0)
    }

    fn call_of(tool: &str, runtime: RuntimeMode, interaction: ProviderInteractionMode) -> PeerCall {
        PeerCall {
            environment_id: BOX.to_owned(),
            tool: tool.to_owned(),
            arguments: Map::new(),
            limits: PeerCallLimits {
                runtime_mode: runtime,
                interaction_mode: interaction,
            },
            sender: None,
        }
    }

    fn full(tool: &str) -> PeerCall {
        call_of(
            tool,
            RuntimeMode::FullAccess,
            ProviderInteractionMode::Default,
        )
    }

    fn planned(tool: &str) -> PeerCall {
        call_of(
            tool,
            RuntimeMode::ApprovalRequired,
            ProviderInteractionMode::Plan,
        )
    }

    fn decode_uri_component(value: &str) -> String {
        let mut bytes = Vec::new();
        let mut rest = value.as_bytes();
        while let Some((first, tail)) = rest.split_first() {
            if *first == b'%' {
                let hex = std::str::from_utf8(&tail[..2]).unwrap();
                bytes.push(u8::from_str_radix(hex, 16).unwrap());
                rest = &tail[2..];
            } else {
                bytes.push(*first);
                rest = tail;
            }
        }
        String::from_utf8(bytes).unwrap()
    }

    /// The TS case also sends a title with an unpaired surrogate, which a Rust string cannot hold.
    #[tokio::test]
    async fn tells_the_peer_which_thread_a_call_is_made_for() {
        #[derive(Debug, PartialEq, Deserialize)]
        struct Sender {
            #[serde(rename = "senderThread")]
            sender_thread: Option<OrchestrationV2LinkedSender>,
        }
        let http = serve_peer(|request| {
            let sender = header(&request, "t3-sender-thread").map(|value| {
                let parts: Vec<String> = value.split('/').map(decode_uri_component).collect();
                json!({ "environmentId": parts[0], "threadId": parts[1], "title": parts[2] })
            });
            let text = json!({ "senderThread": sender }).to_string();
            async move { Ok(respond(200, &[], &tool_result(&text, false))) }.boxed()
        });
        let links = FakeLinks::new("https://peer.example", false, DAY);
        let client = client(&links, &http);
        // A thread id may hold any character; it arrives as sent.
        let sender = OrchestrationV2LinkedSender {
            environment_id: "environment-a".to_owned(),
            thread_id: "import:claude/orc lead".to_owned(),
            title: "orc lead / opus → fable".to_owned(),
        };
        let call = |sender: Option<OrchestrationV2LinkedSender>| {
            client.call::<Sender>(PeerCall {
                sender,
                ..full("sender")
            })
        };
        assert_eq!(
            call(Some(sender.clone())).await.unwrap().sender_thread,
            Some(sender.clone())
        );
        assert_eq!(call(None).await.unwrap().sender_thread, None);
        // A long title is cut to whole characters rather than breaking the call.
        let long = call(Some(OrchestrationV2LinkedSender {
            title: "🧵".repeat(5000),
            ..sender
        }))
        .await
        .unwrap();
        assert_eq!(long.sender_thread.unwrap().title, "🧵".repeat(200));
    }

    #[tokio::test]
    async fn reuses_an_initialized_session_before_its_first_call_finishes() {
        for cancel_first in [false, true] {
            let (entered, mut has_entered) = mpsc::unbounded_channel();
            let (release, released) = oneshot::channel::<()>();
            let released = Mutex::new(Some(released));
            let http = serve_peer(move |request| {
                let text = json!({ "modes": modes_there(&request) }).to_string();
                let held = (request_body(&request)["params"]["name"] == "hold")
                    .then(|| released.lock().unwrap().take().unwrap());
                let entered = entered.clone();
                async move {
                    if let Some(held) = held {
                        entered.send(()).unwrap();
                        held.await.unwrap();
                    }
                    Ok(respond(200, &[], &tool_result(&text, false)))
                }
                .boxed()
            });
            let links = FakeLinks::new("https://peer.example", false, DAY);
            let client = Arc::new(client(&links, &http));
            let held = tokio::spawn({
                let client = client.clone();
                async move { client.call::<Modes>(full("hold")).await }
            });
            has_entered.recv().await.unwrap();
            if cancel_first {
                held.abort();
            }
            let before = http.requests.lock().unwrap().len();
            assert_eq!(
                client.call::<Modes>(planned("probe")).await.unwrap().modes,
                "approval-required/plan"
            );
            // One tool POST; no second initialize or initialized notification.
            assert_eq!(http.requests.lock().unwrap().len() - before, 1);
            if cancel_first {
                assert!(held.await.unwrap_err().is_cancelled());
            } else {
                release.send(()).unwrap();
                assert_eq!(held.await.unwrap().unwrap().modes, "auto/default");
            }
        }
    }

    #[tokio::test]
    async fn keeps_a_link_healthy_when_the_peer_refuses_a_call() {
        let refusal = failure("thread_not_found", "Thread thread-gone was not found.");
        let text = json!({
            "_tag": "OrchestratorMcpFailure", "code": refusal.code, "message": refusal.message,
        })
        .to_string();
        let http = serve_peer(move |_| {
            let body = tool_result(&text, true);
            async move { Ok(respond(200, &[], &body)) }.boxed()
        });
        let links = FakeLinks::new("https://peer.example", false, DAY);
        links.record_outcome(BOX, Some("earlier outage")).await;
        // The agent hears the peer's own refusal; the link answered, so it is not failing.
        assert_eq!(
            client(&links, &http)
                .call::<Modes>(full("refuse"))
                .await
                .unwrap_err(),
            refusal
        );
        assert_eq!(links.outcomes.lock().unwrap().last().unwrap(), &None);
    }

    /// The peer's own session expiry is the TS peer server's part of this case; here the fake
    /// peer renews the link for 30 days on each use, as that server does.
    #[tokio::test]
    async fn keeps_the_expiry_the_peer_answers_with() {
        let links = FakeLinks::new("https://peer.example", false, 30 * DAY);
        let clock = links.clone();
        let http = serve_peer(move |_| {
            let ends = *clock.now.lock().unwrap() + 30 * DAY;
            let ends = crate::iso::format(ends as f64).unwrap();
            let body = tool_result(r#"{"modes":""}"#, false);
            async move { Ok(respond(200, &[("t3-link-expires-at", &ends)], &body)) }.boxed()
        });
        let client = client(&links, &http);
        let stored = || links.resolved.lock().unwrap().link.expires_at;
        let advance = |days: i64| *links.now.lock().unwrap() += days * DAY;

        advance(20);
        client.call::<Modes>(full("probe")).await.unwrap();
        assert_eq!(stored(), 50 * DAY);

        advance(20);
        assert_eq!(
            client.call::<Modes>(full("probe")).await.unwrap(),
            Modes {
                modes: String::new()
            }
        );
        assert_eq!(stored(), 70 * DAY);

        // Idle for the whole window, the link expires.
        advance(30);
        assert_eq!(
            client.call::<Modes>(full("probe")).await.unwrap_err().code,
            "capability_denied"
        );
    }

    #[tokio::test]
    async fn renews_a_missing_peer_session_once_and_reuses_its_replacement() {
        let http = FakeHttp::new(|index, _| {
            let status = *[200, 202, 404, 200, 202, 200, 200, 200]
                .get(index)
                .expect("Unexpected retry");
            let headers: &[(&str, &str)] = match index {
                0 => &[
                    ("mcp-session-id", "old"),
                    ("t3-link-expires-at", "1970-01-02T00:00:00.000Z"),
                ],
                3 => &[("mcp-session-id", "renewed")],
                _ => &[],
            };
            let body = match index {
                7 => "{}".to_owned(),
                5.. => tool_result(r#"{"modes":"approval-required/plan"}"#, false),
                _ => String::new(),
            };
            let response = respond(status, headers, &body);
            async move { Ok(response) }.boxed()
        });
        let links = FakeLinks::new("https://peer.example", false, 1);
        let client = client(&links, &http);
        for _ in 0..2 {
            assert_eq!(
                client.call::<Modes>(planned("probe")).await.unwrap().modes,
                "approval-required/plan"
            );
        }
        // An answer with neither a result nor an error is the link's problem, not the call's.
        let empty = client.call::<Modes>(planned("probe")).await.unwrap_err();
        assert_eq!(empty.message, "The linked environment returned no result.");
        assert_eq!(
            *links.outcomes.lock().unwrap(),
            [None, None, Some(empty.message)]
        );
        // Only the handshake answered with an expiry, and it is kept.
        assert_eq!(*links.expiries.lock().unwrap(), [DAY]);
        let sessions: Vec<Option<String>> = http
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| header(request, "mcp-session-id").map(str::to_owned))
            .collect();
        let expected = [
            None,
            Some("old"),
            Some("old"),
            None,
            Some("renewed"),
            Some("renewed"),
            Some("renewed"),
            Some("renewed"),
        ];
        assert_eq!(sessions, expected.map(|id| id.map(str::to_owned)));
    }

    #[tokio::test]
    async fn bounds_the_session_handshake_not_a_tool_call_that_waits_longer() {
        let (arrived, mut arrivals) = mpsc::unbounded_channel();
        let (answer, answered) = oneshot::channel::<()>();
        let answered = Mutex::new(Some(answered));
        // The first initialize, then the next initialized notification, never answer; the third
        // session's tool call answers late.
        let http = FakeHttp::new(move |index, _| {
            arrived.send(index).unwrap();
            let late = (index == 5).then(|| answered.lock().unwrap().take().unwrap());
            async move {
                if index == 0 || index == 2 {
                    futures::future::pending::<()>().await;
                }
                let body = match late {
                    Some(late) => {
                        late.await.unwrap();
                        tool_result(r#"{"modes":"approval-required/plan"}"#, false)
                    }
                    None => String::new(),
                };
                let status = if index == 4 { 202 } else { 200 };
                Ok(respond(status, &[("mcp-session-id", "session")], &body))
            }
            .boxed()
        });
        let links = FakeLinks::new("https://peer.example", false, 1);
        let (sleep, mut sleeps) = manual_sleep();
        let client = Arc::new(make(links.clone(), http, sleep));
        let probe = || {
            let client = client.clone();
            tokio::spawn(async move { client.call::<Modes>(planned("probe")).await })
        };

        for requests_before_stall in [1, 2] {
            let stalled = probe();
            for _ in 0..requests_before_stall {
                arrivals.recv().await.unwrap();
            }
            let (duration, wake) = sleeps.recv().await.unwrap();
            assert_eq!(duration, Duration::from_secs(10));
            wake.send(()).unwrap();
            assert_eq!(
                stalled.await.unwrap().unwrap_err(),
                failure(
                    "orchestration_error",
                    "The linked environment stopped answering."
                )
            );
            assert_eq!(
                links.outcomes.lock().unwrap().last().unwrap().as_deref(),
                Some("Operation timed out after '10s'")
            );
        }

        let waiting = probe();
        for _ in 0..3 {
            arrivals.recv().await.unwrap();
        }
        // The handshake's own limit went with it, and the waiting tool call set none.
        let (_, handshake) = sleeps.recv().await.unwrap();
        assert!(handshake.is_closed());
        assert!(sleeps.try_recv().is_err());
        answer.send(()).unwrap();
        assert_eq!(
            waiting.await.unwrap().unwrap().modes,
            "approval-required/plan"
        );
    }

    #[test]
    fn a_local_peer_gets_a_shorter_probe() {
        assert_eq!(
            probe_timeout("http://127.0.0.1:3773"),
            Duration::from_secs(3)
        );
        assert_eq!(
            probe_timeout("https://peer.example"),
            Duration::from_secs(10)
        );
    }

    #[tokio::test]
    async fn names_why_the_peer_did_not_answer_the_call() {
        let revoked = "The linked environment no longer accepts this link. It may have been revoked there; link it again.";
        let off = "The linked environment has Linked environments turned off. Turn it on in its Settings → Labs.";
        let mismatch =
            "The linked environment's answer did not match this version. Update both environments.";
        let answers = [
            (401, "".to_owned(), "capability_denied", revoked),
            (403, "".to_owned(), "orchestration_error", off),
            (
                500,
                "".to_owned(),
                "orchestration_error",
                "The linked environment answered HTTP 500.",
            ),
            (
                200,
                "nonsense".to_owned(),
                "orchestration_error",
                "The linked environment answered in an unexpected shape.",
            ),
            (
                200,
                r#"{"error":{"code":-32602,"message":"No such tool."}}"#.to_owned(),
                "invalid_request",
                "No such tool.",
            ),
            (
                200,
                tool_result("", true),
                "orchestration_error",
                "The linked environment refused the call.",
            ),
            (
                200,
                tool_result("plain words", true),
                "orchestration_error",
                "plain words",
            ),
            (
                200,
                tool_result("{}", false),
                "orchestration_error",
                mismatch,
            ),
        ];
        for (status, body, code, message) in answers {
            let http = serve_peer(move |_| {
                let response = respond(status, &[], &body);
                async move { Ok(response) }.boxed()
            });
            let links = FakeLinks::new("https://peer.example", false, DAY);
            assert_eq!(
                client(&links, &http)
                    .call::<Modes>(full("probe"))
                    .await
                    .unwrap_err(),
                failure(code, message)
            );
        }
        for (status, code, message) in [
            (401, "capability_denied", revoked),
            (403, "orchestration_error", off),
            (
                500,
                "orchestration_error",
                "The linked environment refused to start an MCP session (HTTP 500).",
            ),
        ] {
            let http =
                FakeHttp::new(move |_, _| async move { Ok(respond(status, &[], "")) }.boxed());
            let links = FakeLinks::new("https://peer.example", false, DAY);
            assert_eq!(
                client(&links, &http)
                    .call::<Modes>(full("probe"))
                    .await
                    .unwrap_err(),
                failure(code, message)
            );
        }
    }

    #[test]
    fn maps_link_errors_to_failure_codes() {
        for (reason, code) in [
            (PeerLinkErrorReason::UnknownLink, "invalid_request"),
            (PeerLinkErrorReason::Expired, "capability_denied"),
            (PeerLinkErrorReason::Incompatible, "capability_denied"),
            (PeerLinkErrorReason::Unreachable, "orchestration_error"),
        ] {
            let error = PeerLinkError::new(reason, "why");
            assert_eq!(from_link_error(error), failure(code, "why"));
        }
    }

    #[test]
    fn reads_a_body_sent_as_one_server_sent_event() {
        assert_eq!(
            response_json(
                Some("text/event-stream; charset=utf-8"),
                "event: message\ndata: {\"a\":\r\ndata: 1}\n\n".to_owned()
            ),
            r#"{"a":1}"#
        );
        assert_eq!(
            response_json(Some("application/json"), "data: x".to_owned()),
            "data: x"
        );
    }
}
