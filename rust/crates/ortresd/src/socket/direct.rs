//! `/ws` with no Node behind ortresd (#1454): what the route in `apps/server/src/ws.ts` decides
//! before it takes a socket, in the same order, and the session on the socket after that.
//!
//! What only Node could answer fails at once, so that no client waits for it.

mod access;
mod optional_fields;

use std::fmt::Display;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode, header};
use futures::{FutureExt as _, Sink, Stream};
use ortres_protocol::frame::{
    COMPRESS_FRAME_MIN_BYTES, FRAME_COMPRESSION_QUERY_ALIASES, FRAME_COMPRESSION_QUERY_PARAM,
    FRAME_PARTS_QUERY_PARAM, compress_frame, decode_frame,
};
use ortres_protocol::message::error_defect;
use ortres_protocol::{Exit, Failure, FromServer, RequestId, Router, Session, encode_frames};
use ortres_shared::js_text::js_trim;
use reqwest::Url;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio::time::{Instant, MissedTickBehavior, interval_at};

use super::Calls;
use crate::agent_sessions::SettingsSource;
use crate::auth::environment_auth::{
    AuthenticateError, EnvironmentAuth, server_auth_credential_reason,
    server_auth_dpop_failure_reason,
};
use crate::auth::node_request::node_request;
use crate::auth::owner::{Answering, sign_in};
use crate::auth::session_store::AuthWebSocketTicketUse;
use crate::auth_transport_security::{
    RemoteTransportPolicy, RequestTransportKind, TransportRequest, classify_request_transport,
    transport_allowed_by_policy,
};
use crate::device_eas_account::DEVICE_EAS_ACCOUNT;
use crate::device_simlock_identity::DEVICE_SIMLOCK_IDENTITY;
use crate::environment::server_environment::ORCHESTRATION_PROTOCOL_VERSION;
use crate::methods;
use crate::peer::rpc::SessionClient;
use crate::proxy::{AppState, status};
use crate::request_url::request_url;
use crate::rpc_call_scopes::missing_scope;
use crate::rpc_log::{self, Outcome};
use crate::server_get_thread_inference_stop;
use crate::server_list_text_generator_models::LIST_TEXT_GENERATOR_MODELS;
use crate::server_settings::SettingsClient;
use crate::server_settings::{OwnerRead, under_policy};
use crate::settings_secret_value::is_secret_reference;
use crate::socket_e2ee::{self, ClientSocket, MAX_FRAME_BYTES, ServerIdentity, text_of};
use crate::vcs_branch::{self, VcsState};
use crate::without_node::inference_access::STOPS;

/// `SOCKET_HEARTBEAT_INTERVAL`.
const HEARTBEAT: Duration = Duration::from_secs(20);
const REFRESH_BRANCH: &str = "vcs.refreshBranch";
const INFERENCE_STOP: &str = "server.getThreadInferenceStop";

pub(super) async fn handle(
    state: Arc<AppState>,
    peer: SocketAddr,
    parts: Parts,
    upgrade: WebSocketUpgrade,
) -> Response<Body> {
    let sign_in = sign_in();
    let identity = socket_e2ee::server_identity();
    let admitted = match admit(&sign_in, &state.settings, identity, peer, &parts).await {
        Ok(admitted) => admitted,
        Err(refusal) => return *refusal,
    };
    let router = client_router(&state, &admitted.client, admitted.settings_client);
    let router = access::routes(router, &admitted.client, &admitted.auth);
    admitted.open(&parts, upgrade, router).await
}

/// The methods of a client, but for `subscribeAuthAccess` from this process's own sign-in.
pub fn client_router(
    state: &AppState,
    client: &SessionClient,
    settings_client: SettingsClient,
) -> Router {
    let router = super::client_router(state, client, settings_client);
    inference_stop(refresh_branch(router, client, state.vcs.clone()), client)
}

/// Beside Node its gateway stops the replies, and only it knows which.
fn inference_stop(router: Router, client: &SessionClient) -> Router {
    let scopes = Arc::clone(&client.scopes);
    router.unary(INFERENCE_STOP, move |payload, _| {
        let allowed = methods::require_scope(&scopes, "orchestration:read");
        async move {
            allowed?;
            Ok(server_get_thread_inference_stop::handler(&payload, &STOPS).await)
        }
        .boxed()
    })
}

fn names_a_thread(payload: &Value) -> bool {
    payload["threadId"]
        .as_str()
        .is_some_and(|id| !js_trim(id).is_empty())
}

/// `vcs.refreshBranch`, which beside Node is always Node's.
fn refresh_branch(router: Router, client: &SessionClient, vcs: Arc<VcsState>) -> Router {
    let scopes = Arc::clone(&client.scopes);
    router.unary(REFRESH_BRANCH, move |payload, _| {
        let cwd = methods::require_scope(&scopes, "orchestration:read").and_then(|()| {
            let cwd = payload["cwd"].as_str().map(str::to_owned);
            cwd.ok_or_else(methods::hand_back)
        });
        let vcs = Arc::clone(&vcs);
        async move {
            vcs_branch::refresh_branch(vcs, cwd?).await?;
            Ok(Value::Null)
        }
        .boxed()
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Encryption {
    Off,
    Prefer,
    Require,
}

/// The settings that decide who may connect.
struct Rules {
    transport: RemoteTransportPolicy,
    encryption: Encryption,
}

impl Rules {
    const DEFAULT: Self = Self {
        transport: RemoteTransportPolicy::Any,
        encryption: Encryption::Off,
    };

    /// `None` when they are not known, which must not let anyone in.
    fn read(source: &SettingsSource, owner: Option<OwnerRead>) -> Option<Self> {
        if source.managed_policy {
            return None;
        }
        let settings: Map<String, Value> = match owner {
            Some(owner) => owner(&source.path)?.as_object()?.clone(),
            None => match std::fs::read(&source.path) {
                Ok(raw) => serde_json::from_slice(&raw).ok()?,
                Err(error) if error.kind() == ErrorKind::NotFound => return Some(Self::DEFAULT),
                Err(_) => return None,
            },
        };
        Some(Self {
            transport: match settings.get("remoteTransportPolicy") {
                None => Self::DEFAULT.transport,
                Some(policy) => RemoteTransportPolicy::parse(policy.as_str()?)?,
            },
            encryption: match settings.get("e2eeMode").map(Value::as_str) {
                None => Self::DEFAULT.encryption,
                Some(Some("off")) => Encryption::Off,
                Some(Some("prefer")) => Encryption::Prefer,
                Some(Some("require")) => Encryption::Require,
                Some(_) => return None,
            },
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod rules_tests {
    use super::*;

    #[test]
    fn takes_the_rules_of_a_policy_over_the_file() {
        let folder = tempfile::tempdir().unwrap();
        let source = SettingsSource {
            path: folder.path().join("settings.json"),
            managed_policy: false,
        };
        std::fs::write(&source.path, r#"{"e2eeMode":"off"}"#).unwrap();
        let locked: OwnerRead = |_| {
            Some(json!({ "e2eeMode": "require", "remoteTransportPolicy": "private-e2ee-only" }))
        };

        let rules = Rules::read(&source, Some(locked)).unwrap();
        assert!(rules.encryption == Encryption::Require);
        assert!(rules.transport != Rules::DEFAULT.transport);
        // Settings that cannot be read let nobody in, whatever the file says.
        assert!(Rules::read(&source, Some(|_| None)).is_none());
    }
}

type Refusal = Box<Response<Body>>;

fn refuse(code: StatusCode, body: &Value) -> Refusal {
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = code;
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Box::new(response)
}

pub fn refused_credential(error: &AuthenticateError) -> Refusal {
    let trace_id = uuid::Uuid::new_v4().simple().to_string();
    match error {
        AuthenticateError::Credential(error) => {
            let mut body = json!({
                "_tag": "EnvironmentAuthInvalidError",
                "code": "auth_invalid",
                "reason": server_auth_credential_reason(error),
                "traceId": trace_id,
            });
            if let Some(reason) = server_auth_dpop_failure_reason(error) {
                body["dpopFailureReason"] = json!(reason);
            }
            refuse(StatusCode::UNAUTHORIZED, &body)
        }
        AuthenticateError::Internal(error) => {
            // Only the tag: a cause can quote what it failed on.
            tracing::error!(error = error.tag(), "could not sign a socket in");
            let body = json!({
                "_tag": "EnvironmentInternalError",
                "code": "internal_error",
                "reason": "internal_error",
                "traceId": trace_id,
            });
            refuse(StatusCode::INTERNAL_SERVER_ERROR, &body)
        }
    }
}

/// The first protocol that a client offers, which Node's sockets settle on.
pub fn choose_protocol(headers: &HeaderMap, upgrade: WebSocketUpgrade) -> WebSocketUpgrade {
    let offered = headers.get(header::SEC_WEBSOCKET_PROTOCOL);
    let first = offered
        .and_then(|offered| offered.to_str().ok()?.split(',').next())
        .map(|first| first.trim().to_owned())
        .filter(|first| !first.is_empty());
    match first {
        Some(first) => upgrade.protocols([first]),
        None => upgrade,
    }
}

/// `URLSearchParams.get`.
fn parameter(url: &Url, name: &str) -> Option<String> {
    let mut pairs = url.query_pairs();
    pairs
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// A client that may connect. No `Debug`: it holds the key of this server.
struct Admitted {
    auth: EnvironmentAuth,
    client: SessionClient,
    session_id: String,
    proof_key_thumbprint: Option<String>,
    /// What to encrypt the socket with, when the client asked for that.
    identity: Option<ServerIdentity>,
    split_frames: bool,
    compressed_frames: bool,
    settings_client: SettingsClient,
}

/// `identity` is only awaited for a client that may encrypt.
async fn admit(
    sign_in: &Answering,
    settings: &SettingsSource,
    identity: impl Future<Output = Option<ServerIdentity>>,
    peer: SocketAddr,
    parts: &Parts,
) -> Result<Admitted, Refusal> {
    // `x-forwarded-proto` says so when ortresd ended TLS (mtls_server.rs).
    let request = node_request(parts, peer.ip(), false)
        .map_err(|_| Box::new(status(StatusCode::BAD_REQUEST)))?;
    let version = ORCHESTRATION_PROTOCOL_VERSION.to_string();
    let url = request_url(&request)
        .filter(|url| parameter(url, "orchestrationProtocol").as_ref() == Some(&version));
    let Some(url) = url else {
        let body = json!({
            "code": "orchestration_protocol_incompatible",
            "message": format!(
                "Update this client to one that supports orchestration protocol {version}."
            ),
            "orchestrationProtocolVersion": ORCHESTRATION_PROTOCOL_VERSION,
        });
        return Err(refuse(StatusCode::UPGRADE_REQUIRED, &body));
    };

    let address = request
        .pointer("/source/remoteAddress")
        .and_then(Value::as_str);
    let transport =
        classify_request_transport(&TransportRequest::from_headers(address, &parts.headers));
    let is_local = transport == RequestTransportKind::Loopback;
    let encrypts = parameter(&url, "e2ee").as_deref() == Some("1");
    let rules = match Rules::read(settings, under_policy()) {
        Some(rules) => rules,
        // No setting refuses this machine a socket in the clear.
        None if is_local && !encrypts => Rules::DEFAULT,
        None => return Err(Box::new(status(StatusCode::SERVICE_UNAVAILABLE))),
    };
    if !transport_allowed_by_policy(transport, rules.transport) {
        let body = json!({
            "code": "REMOTE_TRANSPORT_NOT_ALLOWED",
            "message": "This host only accepts remote connections over private end-to-end-encrypted transports (Tailscale or SSH). Connect over one of those, or change the policy on the host.",
            "transport": transport.as_str(),
        });
        return Err(refuse(StatusCode::FORBIDDEN, &body));
    }
    let identity = if encrypts && rules.encryption != Encryption::Off {
        identity.await
    } else {
        None
    };
    // Going on in the clear would defeat the key that the client knows this server by.
    if encrypts && identity.is_none() {
        let body = json!({
            "code": "E2EE_NOT_SUPPORTED",
            "message": "This host does not offer end-to-end encryption. Re-pair the environment from its host if you trust this change.",
        });
        return Err(refuse(StatusCode::FORBIDDEN, &body));
    }
    if !encrypts && rules.encryption == Encryption::Require && !is_local {
        let body = json!({
            "code": "E2EE_REQUIRED",
            "message": "This host requires end-to-end encryption for remote connections. Update Ortres on this device to a release with E2EE support.",
        });
        return Err(refuse(StatusCode::FORBIDDEN, &body));
    }

    let Answering::Ortresd(routes) = sign_in else {
        return Err(Box::new(status(StatusCode::SERVICE_UNAVAILABLE)));
    };
    let auth = routes.auth().clone();
    let session = auth
        .authenticate_web_socket_upgrade(&request, AuthWebSocketTicketUse::Rpc)
        .await
        .map_err(|error| refused_credential(&error))?;
    Ok(Admitted {
        auth,
        client: SessionClient {
            scopes: Arc::new(session.scopes),
            id: Some(session.session_id.clone()),
        },
        session_id: session.session_id,
        proof_key_thumbprint: session.proof_key_thumbprint,
        identity,
        split_frames: url
            .query_pairs()
            .any(|(name, _)| name == FRAME_PARTS_QUERY_PARAM),
        compressed_frames: url.query_pairs().any(|(name, value)| {
            let name = name.as_ref();
            let asked = name == FRAME_COMPRESSION_QUERY_PARAM
                || FRAME_COMPRESSION_QUERY_ALIASES.contains(&name);
            asked
                && matches!(
                    value.as_ref(),
                    "" | "1" | "true" | "yes" | "on" | "gzip" | "deflate"
                )
        }),
        settings_client: SettingsClient::from_query(parts.uri.query().unwrap_or_default()),
    })
}

/// Counts one live socket on the session until it is dropped.
struct Connected {
    _held: oneshot::Sender<()>,
}

impl Connected {
    async fn count(auth: EnvironmentAuth, session_id: String) -> Self {
        let (counted, is_counted) = oneshot::channel::<()>();
        let (held, released) = oneshot::channel::<()>();
        // One task, so that a client who leaves at once is not taken back before it is counted.
        tokio::spawn(async move {
            auth.sessions().mark_connected(&session_id).await;
            let _ = counted.send(());
            let _ = released.await;
            auth.sessions().mark_disconnected(&session_id).await;
        });
        let _ = is_counted.await;
        Self { _held: held }
    }
}

impl Admitted {
    async fn open(
        self,
        parts: &Parts,
        upgrade: WebSocketUpgrade,
        router: Router,
    ) -> Response<Body> {
        let connected = Connected::count(self.auth.clone(), self.session_id.clone()).await;
        choose_protocol(&parts.headers, upgrade)
            .max_message_size(MAX_FRAME_BYTES)
            .max_frame_size(MAX_FRAME_BYTES)
            .on_upgrade(move |socket| async move {
                self.serve(socket, router).await;
                drop(connected);
            })
    }

    async fn serve(self, socket: WebSocket, router: Router) {
        let mut client = match &self.identity {
            None => ClientSocket::plain(socket),
            Some(identity) => {
                let Some(client) = ClientSocket::encrypted(socket, identity).await else {
                    return;
                };
                client
            }
        };
        let sessions = self.auth.sessions();
        tokio::select! {
            // First, as a client that is no longer welcome gets nothing more.
            biased;
            invalid = sessions.await_invalidation(
                &self.session_id,
                self.proof_key_thumbprint.as_deref(),
            ) => {
                if let Err(error) = invalid {
                    tracing::error!(error = error.tag(), "could not check a socket's session");
                }
            }
            () = converse(
                &mut client,
                &self.client.scopes,
                router,
                self.split_frames,
                self.compressed_frames,
            ) => {}
        }
        client.end().await;
    }
}

/// Answers the client until it leaves or breaks the protocol.
async fn converse<S, E>(
    client: &mut ClientSocket<S>,
    scopes: &[String],
    router: Router,
    split_frames: bool,
    compressed_frames: bool,
) where
    S: Stream<Item = Result<Message, E>> + Sink<Message> + Unpin,
    E: Display,
{
    let router = Arc::new(router);
    let mut session = Session::new(Arc::clone(&router), Vec::new());
    let mut calls = Calls {
        routed: Some(router),
        ..Calls::default()
    };
    let mut heartbeat = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let replies = tokio::select! {
            message = client.recv() => match message {
                None | Some(Message::Close(_)) => return,
                Some(Message::Text(text)) => take(&text, &mut session, scopes, &mut calls),
                Some(Message::Binary(bytes)) => {
                    take(&text_of(bytes.into()), &mut session, scopes, &mut calls)
                }
                Some(Message::Ping(_) | Message::Pong(_)) => continue,
            },
            reply = session.next() => vec![reply],
            _ = heartbeat.tick() => vec![FromServer::Pong],
        };
        for mut reply in replies {
            calls.log(&reply);
            if let Some(id) = methods::deferred_request(&reply) {
                reply = failed(id.clone(), without_node());
            }
            let frames = encode_frames(&reply, split_frames);
            // The values are not needed while the text goes out.
            drop(reply);
            for frame in frames {
                let frame = if compressed_frames && frame.len() >= COMPRESS_FRAME_MIN_BYTES {
                    let source = frame.clone();
                    match tokio::task::spawn_blocking(move || compress_frame(&source)).await {
                        Ok(compressed) => compressed,
                        Err(_) => frame,
                    }
                } else {
                    frame
                };
                if client.send(Message::Text(frame.into())).await.is_err() {
                    return;
                }
            }
        }
    }
}

fn failed(request_id: RequestId, failure: Failure) -> FromServer {
    let exit = match failure {
        Failure::Fail(error) => Exit::fail(error),
        Failure::Die(defect) => Exit::die(defect),
    };
    FromServer::Exit { request_id, exit }
}

/// The answer where a method ported to Rust would leave the request to Node.
fn without_node() -> Failure {
    let message = "This server runs without Node and cannot answer this request yet.";
    Failure::Die(error_defect("Error", message))
}

/// Starts the requests in one frame and returns what is answered at once.
fn take(
    text: &str,
    session: &mut Session,
    scopes: &[String],
    calls: &mut Calls,
) -> Vec<FromServer> {
    let mut messages = match decode_frame(text) {
        Ok(messages) => messages,
        // The text differs from that of V8, which clients only show.
        Err(error) => {
            let defect = error_defect("SyntaxError", &error.to_string());
            return vec![FromServer::Defect(defect)];
        }
    };
    if text.contains("null") {
        messages.iter_mut().for_each(optional_fields::drop_nulls);
    }
    let mut replies = Vec::new();
    for message in messages {
        // Before anything is said about what this server can do.
        if let Some((id, missing)) = lacks_scope(&message, scopes) {
            calls.start(&message);
            let refused = failed(id, missing);
            // An answer to a notification is only logged.
            if message["isNotification"] == true {
                calls.log(&refused);
            } else {
                replies.push(refused);
            }
        } else if is_answered(&message, session) {
            calls.start(&message);
            replies.extend(session.handle_owned(message));
        } else {
            replies.extend(refuse_request(&message, calls));
        }
    }
    replies
}

/// Everything but a request that no handler here takes. A request without an id never runs.
pub fn is_answered(message: &Value, session: &Session) -> bool {
    if message["_tag"] != "Request" {
        return true;
    }
    if message["tag"] == REFRESH_BRANCH && methods::is_valid_vcs_status_input(&message["payload"]) {
        return true;
    }
    if message["tag"] == INFERENCE_STOP && names_a_thread(&message["payload"]) {
        return true;
    }
    if message["isNotification"] == true {
        let mut request = message.clone();
        request["isNotification"] = json!(false);
        return methods::is_local(&request, session);
    }
    if methods::is_local(message, session) || names_a_secret(message, session) {
        return true;
    }
    message.get("id").and_then(RequestId::from_value).is_none()
}

/// A key can be in a secret provider, which these find without Node: `is_local` leaves that to
/// Node, so it is asked about the same request with an empty key.
fn names_a_secret(message: &Value, session: &Session) -> bool {
    let key = match message["tag"].as_str() {
        Some(DEVICE_EAS_ACCOUNT) => "/payload/accessToken",
        Some(DEVICE_SIMLOCK_IDENTITY) => "/payload/agentToken",
        Some(LIST_TEXT_GENERATOR_MODELS) => "/payload/config/apiKey",
        _ => return false,
    };
    let mut request = message.clone();
    let Some(secret) = request.pointer_mut(key) else {
        return false;
    };
    if is_secret_reference(secret).is_none() {
        return false;
    }
    *secret = json!("");
    methods::is_local(&request, session)
}

/// A request without an id never runs, so its scopes do not matter.
fn lacks_scope(message: &Value, scopes: &[String]) -> Option<(RequestId, Failure)> {
    if message["_tag"] != "Request" {
        return None;
    }
    let id = message.get("id").and_then(RequestId::from_value)?;
    let missing = missing_scope(message["tag"].as_str()?, &message["payload"], scopes)?;
    Some((id, missing))
}

fn refuse_request(message: &Value, calls: &Calls) -> Option<FromServer> {
    let tag = message["tag"].as_str().unwrap_or_default();
    let reason = calls.forward_reason(tag);
    rpc_log::record(tag, Outcome::Failed, Some(reason), 0);
    let id = message.get("id").and_then(RequestId::from_value)?;
    if message["isNotification"] == true {
        return None;
    }
    let defect = if reason == "gate" {
        // Node says which part its schema refuses, also as a string.
        format!("Invalid input for {tag}")
    } else {
        // As an older Node says of a method it does not know, which clients expect.
        format!("Unknown request tag: {tag}")
    };
    Some(failed(id, Failure::Die(json!(defect))))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
