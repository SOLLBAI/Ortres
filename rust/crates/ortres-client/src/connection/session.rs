//! One live socket and its server configuration, from `rpc/session.ts`.

use super::endpoint::ORCHESTRATION_PROTOCOL_VERSION;
use super::http::EnvironmentHttp;
use super::rpc::{Closed, MAX_MESSAGE_BYTES, PING_TIMEOUT, RpcClient, RpcError};
use super::{AbortOnDrop, ChangeCallback, lock, now_ms};
use crate::issue_list::parse_iso_millis;
use crate::server_clock::{ServerClockSample, ServerClocks};
use crate::supervisor::reducer::{
    ConnectionAttemptError, ConnectionBlockedReason, ConnectionTransientReason,
};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

const SOCKET_OPEN_TIMEOUT: Duration = Duration::from_secs(15);
/// `UNRESPONSIVE_HOST_HINT`
const UNRESPONSIVE_HOST_HINT: &str = "It may be overloaded, asleep, or off the network.";

fn transient(reason: ConnectionTransientReason, detail: String) -> ConnectionAttemptError {
    ConnectionAttemptError::Transient { reason, detail }
}

fn blocked(reason: ConnectionBlockedReason, detail: String) -> ConnectionAttemptError {
    ConnectionAttemptError::Blocked { reason, detail }
}

pub(super) fn environment_mismatch(expected: &str, actual: &str) -> ConnectionAttemptError {
    blocked(
        ConnectionBlockedReason::Configuration,
        format!(
            "This address now runs a different Ortres install ({actual}, not {expected}). Remove this connection and add it again."
        ),
    )
}

/// `orchestrationProtocolCompatibilityError`
fn protocol_error(descriptor: &Value, label: &str) -> Option<ConnectionAttemptError> {
    let version = descriptor
        .get("orchestrationProtocolVersion")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let detail = match version.cmp(&ORCHESTRATION_PROTOCOL_VERSION) {
        std::cmp::Ordering::Equal => return None,
        std::cmp::Ordering::Greater => format!(
            "This client is not supported by this server. Update your app or use a compatible release to connect to {label}."
        ),
        std::cmp::Ordering::Less => {
            format!("This client requires a newer server. Update Ortres on {label} to connect.")
        }
    };
    Some(blocked(ConnectionBlockedReason::Unsupported, detail))
}

/// `PreparedConnection`: an authorized address. Holds a single-use ticket, so no `Debug`.
pub(super) struct Prepared {
    pub environment_id: String,
    pub label: String,
    pub http: EnvironmentHttp,
    socket_url: reqwest::Url,
}

/// `authorizeBearer` plus the protocol gate. `expected` is the environment this connection
/// belongs to, once known.
pub(super) async fn prepare(
    http: EnvironmentHttp,
    expected: Option<&str>,
) -> Result<Prepared, ConnectionAttemptError> {
    let descriptor = http
        .descriptor()
        .await
        .map_err(|error| error.into_attempt_error())?;
    let Some(environment_id) = descriptor.get("environmentId").and_then(Value::as_str) else {
        return Err(transient(
            ConnectionTransientReason::RemoteUnavailable,
            "The server's description could not be read.".to_owned(),
        ));
    };
    if let Some(expected) = expected
        && expected != environment_id
    {
        return Err(environment_mismatch(expected, environment_id));
    }
    let label = descriptor
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or(environment_id)
        .to_owned();
    let socket_url = http
        .socket_url()
        .await
        .map_err(|error| error.into_attempt_error())?;
    if let Some(error) = protocol_error(&descriptor, &label) {
        return Err(error);
    }
    Ok(Prepared {
        environment_id: environment_id.to_owned(),
        label,
        http,
        socket_url,
    })
}

/// A live socket to one environment.
pub struct Session {
    environment_id: String,
    label: String,
    rpc: RpcClient,
    http: EnvironmentHttp,
    config: watch::Receiver<Option<Arc<Value>>>,
    closed: watch::Receiver<Option<ConnectionAttemptError>>,
    clocks: Arc<Mutex<ServerClocks>>,
    _tasks: [AbortOnDrop; 2],
}

impl std::fmt::Debug for Session {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Session")
            .field("environment_id", &self.environment_id)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Opens the socket and starts the configuration stream. The error never holds the URL.
    pub(super) async fn open(
        prepared: Prepared,
        clocks: Arc<Mutex<ServerClocks>>,
        on_change: ChangeCallback,
    ) -> Result<Self, ConnectionAttemptError> {
        let Prepared {
            environment_id,
            label,
            http,
            socket_url,
        } = prepared;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let connecting = super::tls::open_socket(&socket_url, Some(config), true);
        let Ok(Ok(socket)) = tokio::time::timeout(SOCKET_OPEN_TIMEOUT, connecting).await else {
            return Err(transient(
                ConnectionTransientReason::Transport,
                format!("{label} could not establish a WebSocket connection."),
            ));
        };
        let (sink, stream) = socket.split();
        let outgoing = sink.with(|text: String| {
            std::future::ready(Ok::<_, tokio_tungstenite::tungstenite::Error>(
                Message::text(text),
            ))
        });
        let incoming = stream
            .take_while(|frame| std::future::ready(frame.is_ok()))
            .filter_map(|frame| {
                std::future::ready(match frame {
                    Ok(Message::Text(text)) => Some(text.as_str().to_owned()),
                    _ => None,
                })
            })
            .then(|frame| async move {
                if ortres_protocol::frame::is_compressed_frame(&frame) {
                    tokio::task::spawn_blocking(move || {
                        ortres_protocol::frame::decompress_frame(&frame)
                    })
                    .await
                    .ok()
                    .flatten()
                } else {
                    Some(frame)
                }
            })
            .filter_map(|frame| std::future::ready(frame));
        let (rpc, run) = RpcClient::new(Box::pin(incoming), outgoing);
        let (socket_closed, socket_closed_rx) = watch::channel(None);
        let socket_task = tokio::spawn(async move {
            let closed = run.await;
            socket_closed.send_replace(Some(closed));
        });
        let (config, config_rx) = watch::channel(None);
        let (closed, closed_rx) = watch::channel(None);
        let follow = ConfigStream {
            environment_id: environment_id.clone(),
            label: label.clone(),
            rpc: rpc.clone(),
            config,
            socket_closed: socket_closed_rx,
            clocks: Arc::clone(&clocks),
            on_change,
        };
        let config_task = tokio::spawn(async move {
            let error = follow.run().await;
            closed.send_replace(Some(error));
        });
        Ok(Self {
            environment_id,
            label,
            rpc,
            http,
            config: config_rx,
            closed: closed_rx,
            clocks,
            _tasks: [AbortOnDrop(socket_task), AbortOnDrop(config_task)],
        })
    }

    /// Waits for the first configuration snapshot of the expected environment.
    pub(super) async fn ready(&self) -> Result<(), ConnectionAttemptError> {
        let mut config = self.config.clone();
        let first = tokio::select! {
            biased;
            first = config.wait_for(Option::is_some) => first.ok().and_then(|value| value.clone()),
            error = self.closed() => return Err(error),
        };
        let actual = first
            .as_deref()
            .and_then(config_environment_id)
            .unwrap_or_default();
        if actual == self.environment_id {
            Ok(())
        } else {
            Err(environment_mismatch(&self.environment_id, actual))
        }
    }

    /// Resolves with the reason once the session is over.
    pub(super) async fn closed(&self) -> ConnectionAttemptError {
        let mut closed = self.closed.clone();
        let error = closed
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|error| error.clone());
        error.unwrap_or_else(|| disconnected(&self.label, None))
    }

    /// `server.probe`: a round trip that also refreshes the host clock.
    pub(super) async fn probe(&self) -> Result<(), ConnectionAttemptError> {
        let requested_at_ms = now_ms();
        let result = self
            .rpc
            .call("server.probe", json!({}))
            .await
            .map_err(|error| session_error(&self.label, &error, None))?;
        if let Some(server_time) = result.get("serverTime").and_then(Value::as_str) {
            record_clock(
                &self.clocks,
                &self.environment_id,
                Some(server_time),
                requested_at_ms,
            );
        }
        Ok(())
    }

    pub(super) fn inbound_frames(&self) -> u64 {
        self.rpc.inbound_frames()
    }

    pub fn environment_id(&self) -> &str {
        &self.environment_id
    }

    /// The server's display name.
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn rpc(&self) -> &RpcClient {
        &self.rpc
    }

    pub fn http(&self) -> &EnvironmentHttp {
        &self.http
    }

    /// The latest `ServerConfig`: the last snapshot with the later settings, provider and
    /// keybinding updates merged in. Each change is a new `Arc`.
    pub fn server_config(&self) -> Option<Arc<Value>> {
        self.config.borrow().clone()
    }
}

fn config_environment_id(config: &Value) -> Option<&str> {
    config.get("environment")?.get("environmentId")?.as_str()
}

fn record_clock(
    clocks: &Mutex<ServerClocks>,
    environment_id: &str,
    server_time: Option<&str>,
    requested_at_ms: u64,
) {
    lock(clocks).record(
        environment_id,
        ServerClockSample {
            server_time_ms: server_time.and_then(parse_iso_millis).map(|ms| ms as f64),
            requested_at_ms: requested_at_ms as f64,
            received_at_ms: now_ms() as f64,
        },
    );
}

fn disconnected(label: &str, closed: Option<Closed>) -> ConnectionAttemptError {
    transient(
        ConnectionTransientReason::Transport,
        match closed {
            Some(Closed::PingTimeout) => format!(
                "{label} stopped responding for {}s. {UNRESPONSIVE_HOST_HINT}",
                PING_TIMEOUT.as_secs()
            ),
            _ => format!("{label} disconnected."),
        },
    )
}

/// `mapSessionRpcError`
fn session_error(label: &str, error: &RpcError, closed: Option<Closed>) -> ConnectionAttemptError {
    match error {
        RpcError::Disconnected => disconnected(label, closed),
        error if error.is_authorization_failure() => {
            blocked(ConnectionBlockedReason::Permission, error.to_string())
        }
        RpcError::Fail(_) => transient(
            ConnectionTransientReason::RemoteUnavailable,
            error.to_string(),
        ),
        RpcError::Interrupted => transient(
            ConnectionTransientReason::RemoteUnavailable,
            format!("{label} config subscription ended."),
        ),
        RpcError::Die(_) | RpcError::Overflow => {
            transient(ConnectionTransientReason::Transport, error.to_string())
        }
    }
}

struct ConfigStream {
    environment_id: String,
    label: String,
    rpc: RpcClient,
    config: watch::Sender<Option<Arc<Value>>>,
    socket_closed: watch::Receiver<Option<Closed>>,
    clocks: Arc<Mutex<ServerClocks>>,
    on_change: ChangeCallback,
}

/// `applyServerConfigProjection` for the events that follow a snapshot. `None` when the event
/// changes nothing held here; this client does not ask for deltas, themes or usage sources.
fn merge_config_event(current: &Value, event: &mut Value) -> Option<Value> {
    let fields: &[&str] = match event.get("type").and_then(Value::as_str)? {
        "settingsUpdated" => &["settings"],
        "hostLoadUpdated" => &["hostLoad"],
        // Servers without inference servers omit the field; what the snapshot said stays.
        "providerStatuses" => &["providers", "inferenceServers"],
        "keybindingsUpdated" => &["keybindings", "issues"],
        _ => return None,
    };
    let payload = event.get_mut("payload")?;
    let changed: Vec<(&str, Value)> = fields
        .iter()
        .filter_map(|field| Some((*field, payload.get_mut(*field)?.take())))
        .filter(|(field, value)| current.get(*field) != Some(value))
        .collect();
    if changed.is_empty() {
        return None;
    }
    let mut next = current.clone();
    let object = next.as_object_mut()?;
    for (field, value) in changed {
        object.insert(field.to_owned(), value);
    }
    Some(next)
}

impl ConfigStream {
    /// Follows `subscribeServerConfig` and returns why it ended, which ends the session.
    async fn run(mut self) -> ConnectionAttemptError {
        let requested_at_ms = now_ms();
        let subscribed = self
            .rpc
            .subscribe(
                "subscribeServerConfig",
                json!({ "workspaceSnapshotsOnDemand": true }),
            )
            .await;
        let error = match subscribed {
            Ok(mut stream) => loop {
                match stream.next().await {
                    Some(Ok(events)) => {
                        for event in events {
                            if let Err(error) = self.apply(event, requested_at_ms) {
                                return error;
                            }
                        }
                    }
                    Some(Err(error)) => break error,
                    None => break RpcError::Interrupted,
                }
            },
            Err(error) => error,
        };
        let closed = if error == RpcError::Disconnected {
            self.socket_closed
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|closed| *closed)
        } else {
            None
        };
        session_error(&self.label, &error, closed)
    }

    fn apply(&self, mut event: Value, requested_at_ms: u64) -> Result<(), ConnectionAttemptError> {
        if event.get("type").and_then(Value::as_str) != Some("snapshot") {
            let held = self.config.borrow().clone();
            if let Some(next) = held.and_then(|held| merge_config_event(&held, &mut event)) {
                self.config.send_replace(Some(Arc::new(next)));
                (self.on_change)();
            }
            return Ok(());
        }
        let config = event.get_mut("config").map(Value::take).unwrap_or_default();
        let first = self.config.borrow().is_none();
        if config_environment_id(&config).is_none() {
            return Err(if first {
                blocked(
                    ConnectionBlockedReason::Unsupported,
                    format!(
                        "{} sent an incompatible server configuration. Update the client and server to compatible versions.",
                        self.label
                    ),
                )
            } else {
                transient(
                    ConnectionTransientReason::RemoteUnavailable,
                    format!(
                        "{} sent a server configuration update this client could not read.",
                        self.label
                    ),
                )
            });
        }
        // Later snapshots may repeat the first one's time.
        if first {
            record_clock(
                &self.clocks,
                &self.environment_id,
                config.get("serverTime").and_then(Value::as_str),
                requested_at_ms,
            );
        }
        self.config.send_replace(Some(Arc::new(config)));
        // The first snapshot is announced by the state change to connected.
        if !first {
            (self.on_change)();
        }
        Ok(())
    }
}
