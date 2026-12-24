#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! The connection of `packages/effect-acp/src/protocol.ts`: options, waiting requests, the reader
//! and termination. The outgoing half is in `acp_connection_writer.rs`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::panic::AssertUnwindSafe;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc, oneshot, watch};

use crate::acp_connection_writer::{Batches, Write, run_writer};
use crate::acp_decode::{
    AcpDecodeError, acp_decode_issue_summary, decode_agent_response, decode_client_request,
    decode_elicitation_complete, decode_error_v1, decode_error_v2, decode_session_update,
    js_number,
};
use crate::acp_normalize_setup::is_v2_initialize_response;
use crate::acp_normalize_update::{normalize_session_update, normalize_v1_session_update};
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpStdout, AcpTransformSessionUpdateFn,
};
use crate::provider_acp::server_adapter::{
    AcpCallback, AcpIncomingRequest, AcpOutgoingResponseFailure, AcpProtocolLogging,
};
use crate::server_acp_session_router::{AcpError, AcpRequestContext};
use ortres_shared::js_text::js_trim;

/// Only the hand-over to the old bounded receiver; nothing is dropped behind it.
const EVENTS_CAPACITY: usize = 32;
const READ_CHUNK: usize = 64 * 1024;
const MAX_BUFFERED_RAW_NOTIFICATIONS: usize = 32;
const MAX_BUFFERED_RAW_NOTIFICATION_JSON_LENGTH: usize = 16 * 1024 * 1024;
/// Stdout can close before the process has exited.
const EXIT_REASON_GRACE: Duration = Duration::from_millis(250);
/// `RPC_REQUEST_ID_START`: some SDKs read ids as a signed 32-bit number; extension ids count from 1.
pub(crate) const REQUEST_ID_START: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AcpRpcId {
    Number(Number),
    String(String),
}

impl AcpRpcId {
    /// `acpRequestIdentity`: one text per id, so that `1` and `"1"` stay apart.
    pub fn identity(&self) -> String {
        const PREFIX: &str = "$t3:jsonrpc:";
        match self {
            Self::Number(number) => format!("{PREFIX}number:{number}"),
            Self::String(text) if text.starts_with(PREFIX) => format!("{PREFIX}string:{text}"),
            Self::String(text) => text.clone(),
        }
    }

    fn from_wire(value: Value) -> Result<Self, String> {
        match value {
            Value::Number(number) => Ok(Self::Number(js_number(number))),
            Value::String(text) => Ok(Self::String(text)),
            _ => Err("a JSON-RPC id must be a string or a number".to_owned()),
        }
    }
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

#[derive(Debug, Clone, PartialEq)]
pub enum AcpIncomingNotification {
    SessionUpdate { params: Value },
    ElicitationComplete { method: String, params: Value },
    ExtNotification { method: String, params: Value },
}

impl AcpIncomingNotification {
    pub fn method(&self) -> &str {
        match self {
            Self::SessionUpdate { .. } => "session/update",
            Self::ElicitationComplete { method, .. } | Self::ExtNotification { method, .. } => {
                method
            }
        }
    }

    pub fn params(&self) -> &Value {
        match self {
            Self::SessionUpdate { params }
            | Self::ElicitationComplete { params, .. }
            | Self::ExtNotification { params, .. } => params,
        }
    }
}

/// A request for one of `server_request_methods`; answer it with [`AcpConnection::answer`].
#[derive(Debug, Clone, PartialEq)]
pub struct AcpServerRequest {
    pub id: AcpRpcId,
    pub method: String,
    pub params: Value,
}

pub type AcpNotificationFn = Arc<
    dyn Fn(Arc<AcpIncomingNotification>) -> BoxFuture<'static, Result<(), AcpError>> + Send + Sync,
>;
/// Method, params and context of an extension request.
pub type AcpExtRequestFn = Arc<
    dyn Fn(String, Value, AcpRequestContext) -> BoxFuture<'static, Result<Value, AcpError>>
        + Send
        + Sync,
>;
/// Resolves with the exit reason once the agent process has ended.
pub type AcpTerminationErrorFn = Arc<dyn Fn() -> BoxFuture<'static, AcpError> + Send + Sync>;
/// Message and annotations; neither holds a payload.
pub type AcpLogFn = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// `AcpPatchedProtocolOptions` without `stdio`. The reader awaits its callbacks one after the
/// other, as in Node.
#[derive(Default)]
pub struct AcpConnectionOptions {
    pub termination_error: Option<AcpTerminationErrorFn>,
    pub server_request_methods: HashSet<String>,
    pub protocol_logging: AcpProtocolLogging,
    pub on_incoming_request: Option<AcpCallback<AcpIncomingRequest>>,
    pub transform_session_update: Option<AcpTransformSessionUpdateFn>,
    pub on_notification: Option<AcpNotificationFn>,
    pub on_ext_request: Option<AcpExtRequestFn>,
    pub on_termination: Option<AcpCallback<AcpError>>,
    pub on_outgoing_response_failure: Option<AcpCallback<AcpOutgoingResponseFailure>>,
    pub on_outgoing_response: Option<AcpCallback<String>>,
    /// `Effect.logWarning` and `Effect.logError`; stderr when absent.
    pub log_warning: Option<AcpLogFn>,
}

struct BufferedNotifications {
    items: VecDeque<(Arc<AcpIncomingNotification>, usize)>,
    json_length: usize,
    ended: bool,
}

/// `incoming`: unread notifications are kept best-effort, the newest always. Clones share one
/// backlog.
#[derive(Clone)]
pub struct AcpRawNotifications {
    buffered: Arc<Mutex<BufferedNotifications>>,
    changed: Arc<Notify>,
}

impl AcpRawNotifications {
    fn new() -> Self {
        Self {
            buffered: Arc::new(Mutex::new(BufferedNotifications {
                items: VecDeque::new(),
                json_length: 0,
                ended: false,
            })),
            changed: Arc::new(Notify::new()),
        }
    }

    /// `None` once the connection has ended and the backlog is read.
    pub async fn next(&self) -> Option<Arc<AcpIncomingNotification>> {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut buffered = lock(&self.buffered);
                if let Some((notification, length)) = buffered.items.pop_front() {
                    buffered.json_length -= length;
                    return Some(notification);
                }
                if buffered.ended {
                    return None;
                }
            }
            changed.await;
        }
    }

    fn push(&self, notification: Arc<AcpIncomingNotification>, line_length: usize) {
        {
            let mut buffered = lock(&self.buffered);
            if buffered.ended {
                return;
            }
            buffered.items.push_back((notification, line_length));
            buffered.json_length += line_length;
            while buffered.items.len() > MAX_BUFFERED_RAW_NOTIFICATIONS
                || (buffered.items.len() > 1
                    && buffered.json_length > MAX_BUFFERED_RAW_NOTIFICATION_JSON_LENGTH)
            {
                let Some((_, length)) = buffered.items.pop_front() else {
                    break;
                };
                buffered.json_length -= length;
            }
        }
        self.changed.notify_waiters();
    }

    fn end(&self) {
        lock(&self.buffered).ended = true;
        self.changed.notify_waiters();
    }
}

type Reply = Result<Value, AcpConnectionError>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    /// An ACP method: `clientProtocol`.
    Core,
    /// `AcpPatchedProtocol.request`.
    Extension,
}

struct PendingReply {
    reply: oneshot::Sender<Result<Value, AcpError>>,
    kind: RequestKind,
    method: String,
}

#[derive(Default)]
pub(crate) struct State {
    pending: HashMap<u64, PendingReply>,
    protocol_v2: bool,
    /// `terminationHandled`: from here on nothing is sent, but the error may still be awaited.
    pub(crate) terminating: bool,
    settled: bool,
    interrupted: bool,
    warned_decode_failures: HashSet<String>,
    requests: Option<mpsc::UnboundedSender<AcpServerRequest>>,
    events: Option<mpsc::UnboundedSender<AcpIncoming>>,
    pub(crate) writer_error: Option<AcpError>,
    pub(crate) output_ended: bool,
    pub(crate) batches: Batches,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) enum Termination {
    InputEnded,
    WriteFailed(AcpError),
    Failed(AcpError),
}

pub(crate) struct Shared {
    pub(crate) state: Mutex<State>,
    pub(crate) outgoing: mpsc::UnboundedSender<Write>,
    pub(crate) options: AcpConnectionOptions,
    closed: watch::Sender<Option<AcpError>>,
    raw_notifications: AcpRawNotifications,
    /// The old receiver gets every message, normalized; `raw_notifications` stays empty then.
    to_events: bool,
    next_request_id: AtomicU64,
    next_ext_request_id: AtomicU64,
}

/// A request that is queued for writing: messages queued later are written after it. Dropping it
/// stops waiting and sends nothing.
pub struct AcpReply {
    connection: AcpConnection,
    id: u64,
    response: oneshot::Receiver<Result<Value, AcpError>>,
}

impl AcpReply {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub async fn wait(mut self) -> Result<Value, AcpError> {
        match (&mut self.response).await {
            Ok(response) => response,
            Err(_) => Err(self.connection.shared.closed_error().await),
        }
    }
}

impl Drop for AcpReply {
    fn drop(&mut self) {
        lock(&self.connection.shared.state).pending.remove(&self.id);
    }
}

#[derive(Clone)]
pub struct AcpConnection {
    pub(crate) shared: Arc<Shared>,
    /// Dropping the last clone stops the reader and the writer too.
    stop: watch::Sender<bool>,
}

pub(crate) async fn stopped(mut stopping: watch::Receiver<bool>) {
    let _ = stopping.wait_for(|stop| *stop).await;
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

    /// Every message in one receiver, with session updates normalized.
    pub fn connect(
        stdout: impl AsyncRead + Unpin + Send + 'static,
        stdin: impl AsyncWrite + Unpin + Send + 'static,
    ) -> (Self, mpsc::Receiver<AcpIncoming>) {
        let (sender, mut messages) = mpsc::unbounded_channel();
        let (forward, events) = mpsc::channel(EVENTS_CAPACITY);
        tokio::spawn(async move {
            while let Some(message) = messages.recv().await {
                if forward.send(message).await.is_err() {
                    break;
                }
            }
        });
        let (connection, _requests) = Self::open(
            read_stdout(stdout),
            stdin,
            AcpConnectionOptions::default(),
            Some(sender),
        );
        (connection, events)
    }

    /// `makeAcpPatchedProtocol`. The receiver yields the requests for `server_request_methods`;
    /// every other request goes to `on_ext_request`.
    pub fn connect_with(
        input: AcpStdout,
        output: impl AsyncWrite + Unpin + Send + 'static,
        options: AcpConnectionOptions,
    ) -> (Self, mpsc::UnboundedReceiver<AcpServerRequest>) {
        Self::open(input, output, options, None)
    }

    fn open(
        input: AcpStdout,
        output: impl AsyncWrite + Unpin + Send + 'static,
        options: AcpConnectionOptions,
        events: Option<mpsc::UnboundedSender<AcpIncoming>>,
    ) -> (Self, mpsc::UnboundedReceiver<AcpServerRequest>) {
        let (outgoing, writes) = mpsc::unbounded_channel();
        let (requests, server_requests) = mpsc::unbounded_channel();
        let (stop, stopping) = watch::channel(false);
        let shared = Arc::new(Shared {
            to_events: events.is_some(),
            state: Mutex::new(State {
                requests: Some(requests),
                events,
                ..State::default()
            }),
            outgoing,
            closed: watch::channel(None).0,
            options,
            raw_notifications: AcpRawNotifications::new(),
            next_request_id: AtomicU64::new(REQUEST_ID_START),
            next_ext_request_id: AtomicU64::new(1),
        });
        tokio::spawn(run_writer(
            Arc::clone(&shared),
            output,
            writes,
            stopping.clone(),
        ));
        tokio::spawn(run_reader(Arc::clone(&shared), input, stopping));
        (Self { shared, stop }, server_requests)
    }

    /// `incoming`.
    pub fn raw_notifications(&self) -> AcpRawNotifications {
        self.shared.raw_notifications.clone()
    }

    /// Calls an ACP method. Returns once the request is queued; [`AcpReply::wait`] gives the
    /// answer as the agent sent it.
    pub async fn start_request(&self, method: &str, params: Value) -> Result<AcpReply, AcpError> {
        self.start(RequestKind::Core, method, params).await
    }

    /// `AcpPatchedProtocol.request`, up to the point where the request is queued.
    pub async fn start_ext_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<AcpReply, AcpError> {
        self.start(RequestKind::Extension, method, params).await
    }

    async fn start(
        &self,
        kind: RequestKind,
        method: &str,
        params: Value,
    ) -> Result<AcpReply, AcpError> {
        self.shared.ensure_active().await?;
        let ids = match kind {
            RequestKind::Core => &self.shared.next_request_id,
            RequestKind::Extension => &self.shared.next_ext_request_id,
        };
        let id = ids.fetch_add(1, Ordering::Relaxed);
        let (reply, response) = oneshot::channel();
        lock(&self.shared.state).pending.insert(
            id,
            PendingReply {
                reply,
                kind,
                method: method.to_owned(),
            },
        );
        let waiting = AcpReply {
            connection: self.clone(),
            id,
            response,
        };
        self.shared.send_request(id, method, params).await?;
        Ok(waiting)
    }

    pub async fn request(&self, method: &str, params: Value) -> Reply {
        let result = async { self.start_request(method, params).await?.wait().await }
            .await
            .map_err(|error| self.connection_error(error))?;
        decode_known(decode_agent_response(method, &result), result)
    }

    /// `notify` with the error as `AcpError`.
    pub async fn send_notification(&self, method: &str, params: Value) -> Result<(), AcpError> {
        self.shared.send_notification(method, params).await
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), AcpConnectionError> {
        self.send_notification(method, params)
            .await
            .map_err(|error| self.connection_error(error))
    }

    pub async fn respond(
        &self,
        id: AcpRpcId,
        response: Result<Value, AcpRpcError>,
    ) -> Result<(), AcpConnectionError> {
        self.answer(&id, response)
            .await
            .map_err(|error| self.connection_error(error))
    }

    /// `serverProtocol.end`: writes what is queued, then closes the output. That is no failure.
    pub fn end_output(&self) {
        self.shared.end_output();
    }

    pub fn is_active(&self) -> bool {
        self.shared.closed.borrow().is_none()
    }

    pub(crate) fn request_shutdown(&self) {
        self.stop.send_replace(true);
    }

    pub async fn shutdown(&self) {
        self.request_shutdown();
        self.closed().await;
    }

    pub async fn closed(&self) -> AcpConnectionError {
        let error = self.closed_error().await;
        self.connection_error(error)
    }

    /// Why the connection ended, with the exit code or signal when the process gave one.
    pub async fn closed_error(&self) -> AcpError {
        self.shared.closed_error().await
    }

    fn connection_error(&self, error: AcpError) -> AcpConnectionError {
        if error.tag() == "AcpRequestError" {
            return AcpConnectionError::Agent(error.to_protocol_error());
        }
        if lock(&self.shared.state).interrupted {
            return AcpConnectionError::Closed;
        }
        match error.tag() {
            "AcpInputStreamEndedError" | "AcpProcessExitedError" => AcpConnectionError::Closed,
            "AcpProtocolParseError" => AcpConnectionError::Protocol(error.to_string()),
            _ => AcpConnectionError::Io(error.to_string()),
        }
    }
}

fn decode_known(result: Result<Value, AcpDecodeError>, raw: Value) -> Reply {
    match result {
        Ok(value) => Ok(value),
        Err(AcpDecodeError::UnknownDecoder(_)) => Ok(raw),
        Err(error) => Err(error.into()),
    }
}

/// `makeChildStdio`: a pipe as the byte stream the connection reads.
pub fn read_stdout(stdout: impl AsyncRead + Unpin + Send + 'static) -> AcpStdout {
    futures::stream::unfold(Some(stdout), |stdout| async move {
        let mut stdout = stdout?;
        let mut chunk = Vec::with_capacity(READ_CHUNK);
        match stdout.read_buf(&mut chunk).await {
            Ok(0) => None,
            Ok(_) => Some((Ok(chunk), Some(stdout))),
            Err(error) => Some((Err(read_error(error.to_string())), None)),
        }
    })
    .boxed()
}

async fn run_reader(shared: Arc<Shared>, input: AcpStdout, stopping: watch::Receiver<bool>) {
    let run = async {
        // A panic in a callback has to end the connection, or every waiting request hangs.
        let termination = match AssertUnwindSafe(shared.read(input)).catch_unwind().await {
            Ok(Ok(())) => Termination::InputEnded,
            Ok(Err(error)) => Termination::Failed(error),
            Err(_) => Termination::Failed(read_error("A callback of the ACP reader panicked")),
        };
        shared.terminate(termination).await;
    };
    tokio::select! {
        () = stopped(stopping) => shared.interrupt(),
        () = run => {}
    }
}

impl Shared {
    pub(crate) async fn ensure_active(&self) -> Result<(), AcpError> {
        if !lock(&self.state).terminating {
            return Ok(());
        }
        Err(self.closed_error().await)
    }

    pub(crate) async fn closed_error(&self) -> AcpError {
        let mut closed = self.closed.subscribe();
        let error = match closed.wait_for(Option::is_some).await {
            Ok(error) => error.clone(),
            Err(_) => None,
        };
        error.unwrap_or_else(AcpError::input_stream_ended)
    }

    pub(crate) fn log_warning(&self, message: &str, annotations: Value) {
        match &self.options.log_warning {
            Some(log) => log(message, annotations),
            None => eprintln!("{message} {annotations}"),
        }
    }

    pub(crate) async fn terminate(&self, termination: Termination) {
        {
            let mut state = lock(&self.state);
            if state.terminating {
                return;
            }
            state.terminating = true;
        }
        self.raw_notifications.end();
        let error = match termination {
            Termination::Failed(error) => error,
            Termination::InputEnded => self
                .exit_reason()
                .await
                .unwrap_or_else(AcpError::input_stream_ended),
            // The pipe breaks because the agent is gone, so its exit says more than the write.
            Termination::WriteFailed(error) => self
                .exit_reason()
                .await
                .filter(|reason| reason.tag() == "AcpProcessExitedError")
                .unwrap_or(error),
        };
        if self.settle(&error, false)
            && let Some(on_termination) = &self.options.on_termination
        {
            on_termination(error).await;
        }
    }

    async fn exit_reason(&self) -> Option<AcpError> {
        let termination_error = self.options.termination_error.as_ref()?;
        tokio::time::timeout(EXIT_REASON_GRACE, termination_error())
            .await
            .ok()
    }

    /// The connection was closed on purpose; `on_termination` hears of ends it did not ask for.
    pub(crate) fn interrupt(&self) {
        lock(&self.state).terminating = true;
        self.raw_notifications.end();
        self.settle(&interrupted_error(), true);
    }

    fn settle(&self, error: &AcpError, interrupted: bool) -> bool {
        let pending = {
            let mut state = lock(&self.state);
            if state.settled {
                return false;
            }
            state.settled = true;
            state.interrupted = interrupted;
            state.requests = None;
            state.events = None;
            std::mem::take(&mut state.pending)
        };
        self.closed.send_replace(Some(error.clone()));
        for waiting in pending.into_values() {
            let _ = waiting.reply.send(Err(error.clone()));
        }
        true
    }

    async fn read(&self, mut input: AcpStdout) -> Result<(), AcpError> {
        let log = self.options.protocol_logging.log_incoming == Some(true);
        let mut decoder = LineDecoder::default();
        while let Some(chunk) = input.next().await {
            let chunk = chunk?;
            if log {
                let text = String::from_utf8_lossy(&chunk).into_owned();
                self.log_protocol("incoming", "raw", || Value::String(text))
                    .await;
            }
            let lines = match decoder.push(&chunk, log) {
                Ok(lines) => lines,
                Err(cause) => {
                    let operation = "decode-wire-message";
                    self.log_protocol(
                        "incoming",
                        "decode_failed",
                        || json!({ "operation": operation }),
                    )
                    .await;
                    return Err(AcpError::protocol_parse(operation, None, None, None, cause));
                }
            };
            self.log_protocol("incoming", "decoded", || {
                lines
                    .iter()
                    .flat_map(|line| line.log.iter().cloned())
                    .collect()
            })
            .await;
            for line in lines {
                self.route_line(line).await?;
            }
        }
        if let Some(line) = decoder.end() {
            self.route_line(line).await?;
        }
        Ok(())
    }

    async fn route_line(&self, line: DecodedLine) -> Result<(), AcpError> {
        if line.batch {
            let ids = line.messages.iter().filter_map(|message| match message {
                WireMessage::Request { id, .. } => Some(id.identity()),
                _ => None,
            });
            lock(&self.state).batches.open(ids);
        }
        for message in line.messages {
            match message {
                WireMessage::Notification { method, params } => {
                    self.handle_notification(method, params, line.length)
                        .await?;
                }
                WireMessage::Request { id, method, params } => {
                    self.handle_request(id, method, params).await?;
                }
                WireMessage::Exit { id, exit } => self.handle_exit(id.as_ref(), exit),
                WireMessage::Chunk { id } => self.handle_chunk(id.as_ref()),
                WireMessage::Defect => self.fail_core_requests(),
                WireMessage::Control => {}
            }
        }
        Ok(())
    }

    async fn handle_notification(
        &self,
        method: String,
        params: Value,
        line_length: usize,
    ) -> Result<(), AcpError> {
        let (decoder, decoded) = match method.as_str() {
            "session/update" => ("session_update", decode_session_update(&params)),
            "elicitation/complete" | "session/elicitation/complete" => {
                ("elicitation_complete", decode_elicitation_complete(&params))
            }
            _ => {
                let notification = AcpIncomingNotification::ExtNotification { method, params };
                self.dispatch_notification(notification, line_length).await;
                return Ok(());
            }
        };
        let decoded = match decoded {
            Ok(decoded) => decoded,
            Err(AcpDecodeError::Mismatch(_)) => {
                self.drop_undecodable_notification(&method, decoder, &params)
                    .await;
                return Ok(());
            }
            Err(error) => {
                return Err(read_error(error.to_string()));
            }
        };
        let notification = if decoder == "session_update" {
            let params = match &self.options.transform_session_update {
                Some(transform) => transform(decoded),
                None if self.to_events && lock(&self.state).protocol_v2 => {
                    normalize_session_update(&decoded)
                }
                None if self.to_events => normalize_v1_session_update(&decoded),
                None => decoded,
            };
            AcpIncomingNotification::SessionUpdate { params }
        } else {
            AcpIncomingNotification::ElicitationComplete {
                method,
                params: decoded,
            }
        };
        self.dispatch_notification(notification, line_length).await;
        Ok(())
    }

    async fn dispatch_notification(
        &self,
        notification: AcpIncomingNotification,
        line_length: usize,
    ) {
        if self.to_events {
            let method = notification.method().to_owned();
            let params = match notification {
                AcpIncomingNotification::SessionUpdate { params }
                | AcpIncomingNotification::ElicitationComplete { params, .. }
                | AcpIncomingNotification::ExtNotification { params, .. } => params,
            };
            if let Some(events) = &lock(&self.state).events {
                let _ = events.send(AcpIncoming::Notification { method, params });
            }
            return;
        }
        let notification = Arc::new(notification);
        self.raw_notifications
            .push(Arc::clone(&notification), line_length);
        let Some(on_notification) = &self.options.on_notification else {
            return;
        };
        let method = notification.method().to_owned();
        // A failing handler must not stop the reader, or later messages go unanswered.
        let handled = AssertUnwindSafe(async { on_notification(notification).await })
            .catch_unwind()
            .await;
        if handled.is_err() {
            self.log_warning(
                "ACP notification handler failed",
                json!({ "method": method }),
            );
        }
    }

    /// Newer agents may send shapes we do not know, and they repeat them: warn once per kind.
    async fn drop_undecodable_notification(&self, method: &str, decoder: &str, params: &Value) {
        let summary = acp_decode_issue_summary(decoder, params).unwrap_or_default();
        let diagnostics = json!({
            "operation": "decode-notification-payload",
            "method": method,
            "issueSummary": summary,
        });
        let first_of_its_kind = lock(&self.state)
            .warned_decode_failures
            .insert(format!("{method}\n{summary}"));
        self.log_protocol("incoming", "decode_failed", || diagnostics.clone())
            .await;
        if first_of_its_kind {
            self.log_warning(
                "Dropped an ACP notification that failed to decode",
                diagnostics,
            );
        }
    }

    async fn handle_request(
        &self,
        id: AcpRpcId,
        method: String,
        params: Value,
    ) -> Result<(), AcpError> {
        if let Some(on_incoming_request) = &self.options.on_incoming_request {
            on_incoming_request(AcpIncomingRequest {
                request_id: id.identity(),
                method: method.clone(),
                payload: params.clone(),
            })
            .await;
        }
        if self.to_events {
            if let Some(events) = &lock(&self.state).events {
                let _ = events.send(AcpIncoming::Request { id, method, params });
            }
            return Ok(());
        }
        if self.options.server_request_methods.contains(&method) {
            if let Some(requests) = &lock(&self.state).requests {
                let _ = requests.send(AcpServerRequest { id, method, params });
            }
            return Ok(());
        }
        self.handle_ext_request(id, method, params).await
    }

    fn handle_exit(&self, id: Option<&AcpRpcId>, exit: Result<Value, Vec<Value>>) {
        let Some(id) = request_number(id) else {
            return;
        };
        let pending = {
            let mut state = lock(&self.state);
            let Some(pending) = state.pending.remove(&id) else {
                return;
            };
            if pending.method == "initialize"
                && let Ok(result) = &exit
            {
                state.protocol_v2 = is_v2_initialize_response(result);
            }
            pending
        };
        let response = exit.map_err(|cause| response_error(&pending, id, &cause));
        let _ = pending.reply.send(response);
    }

    fn handle_chunk(&self, id: Option<&AcpRpcId>) {
        let Some(id) = request_number(id) else {
            return;
        };
        let pending = {
            let mut state = lock(&self.state);
            match state.pending.get(&id) {
                Some(pending) if pending.kind == RequestKind::Extension => {}
                _ => return,
            }
            state.pending.remove(&id)
        };
        if let Some(pending) = pending {
            let error = AcpError::unsupported_streaming_response(
                &pending.method,
                AcpRpcId::Number(id.into()),
            );
            let _ = pending.reply.send(Err(error));
        }
    }

    fn fail_core_requests(&self) {
        let failed: Vec<PendingReply> = {
            let mut state = lock(&self.state);
            let ids: Vec<u64> = state
                .pending
                .iter()
                .filter(|(_, pending)| pending.kind == RequestKind::Core)
                .map(|(id, _)| *id)
                .collect();
            ids.iter()
                .filter_map(|id| state.pending.remove(id))
                .collect()
        };
        for pending in failed {
            let error = call_error(&pending.method, "The agent reported a defect");
            let _ = pending.reply.send(Err(error));
        }
    }
}

fn read_error(cause: impl Into<String>) -> AcpError {
    AcpError::transport_operation(Some("read-input-stream"), None, None, None, cause)
}

fn call_error(method: &str, cause: &str) -> AcpError {
    AcpError::transport_operation(Some("call-rpc"), Some(method), None, None, cause)
}

pub(crate) fn interrupted_error() -> AcpError {
    AcpError::transport(
        "The ACP output writer was interrupted while closing",
        "Interrupted",
    )
}

fn request_number(id: Option<&AcpRpcId>) -> Option<u64> {
    match id {
        Some(AcpRpcId::Number(number)) => number.as_u64(),
        _ => None,
    }
}

fn response_error(pending: &PendingReply, id: u64, cause: &[Value]) -> AcpError {
    let failure = cause
        .iter()
        .find(|entry| entry["_tag"] == "Fail")
        .and_then(|entry| entry.get("error"))
        .or_else(|| match cause {
            [only] if only["_tag"] == "Die" => only.get("defect"),
            _ => None,
        });
    let core = pending.kind == RequestKind::Core;
    if let Some(error) = failure
        && (decode_error_v2(error).is_ok() || (core && decode_error_v1(error).is_ok()))
    {
        let request_id = (!core).then(|| AcpRpcId::Number(id.into()));
        let error = AcpRpcError {
            code: error["code"].as_f64().unwrap_or_default() as i64,
            message: error["message"].as_str().unwrap_or_default().to_owned(),
            data: error.get("data").cloned(),
        };
        return AcpError::from_protocol_error(&error, &pending.method, request_id, None);
    }
    if core {
        call_error(
            &pending.method,
            "The agent answered with an error that is not a JSON-RPC error",
        )
    } else {
        AcpError::from_extension_response_failure(
            &pending.method,
            AcpRpcId::Number(id.into()),
            "The agent answered with an error that is not a JSON-RPC error",
        )
    }
}

#[derive(Debug, PartialEq)]
enum WireMessage {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: AcpRpcId,
        method: String,
        params: Value,
    },
    Exit {
        id: Option<AcpRpcId>,
        exit: Result<Value, Vec<Value>>,
    },
    Chunk {
        id: Option<AcpRpcId>,
    },
    Defect,
    /// An `@effect/rpc/` message, which no ACP agent has a reason to send.
    Control,
}

struct DecodedLine {
    messages: Vec<WireMessage>,
    /// Effect's encoding of the messages; empty unless incoming messages are logged.
    log: Vec<Value>,
    batch: bool,
    /// UTF-16 units, as JavaScript counts a line.
    length: usize,
}

/// `makeStrictNdJsonRpcParser`, the reading half. A line may be many megabytes and arrive in small
/// chunks, so only the new chunk is searched for its end.
#[derive(Default)]
struct LineDecoder {
    buffer: Vec<u8>,
    started: bool,
}

impl LineDecoder {
    fn push(&mut self, chunk: &[u8], log: bool) -> Result<Vec<DecodedLine>, String> {
        let Some(last_newline) = chunk.iter().rposition(|byte| *byte == b'\n') else {
            self.buffer.extend_from_slice(chunk);
            return Ok(Vec::new());
        };
        let mut complete = std::mem::take(&mut self.buffer);
        complete.extend_from_slice(&chunk[..last_newline]);
        self.buffer.extend_from_slice(&chunk[last_newline + 1..]);
        let mut lines = Vec::new();
        for line in complete.split(|byte| *byte == b'\n') {
            lines.extend(self.decode_line(line, log)?);
        }
        Ok(lines)
    }

    /// A truncated last line is left to the exit status, which explains a crash better.
    fn end(&mut self) -> Option<DecodedLine> {
        let line = std::mem::take(&mut self.buffer);
        self.decode_line(&line, false).ok().flatten()
    }

    fn decode_line(&mut self, line: &[u8], log: bool) -> Result<Option<DecodedLine>, String> {
        // `TextDecoder` drops one byte order mark at the start of the stream.
        let line = match line.strip_prefix(b"\xEF\xBB\xBF") {
            Some(rest) if !self.started => rest,
            _ => line,
        };
        self.started = true;
        let text = String::from_utf8_lossy(line);
        if js_trim(&text).is_empty() {
            return Ok(None);
        }
        let frame = match serde_json::from_str::<Value>(&text) {
            Ok(frame) => frame,
            Err(error) => {
                serde_json::from_str(&replace_lone_surrogates(&text).ok_or(error.to_string())?)
                    .map_err(|error| error.to_string())?
            }
        };
        let length = text.encode_utf16().count();
        let (frames, batch) = match frame {
            Value::Array(frames) => (frames, true),
            frame => (vec![frame], false),
        };
        let mut messages = Vec::new();
        let mut logged = Vec::new();
        for frame in frames {
            let Value::Object(frame) = frame else {
                continue;
            };
            if log {
                logged.push(logged_message(&frame));
            }
            messages.push(decode_message(frame)?);
        }
        Ok(Some(DecodedLine {
            messages,
            log: logged,
            batch,
            length,
        }))
    }
}

/// `JSON.parse` reads an escape for half a surrogate pair, which an agent writes when it cuts text
/// inside an emoji. A Rust string cannot hold it. `None` when there is none.
fn replace_lone_surrogates(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let unit = |start: usize| {
        let escape = bytes.get(start..start + 6)?;
        if &escape[..2] != b"\\u" {
            return None;
        }
        let digits = std::str::from_utf8(&escape[2..]).ok()?;
        u16::from_str_radix(digits, 16).ok()
    };
    let mut output = String::with_capacity(text.len());
    let mut copied = 0;
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] != b'\\' {
            position += 1;
            continue;
        }
        match unit(position) {
            Some(0xD800..=0xDBFF) if matches!(unit(position + 6), Some(0xDC00..=0xDFFF)) => {
                position += 12;
            }
            Some(0xD800..=0xDFFF) => {
                output.push_str(&text[copied..position]);
                output.push_str("\\ufffd");
                position += 6;
                copied = position;
            }
            _ => position += 2,
        }
    }
    if copied == 0 {
        return None;
    }
    output.push_str(&text[copied..]);
    Some(output)
}

fn present(value: Option<Value>) -> Option<Value> {
    value.filter(|value| !value.is_null())
}

fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// `decodeJsonRpcMessage` of Effect's `RpcSerialization`.
fn decode_message(mut frame: Map<String, Value>) -> Result<WireMessage, String> {
    let id = present(frame.shift_remove("id"))
        .map(AcpRpcId::from_wire)
        .transpose()?;
    if let Some(method) = frame.shift_remove("method") {
        let method = match method {
            Value::String(method) => method,
            other => other.to_string(),
        };
        let params = frame.shift_remove("params").unwrap_or(Value::Null);
        // Effect reads a missing id and an empty one alike.
        let id = id.filter(|id| *id != AcpRpcId::String(String::new()));
        return Ok(match id {
            Some(id) => WireMessage::Request { id, method, params },
            None if method.starts_with("@effect/rpc/") => WireMessage::Control,
            None => WireMessage::Notification { method, params },
        });
    }
    let error = present(frame.shift_remove("error"));
    if error
        .as_ref()
        .is_some_and(|error| error["_tag"] == "Defect")
    {
        return Ok(WireMessage::Defect);
    }
    if frame.get("chunk") == Some(&Value::Bool(true)) {
        return Ok(WireMessage::Chunk { id });
    }
    let exit = match error {
        None => Ok(frame.shift_remove("result").unwrap_or(Value::Null)),
        Some(mut error) if error["_tag"] == "Cause" => match error["data"].take() {
            Value::Array(cause) => Err(cause),
            _ => return Err("an error cause must be a list".to_owned()),
        },
        Some(error) => Err(vec![json!({ "_tag": "Fail", "error": error })]),
    };
    Ok(WireMessage::Exit { id, exit })
}

/// The message as `decodeJsonRpcMessage` returns it, for the `decoded` log.
fn logged_message(frame: &Map<String, Value>) -> Value {
    let id = present(frame.get("id").cloned()).unwrap_or_else(|| json!(""));
    if let Some(method) = frame.get("method") {
        if let Some(tag) = method
            .as_str()
            .and_then(|method| method.strip_prefix("@effect/rpc/"))
            && id == ""
        {
            return match frame
                .get("params")
                .and_then(|params| params.get("requestId"))
            {
                Some(request_id) => json!({ "_tag": tag, "requestId": request_id }),
                None => json!({ "_tag": tag }),
            };
        }
        let mut message = json!({
            "_tag": "Request",
            "id": id,
            "tag": method,
            "payload": frame.get("params"),
            "headers": present(frame.get("headers").cloned()).unwrap_or_else(|| json!([])),
        });
        if !frame.contains_key("id") {
            message["isNotification"] = json!(true);
        }
        if frame.get("discard") == Some(&Value::Bool(true)) {
            message["discard"] = json!(true);
        }
        if js_truthy(frame.get("spanId")) {
            for key in ["traceId", "spanId", "sampled"] {
                if let Some(value) = frame.get(key) {
                    message[key] = value.clone();
                }
            }
        }
        return message;
    }
    let error = present(frame.get("error").cloned());
    if let Some(error) = &error
        && error["_tag"] == "Defect"
    {
        return json!({ "_tag": "Defect", "defect": error["data"] });
    }
    if frame.get("chunk") == Some(&Value::Bool(true)) {
        return json!({ "_tag": "Chunk", "requestId": id, "values": frame.get("result") });
    }
    let exit = match error {
        Some(error) if error["_tag"] == "Cause" => {
            json!({ "_tag": "Failure", "cause": error["data"] })
        }
        Some(error) => {
            json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": error }] })
        }
        None => match frame.get("result") {
            Some(result) => json!({ "_tag": "Success", "value": result }),
            None => json!({ "_tag": "Success" }),
        },
    };
    json!({ "_tag": "Exit", "requestId": id, "exit": exit })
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
pub(crate) mod tests;
