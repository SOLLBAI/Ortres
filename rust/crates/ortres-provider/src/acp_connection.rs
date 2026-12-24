use std::collections::HashMap;
use std::io;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, watch};

use crate::acp_decode::{
    AcpDecodeError, decode_agent_response, decode_client_request, decode_elicitation_complete,
    decode_error_v1, decode_error_v2, decode_session_update,
};
use crate::acp_normalize_setup::is_v2_initialize_response;
use crate::acp_normalize_update::{normalize_session_update, normalize_v1_session_update};

const QUEUE_CAPACITY: usize = 32;
pub(crate) const REQUEST_ID_START: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AcpRpcId {
    Number(Number),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AcpConnectionError {
    #[error("ACP connection closed")]
    Closed,
    #[error("ACP I/O failed: {0}")]
    Io(String),
    #[error("Invalid ACP JSON-RPC message: {0}")]
    Protocol(String),
    #[error("ACP incoming message queue is full")]
    IncomingQueueFull,
    #[error("ACP request failed ({0:?})")]
    Agent(AcpRpcError),
    #[error(transparent)]
    Decode(#[from] AcpDecodeError),
}

#[derive(Debug, PartialEq)]
pub enum AcpIncoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: AcpRpcId,
        method: String,
        params: Value,
    },
}

type Reply = Result<Value, AcpConnectionError>;

#[derive(Default)]
struct State {
    pending: HashMap<u64, PendingReply>,
    protocol_v2: bool,
    terminal: Option<AcpConnectionError>,
}

struct PendingReply {
    reply: oneshot::Sender<Reply>,
    initialize: bool,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Pending<'a> {
    state: &'a Mutex<State>,
    id: u64,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        lock(self.state).pending.remove(&self.id);
    }
}

#[derive(Clone)]
pub struct AcpConnection {
    outgoing: mpsc::Sender<Write>,
    state: Arc<Mutex<State>>,
    next_id: Arc<AtomicU64>,
    closed: watch::Receiver<Option<AcpConnectionError>>,
    stop: watch::Sender<bool>,
}

struct Write {
    frame: Value,
    written: oneshot::Sender<()>,
}

impl AcpConnection {
    /// The caller owns the child and can wait for its exit status or stop it.
    pub fn spawn(command: &mut Command) -> io::Result<(Child, Self, mpsc::Receiver<AcpIncoming>)> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("ACP stdin missing"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("ACP stdout missing"))?;
        let (connection, incoming) = Self::connect(stdout, stdin);
        Ok((child, connection, incoming))
    }

    pub fn connect(
        stdout: impl AsyncRead + Unpin + Send + 'static,
        stdin: impl AsyncWrite + Unpin + Send + 'static,
    ) -> (Self, mpsc::Receiver<AcpIncoming>) {
        let (outgoing, writes) = mpsc::channel(QUEUE_CAPACITY);
        let (incoming, events) = mpsc::channel(QUEUE_CAPACITY);
        let (closed_tx, closed) = watch::channel(None);
        let (stop, mut stopping) = watch::channel(false);
        let state = Arc::new(Mutex::new(State::default()));
        let task_state = Arc::clone(&state);
        tokio::spawn(async move {
            let error = tokio::select! {
                _ = stopping.wait_for(|stop| *stop) => AcpConnectionError::Closed,
                error = read_frames(stdout, &incoming, &task_state) => error,
                error = write_frames(stdin, writes) => error,
            };
            let pending = {
                let mut state = lock(&task_state);
                state.terminal = Some(error.clone());
                std::mem::take(&mut state.pending)
            };
            closed_tx.send_replace(Some(error.clone()));
            for (_, reply) in pending {
                let _ = reply.reply.send(Err(error.clone()));
            }
        });
        (
            Self {
                outgoing,
                state,
                next_id: Arc::new(AtomicU64::new(REQUEST_ID_START)),
                closed,
                stop,
            },
            events,
        )
    }

    pub async fn request(&self, method: &str, params: Value) -> Reply {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, response) = oneshot::channel();
        {
            let mut state = lock(&self.state);
            if let Some(error) = &state.terminal {
                return Err(error.clone());
            }
            state.pending.insert(
                id,
                PendingReply {
                    reply,
                    initialize: method == "initialize",
                },
            );
        }
        let _pending = Pending {
            state: &self.state,
            id,
        };
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        let result = response.await.map_err(|_| self.terminal())??;
        decode_known(decode_agent_response(method, &result), result)
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), AcpConnectionError> {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await
    }

    pub async fn respond(
        &self,
        id: AcpRpcId,
        response: Result<Value, AcpRpcError>,
    ) -> Result<(), AcpConnectionError> {
        let frame = match response {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        };
        self.send(frame).await
    }

    pub fn is_active(&self) -> bool {
        self.closed.borrow().is_none()
    }

    pub(crate) fn request_shutdown(&self) {
        self.stop.send_replace(true);
    }

    pub async fn shutdown(&self) {
        self.request_shutdown();
        self.closed().await;
    }

    pub async fn closed(&self) -> AcpConnectionError {
        let mut closed = self.closed.clone();
        if closed.wait_for(Option::is_some).await.is_err() {
            return self.terminal();
        }
        self.terminal()
    }

    fn terminal(&self) -> AcpConnectionError {
        lock(&self.state)
            .terminal
            .clone()
            .unwrap_or(AcpConnectionError::Closed)
    }

    async fn send(&self, frame: Value) -> Result<(), AcpConnectionError> {
        let (written, acknowledgement) = oneshot::channel();
        if self.outgoing.send(Write { frame, written }).await.is_err()
            || acknowledgement.await.is_err()
        {
            return Err(self.closed().await);
        }
        Ok(())
    }
}

fn decode_known(result: Result<Value, AcpDecodeError>, raw: Value) -> Reply {
    match result {
        Ok(value) => Ok(value),
        Err(AcpDecodeError::UnknownDecoder(_)) => Ok(raw),
        Err(error) => Err(error.into()),
    }
}

async fn write_frames(
    mut stdin: impl AsyncWrite + Unpin,
    mut writes: mpsc::Receiver<Write>,
) -> AcpConnectionError {
    while let Some(Write { frame, written }) = writes.recv().await {
        let mut line = frame.to_string();
        line.push('\n');
        if let Err(error) = stdin.write_all(line.as_bytes()).await {
            return AcpConnectionError::Io(error.to_string());
        }
        if let Err(error) = stdin.flush().await {
            return AcpConnectionError::Io(error.to_string());
        }
        let _ = written.send(());
    }
    AcpConnectionError::Closed
}

async fn read_frames(
    stdout: impl AsyncRead + Unpin,
    incoming: &mpsc::Sender<AcpIncoming>,
    state: &Mutex<State>,
) -> AcpConnectionError {
    let mut stdout = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match stdout.read_until(b'\n', &mut line).await {
            Ok(0) => return AcpConnectionError::Closed,
            Ok(_) => {}
            Err(error) => return AcpConnectionError::Io(error.to_string()),
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let frame = match serde_json::from_slice::<Value>(&line) {
            Ok(frame) => frame,
            Err(_) if !line.ends_with(b"\n") => return AcpConnectionError::Closed,
            Err(error) => return AcpConnectionError::Protocol(error.to_string()),
        };
        if let Err(error) = route(frame, incoming, state) {
            return error;
        }
    }
}

fn route(
    frame: Value,
    incoming: &mpsc::Sender<AcpIncoming>,
    state: &Mutex<State>,
) -> Result<(), AcpConnectionError> {
    let invalid = || AcpConnectionError::Protocol("invalid envelope".to_owned());
    if frame["jsonrpc"] != "2.0" {
        return Err(invalid());
    }
    if let Some(method) = frame.get("method") {
        let method = method.as_str().ok_or_else(invalid)?;
        let params = frame.get("params").cloned().unwrap_or(Value::Null);
        let message = if let Some(id) = frame.get("id") {
            let id = serde_json::from_value(id.clone()).map_err(|_| invalid())?;
            AcpIncoming::Request {
                id,
                method: method.to_owned(),
                params,
            }
        } else {
            let params = match normalize_notification(method, params, lock(state).protocol_v2) {
                Ok(params) => params,
                Err(AcpDecodeError::Mismatch(_)) => return Ok(()),
                Err(error) => return Err(error.into()),
            };
            AcpIncoming::Notification {
                method: method.to_owned(),
                params,
            }
        };
        return incoming.try_send(message).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => AcpConnectionError::IncomingQueueFull,
            mpsc::error::TrySendError::Closed(_) => AcpConnectionError::Closed,
        });
    }
    let id = frame.get("id").ok_or_else(invalid)?;
    let response = match (frame.get("result"), frame.get("error")) {
        (Some(result), None) => Ok(result.clone()),
        (None, Some(error)) => {
            let decoded = decode_error_v2(error).or_else(|_| decode_error_v1(error))?;
            Err(AcpConnectionError::Agent(
                serde_json::from_value(decoded).map_err(|_| invalid())?,
            ))
        }
        _ => return Err(invalid()),
    };
    if let Some(id) = id.as_u64() {
        let mut state = lock(state);
        if let Some(pending) = state.pending.remove(&id) {
            if pending.initialize
                && let Ok(result) = &response
            {
                state.protocol_v2 = is_v2_initialize_response(result);
            }
            let _ = pending.reply.send(response);
        }
    }
    Ok(())
}

fn normalize_notification(
    method: &str,
    params: Value,
    protocol_v2: bool,
) -> Result<Value, AcpDecodeError> {
    match method {
        "session/update" => {
            let decoded = decode_session_update(&params)?;
            Ok(if protocol_v2 {
                normalize_session_update(&decoded)
            } else {
                normalize_v1_session_update(&decoded)
            })
        }
        "elicitation/complete" | "session/elicitation/complete" => {
            decode_elicitation_complete(&params)
        }
        _ => Ok(params),
    }
}

impl AcpIncoming {
    pub fn decode_request_params(&self) -> Option<Reply> {
        match self {
            Self::Request { method, params, .. } => Some(decode_known(
                decode_client_request(method, params),
                params.clone(),
            )),
            Self::Notification { .. } => None,
        }
    }
}

#[cfg(test)]
#[path = "acp_connection_tests.rs"]
mod tests;
