//! The HTTP half of a connection: `rpc/http.ts`, `authorization/remote.ts` and
//! `environment/descriptor.ts`.

use super::endpoint::{
    Endpoint, ORCHESTRATION_PROTOCOL_HEADER, ORCHESTRATION_PROTOCOL_VERSION_TEXT,
};
use super::token::AccessToken;
use crate::supervisor::reducer::{
    ConnectionAttemptError, ConnectionBlockedReason, ConnectionTransientReason,
};
use reqwest::{Method, Url};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::time::error::Elapsed;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// `NEARBY_DESCRIPTOR_TIMEOUT_MS`
const NEARBY_DESCRIPTOR_TIMEOUT: Duration = Duration::from_secs(3);
/// `ROUTE_CHECK_TIMEOUT_MS`
const HOST_CHECK_TIMEOUT: Duration = Duration::from_millis(2_500);

/// `RemoteEnvironmentRequestError`. Messages name the endpoint, never a credential.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    #[error("The environment rejected this client's credentials ({reason}).")]
    AuthInvalid { reason: String },
    #[error("This request needs the {scope} scope, which this client does not have.")]
    ScopeRequired { scope: String },
    #[error("The environment refused this operation ({reason}).")]
    Forbidden { reason: String },
    #[error("The environment rejected the request ({reason}).")]
    RequestInvalid { reason: String },
    #[error("The environment could not find what this request named ({reason}).")]
    NotFound { reason: String },
    #[error("The environment failed to answer this request ({reason}).")]
    Internal { reason: String },
    #[error("Pull request operation {operation} failed: {detail}")]
    PullRequest { operation: String, detail: String },
    /// `CloudSpeechError`, in the words the web shows for it.
    #[error("{message}")]
    CloudSpeech { message: String },
    #[error("This device is waiting for approval on the host.")]
    ApprovalPending,
    #[error("Remote environment endpoint {url} timed out after {timeout_ms}ms.")]
    Timeout { url: String, timeout_ms: u128 },
    #[error("Failed to fetch remote environment endpoint {url} ({cause}).")]
    Fetch { url: String, cause: String },
    #[error("Remote environment endpoint returned an invalid response from {url}.")]
    InvalidJson { url: String },
    #[error("Remote environment endpoint {url} returned undeclared status {status}.")]
    UndeclaredStatus { url: String, status: u16 },
}

impl HttpError {
    /// The declared errors (`EnvironmentHttpCommonError`) by their `_tag`.
    fn declared(body: &Value) -> Option<Self> {
        let text = |key: &str| body.get(key)?.as_str().map(str::to_owned);
        let reason = || text("reason");
        Some(match body.get("_tag")?.as_str()? {
            "EnvironmentAuthInvalidError" => Self::AuthInvalid { reason: reason()? },
            "EnvironmentScopeRequiredError" => Self::ScopeRequired {
                scope: text("requiredPermission").or_else(|| text("requiredScope"))?,
            },
            "EnvironmentOperationForbiddenError" => Self::Forbidden { reason: reason()? },
            "EnvironmentRequestInvalidError" => Self::RequestInvalid { reason: reason()? },
            "EnvironmentResourceNotFoundError" => Self::NotFound { reason: reason()? },
            "EnvironmentInternalError" => Self::Internal { reason: reason()? },
            "PullRequestOperationError" => Self::PullRequest {
                operation: text("operation")?,
                detail: text("detail")?,
            },
            "EnvironmentConnectApprovalPendingError" => Self::ApprovalPending,
            "CloudSpeechError" => Self::CloudSpeech {
                message: cloud_speech_message(&text("provider")?, &reason()?),
            },
            _ => return None,
        })
    }

    /// `mapRemoteEnvironmentError`
    pub(super) fn into_attempt_error(self) -> ConnectionAttemptError {
        use ConnectionBlockedReason as Blocked;
        use ConnectionTransientReason as Transient;
        let blocked = |reason, detail: &str| ConnectionAttemptError::Blocked {
            reason,
            detail: detail.to_owned(),
        };
        let transient = |reason, detail: &str| ConnectionAttemptError::Transient {
            reason,
            detail: detail.to_owned(),
        };
        let own = self.to_string();
        match self {
            Self::AuthInvalid { .. } => blocked(
                Blocked::Authentication,
                "The environment credential is invalid.",
            ),
            Self::ScopeRequired { .. } | Self::Forbidden { .. } => blocked(
                Blocked::Permission,
                "The environment credential does not grant the required access.",
            ),
            Self::RequestInvalid { .. } => blocked(
                Blocked::Configuration,
                "The environment rejected the authentication request.",
            ),
            Self::NotFound { .. } => blocked(
                Blocked::Configuration,
                "The environment endpoint could not be found.",
            ),
            Self::Internal { .. } => transient(
                Transient::RemoteUnavailable,
                "The environment could not authorize the connection.",
            ),
            Self::Timeout { .. } => transient(Transient::Timeout, &own),
            Self::Fetch { .. } => transient(Transient::Network, &own),
            Self::ApprovalPending => transient(Transient::ApprovalPending, &own),
            Self::PullRequest { .. }
            | Self::CloudSpeech { .. }
            | Self::InvalidJson { .. }
            | Self::UndeclaredStatus { .. } => transient(Transient::RemoteUnavailable, &own),
        }
    }
}

/// `CloudSpeechError.message`.
fn cloud_speech_message(provider: &str, reason: &str) -> String {
    let name = match provider {
        "openai" => "OpenAI",
        "xai" => "xAI",
        _ => "OpenRouter",
    };
    match reason {
        "missing-key" => format!("Add your {name} API key in Settings → Voice."),
        "key-changed" => {
            format!("The {name} key changed before your recording was sent. Try again.")
        }
        "unreadable-key" => format!(
            "Couldn’t read the {name} API key. Unlock the vault on the selected environment or update the key in Settings → Voice. No audio was sent to {name}."
        ),
        "rejected-key" => format!(
            "{name} rejected this API key. Check its permissions and billing in Settings → Voice."
        ),
        "rate-limit" => {
            format!("{name} reached a usage limit. Check the account's quota or try again later.")
        }
        "model-unavailable" => format!(
            "The chosen model isn’t available on {name}. Choose another model in Settings → Voice."
        ),
        _ => format!("{name} couldn’t transcribe this recording. Try again later."),
    }
}

/// Requests to one environment with its bearer token.
#[derive(Clone, Debug)]
pub struct EnvironmentHttp {
    client: reqwest::Client,
    endpoint: Endpoint,
    token: AccessToken,
    runtime: Handle,
}

/// A future whose sockets and timers belong to `runtime`, whoever polls it. A window has an
/// executor of its own, where tokio would panic for want of a runtime.
struct OnRuntime<F> {
    runtime: Handle,
    future: Pin<Box<F>>,
}

impl<F: Future> Future for OnRuntime<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let _entered = this.runtime.enter();
        this.future.as_mut().poll(cx)
    }
}

impl EnvironmentHttp {
    /// Call it on the runtime that runs the connection.
    pub(super) fn new(client: reqwest::Client, endpoint: Endpoint, token: AccessToken) -> Self {
        Self {
            client,
            endpoint,
            token,
            runtime: Handle::current(),
        }
    }

    fn within<F: Future>(
        &self,
        timeout: Duration,
        exchange: F,
    ) -> OnRuntime<impl Future<Output = Result<F::Output, Elapsed>> + use<F>> {
        OnRuntime {
            runtime: self.runtime.clone(),
            future: Box::pin(async move { tokio::time::timeout(timeout, exchange).await }),
        }
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        authorized: bool,
        timeout: Duration,
    ) -> Result<Value, HttpError> {
        let shown = url.to_string();
        let mut request = self.client.request(method, url);
        if authorized {
            request = request.bearer_auth(self.token.expose()).header(
                ORCHESTRATION_PROTOCOL_HEADER,
                ORCHESTRATION_PROTOCOL_VERSION_TEXT,
            );
        }
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        self.exchange(request, shown, timeout).await
    }

    async fn exchange(
        &self,
        request: reqwest::RequestBuilder,
        shown: String,
        timeout: Duration,
    ) -> Result<Value, HttpError> {
        let exchange = async {
            let response = request.send().await?;
            let status = response.status();
            Ok::<_, reqwest::Error>((status, response.bytes().await?))
        };
        let (status, body) = self
            .within(timeout, exchange)
            .await
            .map_err(|_| HttpError::Timeout {
                url: shown.clone(),
                timeout_ms: timeout.as_millis(),
            })?
            .map_err(|error| HttpError::Fetch {
                url: shown.clone(),
                cause: root_cause(&error.without_url()),
            })?;
        // A route that only does something answers without a body.
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        let json = serde_json::from_slice::<Value>(&body);
        if status.is_success() {
            return json.map_err(|_| HttpError::InvalidJson { url: shown });
        }
        Err(json.ok().as_ref().and_then(HttpError::declared).unwrap_or(
            HttpError::UndeclaredStatus {
                url: shown,
                status: status.as_u16(),
            },
        ))
    }

    /// A GET on an authenticated route, such as a snapshot or a history page.
    pub async fn get(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Value, HttpError> {
        let mut url = self.endpoint.url(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.send(Method::GET, url, None, true, timeout).await
    }

    /// A POST of JSON on an authenticated route, such as the diff of a pull request.
    pub async fn post(
        &self,
        segments: &[&str],
        body: &Value,
        timeout: Duration,
    ) -> Result<Value, HttpError> {
        let url = self.endpoint.url(segments);
        self.send(Method::POST, url, Some(body), true, timeout)
            .await
    }

    /// A POST of raw bytes on an authenticated route, such as a recording to transcribe.
    pub async fn post_bytes(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        bytes: Vec<u8>,
        timeout: Duration,
    ) -> Result<Value, HttpError> {
        let mut url = self.endpoint.url(segments);
        let shown = url.to_string();
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let request = self
            .client
            .post(url)
            .bearer_auth(self.token.expose())
            .header(
                ORCHESTRATION_PROTOCOL_HEADER,
                ORCHESTRATION_PROTOCOL_VERSION_TEXT,
            )
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes);
        Self::exchange(request, shown, timeout).await
    }

    /// An authenticated request to a route that words its own failures, such as the plugins': the
    /// status with whatever JSON came back.
    pub async fn answered(
        &self,
        post: bool,
        segments: &[&str],
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), HttpError> {
        let url = self.endpoint.url(segments);
        let shown = url.to_string();
        let method = if post { Method::POST } else { Method::GET };
        let mut request = self
            .client
            .request(method, url)
            .bearer_auth(self.token.expose())
            .header(
                ORCHESTRATION_PROTOCOL_HEADER,
                ORCHESTRATION_PROTOCOL_VERSION_TEXT,
            );
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let exchange = async {
            let response = request.send().await?;
            let status = response.status().as_u16();
            Ok::<_, reqwest::Error>((status, response.bytes().await?))
        };
        let (status, body) = self
            .within(timeout, exchange)
            .await
            .map_err(|_| HttpError::Timeout {
                url: shown.clone(),
                timeout_ms: timeout.as_millis(),
            })?
            .map_err(|error| HttpError::Fetch {
                url: shown,
                cause: root_cause(&error.without_url()),
            })?;
        Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }

    /// `bootstrapRemoteBearerSession`: trades a one-time pairing code for a session.
    pub(super) async fn redeem(
        &self,
        code: &str,
        client_label: &str,
    ) -> Result<AccessToken, HttpError> {
        let url = self.endpoint.url(&["oauth", "token"]);
        let shown = url.to_string();
        let request = self.client.post(url).form(&[
            (
                "grant_type",
                "urn:ietf:params:oauth:grant-type:token-exchange",
            ),
            ("subject_token", code),
            (
                "subject_token_type",
                "urn:t3:params:oauth:token-type:environment-bootstrap",
            ),
            (
                "requested_token_type",
                "urn:ietf:params:oauth:token-type:access_token",
            ),
            ("client_label", client_label),
            ("client_device_type", "desktop"),
        ]);
        let answer = self
            .exchange(request, shown.clone(), REQUEST_TIMEOUT)
            .await?;
        answer
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|token| !token.trim().is_empty())
            .map(AccessToken::new)
            .ok_or(HttpError::InvalidJson { url: shown })
    }

    /// The whole address of a `relativeUrl` the server signed; `None` for anything else.
    pub fn asset_address(&self, relative_url: &str) -> Option<reqwest::Url> {
        let assets = self.endpoint.url(&["api", "assets"]).to_string();
        let url = self.endpoint.url(&[]).join(relative_url).ok()?;
        url.as_str()
            .starts_with(&format!("{assets}/"))
            .then_some(url)
    }

    /// Reads a file behind the signed `relativeUrl` of `assets.createUrl`. That URL is the
    /// credential, so no token goes with it and no error names it.
    pub async fn asset(
        &self,
        relative_url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, HttpError> {
        let shown = self.endpoint.url(&["api", "assets"]).to_string();
        let failed = |cause: String| HttpError::Fetch {
            url: shown.clone(),
            cause,
        };
        let url = self
            .asset_address(relative_url)
            .ok_or_else(|| failed("not an asset URL".to_owned()))?;
        let read = async {
            let mut response = self.client.get(url).send().await?;
            let status = response.status();
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if body.len() + chunk.len() > max_bytes {
                    return Ok((status, None));
                }
                body.extend_from_slice(&chunk);
            }
            Ok::<_, reqwest::Error>((status, Some(body)))
        };
        let (status, body) = self
            .within(timeout, read)
            .await
            .map_err(|_| HttpError::Timeout {
                url: shown.clone(),
                timeout_ms: timeout.as_millis(),
            })?
            .map_err(|error| failed(root_cause(&error.without_url())))?;
        if !status.is_success() {
            return Err(HttpError::UndeclaredStatus {
                url: shown.clone(),
                status: status.as_u16(),
            });
        }
        body.ok_or_else(|| failed("the file is too large".to_owned()))
    }

    /// Reads a picture at a public https address the server named, such as an account's avatar.
    /// No token goes with it and no error names it.
    pub async fn picture(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, HttpError> {
        let shown = "picture".to_owned();
        let failed = |cause: String| HttpError::Fetch {
            url: shown.clone(),
            cause,
        };
        if !url.starts_with("https://") {
            return Err(failed("not an https address".to_owned()));
        }
        let read = async {
            let mut response = self.client.get(url).send().await?;
            let status = response.status();
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if body.len() + chunk.len() > max_bytes {
                    return Ok((status, None));
                }
                body.extend_from_slice(&chunk);
            }
            Ok::<_, reqwest::Error>((status, Some(body)))
        };
        let (status, body) = self
            .within(timeout, read)
            .await
            .map_err(|_| HttpError::Timeout {
                url: shown.clone(),
                timeout_ms: timeout.as_millis(),
            })?
            .map_err(|error| failed(root_cause(&error.without_url())))?;
        if !status.is_success() {
            return Err(HttpError::UndeclaredStatus {
                url: shown.clone(),
                status: status.as_u16(),
            });
        }
        body.ok_or_else(|| failed("the file is too large".to_owned()))
    }

    /// Sends a file to a path the server issued. The path is its own credential, so no token goes
    /// along, and an error names only the endpoint.
    pub async fn upload(
        &self,
        relative_url: &str,
        content_type: &str,
        bytes: Vec<u8>,
        timeout: Duration,
    ) -> Result<(), HttpError> {
        let shown = self
            .endpoint
            .url(&["api", "attachments", "upload"])
            .to_string();
        let segments: Vec<&str> = relative_url
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        let request = self
            .client
            .post(self.endpoint.url(&segments))
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(bytes);
        let exchange = async { request.send().await };
        let response = self
            .within(timeout, exchange)
            .await
            .map_err(|_| HttpError::Timeout {
                url: shown.clone(),
                timeout_ms: timeout.as_millis(),
            })?
            .map_err(|error| HttpError::Fetch {
                url: shown.clone(),
                cause: root_cause(&error.without_url()),
            })?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(HttpError::UndeclaredStatus {
                url: shown,
                status: response.status().as_u16(),
            })
        }
    }

    /// A request on a stream route, which a media ticket opens. Returns the status and at most
    /// `max_bytes` of the answer; an error names the route without its query.
    pub(super) async fn media(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<(String, Vec<u8>)>,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), HttpError> {
        let mut url = self.endpoint.url(segments);
        let shown = url.to_string();
        let ticket = self.media_ticket().await?;
        url.query_pairs_mut()
            .extend_pairs(query)
            .append_pair("wsTicket", &ticket);
        let mut request = self.client.request(method, url);
        if let Some((content_type, bytes)) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .body(bytes);
        }
        let failed = |cause: String| HttpError::Fetch {
            url: shown.clone(),
            cause,
        };
        let exchange = async {
            let mut response = request.send().await?;
            let status = response.status().as_u16();
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if body.len() + chunk.len() > max_bytes {
                    return Ok((status, None));
                }
                body.extend_from_slice(&chunk);
            }
            Ok::<_, reqwest::Error>((status, Some(body)))
        };
        let (status, body) = self
            .within(timeout, exchange)
            .await
            .map_err(|_| HttpError::Timeout {
                url: shown.clone(),
                timeout_ms: timeout.as_millis(),
            })?
            .map_err(|error| failed(root_cause(&error.without_url())))?;
        let body = body.ok_or_else(|| failed("the file is too large".to_owned()))?;
        Ok((status, body))
    }

    /// The answer of a stream route that goes on for as long as it is read. An error names the
    /// route without its query.
    pub(super) async fn media_stream(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<reqwest::Response, HttpError> {
        let mut url = self.endpoint.url(segments);
        let shown = url.to_string();
        let ticket = self.media_ticket().await?;
        url.query_pairs_mut()
            .extend_pairs(query)
            .append_pair("wsTicket", &ticket);
        let response = self
            .within(REQUEST_TIMEOUT, self.client.get(url).send())
            .await
            .map_err(|_| HttpError::Timeout {
                url: shown.clone(),
                timeout_ms: REQUEST_TIMEOUT.as_millis(),
            })?
            .map_err(|error| HttpError::Fetch {
                url: shown.clone(),
                cause: root_cause(&error.without_url()),
            })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        Err(HttpError::UndeclaredStatus {
            url: shown,
            status: status.as_u16(),
        })
    }

    async fn descriptor_within(&self, timeout: Duration) -> Result<Value, HttpError> {
        let url = self.endpoint.url(&[".well-known", "t3", "environment"]);
        self.send(Method::GET, url, None, false, timeout).await
    }

    /// `fetchRemoteEnvironmentDescriptor`; public, so it sends no credential.
    pub async fn descriptor(&self) -> Result<Value, HttpError> {
        let nearby = crate::supervisor::reducer::answers_quickly(Some(self.endpoint.route));
        self.descriptor_within(if nearby {
            NEARBY_DESCRIPTOR_TIMEOUT
        } else {
            REQUEST_TIMEOUT
        })
        .await
    }

    /// `checkHost`: whether the expected environment answers a fresh request.
    pub(super) async fn host_answers(&self, environment_id: &str) -> bool {
        self.descriptor_within(HOST_CHECK_TIMEOUT)
            .await
            .is_ok_and(|descriptor| {
                descriptor.get("environmentId").and_then(Value::as_str) == Some(environment_id)
            })
    }

    /// `mintMediaTicket`: a short-lived ticket for the stream of a browser tab or a device. It is
    /// a credential, so it must not reach a log or an error.
    pub(super) async fn media_ticket(&self) -> Result<String, HttpError> {
        let url = self
            .endpoint
            .url(&["api", "auth", "websocket-ticket", "media"]);
        let shown = url.to_string();
        let issued = self
            .send(Method::POST, url, None, true, REQUEST_TIMEOUT)
            .await?;
        issued
            .get("ticket")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|ticket| !ticket.is_empty())
            .map(str::to_owned)
            .ok_or(HttpError::InvalidJson { url: shown })
    }

    pub(super) fn socket_path(&self, segments: &[&str]) -> Url {
        self.endpoint.socket_path(segments)
    }

    /// `resolveRemoteWebSocketConnectionUrl`: trades the bearer token for a short-lived ticket.
    /// A server that predates ticket audiences answers 404 without a body for the first path.
    pub(super) async fn socket_url(&self) -> Result<Url, HttpError> {
        let issue = |segments: &'static [&'static str]| {
            self.send(
                Method::POST,
                self.endpoint.url(segments),
                None,
                true,
                REQUEST_TIMEOUT,
            )
        };
        let issued = match issue(&["api", "auth", "websocket-ticket", "rpc"]).await {
            Err(HttpError::UndeclaredStatus { status: 404, .. }) => {
                issue(&["api", "auth", "websocket-ticket"]).await
            }
            other => other,
        }?;
        issued
            .get("ticket")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|ticket| !ticket.is_empty())
            .map(|ticket| self.endpoint.socket_url(ticket))
            .ok_or_else(|| HttpError::InvalidJson {
                url: self
                    .endpoint
                    .url(&["api", "auth", "websocket-ticket", "rpc"])
                    .to_string(),
            })
    }
}

/// reqwest's own text only says "error sending request"; the innermost source says why.
fn root_cause(error: &reqwest::Error) -> String {
    let mut current: &dyn std::error::Error = error;
    while let Some(source) = current.source() {
        current = source;
    }
    current.to_string()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn declared_errors_keep_their_message_and_map_to_the_attempts_own() {
        use ConnectionBlockedReason as Blocked;
        let cases = [
            (
                json!({"_tag": "EnvironmentAuthInvalidError", "reason": "invalid_credential"}),
                "The environment rejected this client's credentials (invalid_credential).",
                Blocked::Authentication,
                "The environment credential is invalid.",
            ),
            (
                json!({"_tag": "EnvironmentScopeRequiredError", "requiredScope": "orchestration:read"}),
                "This request needs the orchestration:read scope, which this client does not have.",
                Blocked::Permission,
                "The environment credential does not grant the required access.",
            ),
            (
                json!({"_tag": "EnvironmentResourceNotFoundError", "reason": "thread_not_found"}),
                "The environment could not find what this request named (thread_not_found).",
                Blocked::Configuration,
                "The environment endpoint could not be found.",
            ),
        ];
        for (body, message, reason, detail) in cases {
            let error = HttpError::declared(&body).unwrap();
            assert_eq!(error.to_string(), message);
            let detail = detail.to_owned();
            assert_eq!(
                error.into_attempt_error(),
                ConnectionAttemptError::Blocked { reason, detail }
            );
        }
        assert_eq!(HttpError::declared(&json!({"_tag": "Other"})), None);
    }

    /// Waits for `future` on this thread, which no runtime has entered.
    fn wait<F: Future>(future: F) -> F::Output {
        struct Wake(std::thread::Thread);
        impl std::task::Wake for Wake {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = std::sync::Arc::new(Wake(std::thread::current())).into();
        let mut future = std::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut Context::from_waker(&waker)) {
                Poll::Ready(output) => return output,
                Poll::Pending => std::thread::park(),
            }
        }
    }

    #[test]
    fn a_window_can_wait_for_a_request_on_its_own_thread() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let http = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move {
                while let Ok((mut peer, _)) = listener.accept().await {
                    let _ = peer.read(&mut [0; 4096]).await;
                    let answer = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 11\r\n\r\n{\"ok\":true}";
                    let _ = peer.write_all(answer.as_bytes()).await;
                }
            });
            EnvironmentHttp::new(
                reqwest::Client::builder().no_proxy().build().unwrap(),
                Endpoint::parse(&address).unwrap(),
                AccessToken::new("token"),
            )
        });
        let limit = Duration::from_secs(10);
        let ok = json!({ "ok": true });
        let route = ["api", "m3-plugins"];
        assert_eq!(wait(http.get(&route, &[], limit)), Ok(ok.clone()));
        assert_eq!(
            wait(http.answered(false, &route, None, limit)),
            Ok((200, ok))
        );
        let icon = wait(http.asset("/api/assets/icon", 1024, limit));
        assert_eq!(icon, Ok(b"{\"ok\":true}".to_vec()));
        let sent = wait(http.upload("/api/attachments/upload/1", "text/plain", vec![1], limit));
        assert_eq!(sent, Ok(()));
    }
}
