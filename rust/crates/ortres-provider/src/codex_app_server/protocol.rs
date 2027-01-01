#![allow(dead_code, clippy::type_complexity)]
#![allow(clippy::result_large_err)]

//! Port of `packages/effect-codex-app-server/src/protocol.ts`: JSON-RPC over the app-server's
//! stdin and stdout.
//!
//! Dropping the protocol is the TypeScript scope closing: it stops the reader, the writer and
//! every request handler without reporting a termination. The tracing spans are not ported.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::AbortHandle;

use super::errors::{
    CodexAppServerError, CodexAppServerProtocolParseError, CodexAppServerRequestError,
    CodexAppServerTransportOperation, number_text,
};
use super::meta::SERVER_REQUEST_METHODS;
use crate::codex_jsonrpc::{
    IncomingMessage, JsonRpcError, JsonRpcId, LineDecoder, MAX_INCOMING_MESSAGE_BYTES, classify,
    encode_error, encode_notification, encode_request, encode_result,
};

const MAX_BUFFERED_RAW_MESSAGES: usize = 32;
/// `MAX_CONSECUTIVE_STRAY_LINES`: a stdout that is only noise still ends the protocol.
pub const MAX_CONSECUTIVE_STRAY_LINES: usize = 100;
/// The skipped line is logged for diagnosis, never its full length.
pub const MAX_LOGGED_STRAY_LINE_CHARS: usize = 200;
const EXIT_STATUS_GRACE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexAppServerProtocolLogDirection {
    Incoming,
    Outgoing,
}

impl CodexAppServerProtocolLogDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexAppServerProtocolLogStage {
    Raw,
    Decoded,
    DecodeFailed,
}

impl CodexAppServerProtocolLogStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Decoded => "decoded",
            Self::DecodeFailed => "decode_failed",
        }
    }
}

/// `CodexAppServerProtocolLogEvent`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexAppServerProtocolLogEvent {
    pub direction: CodexAppServerProtocolLogDirection,
    pub stage: CodexAppServerProtocolLogStage,
    pub payload: Value,
}

/// `CodexAppServerIncomingNotification`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexAppServerIncomingNotification {
    pub method: String,
    pub params: Option<Value>,
}

/// `CodexAppServerIncomingRequest`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexAppServerIncomingRequest {
    pub id: JsonRpcId,
    pub method: String,
    pub params: Option<Value>,
}

/// How a handler can end without a result, as in an Effect `Cause`.
#[derive(Debug, Clone, PartialEq)]
pub enum CodexHandlerFailure {
    /// `Effect.fail`.
    Fail(CodexAppServerError),
    /// `Effect.die`: a bug or a failure the handler passed to `Effect.orDie`.
    Die(String),
}

impl<E: Into<CodexAppServerError>> From<E> for CodexHandlerFailure {
    fn from(error: E) -> Self {
        Self::Fail(error.into())
    }
}

/// The pipes of an app-server, named from its side as the TypeScript `Stdio` does: `stdin` is what
/// this protocol reads.
pub struct CodexAppServerStdio {
    pub stdin: BoxStream<'static, Result<Vec<u8>, String>>,
    pub stdout: Box<dyn AsyncWrite + Send + Unpin>,
}

pub type CodexAppServerProtocolLogger =
    Arc<dyn Fn(CodexAppServerProtocolLogEvent) -> BoxFuture<'static, ()> + Send + Sync>;
/// The reader waits for it. `Err` is a defect, which ends the protocol.
pub type OnNotification = Arc<
    dyn Fn(CodexAppServerIncomingNotification) -> BoxFuture<'static, Result<(), String>>
        + Send
        + Sync,
>;
pub type OnRequest = Arc<
    dyn Fn(
            CodexAppServerIncomingRequest,
        ) -> BoxFuture<'static, Result<Option<Value>, CodexHandlerFailure>>
        + Send
        + Sync,
>;
/// `Effect.logError(message)` with annotations.
pub type LogError = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// `CodexAppServerPatchedProtocolOptions`. With logging on and no `logger` the TypeScript writes
/// debug logs; here nothing is logged then.
pub struct CodexAppServerPatchedProtocolOptions {
    pub stdio: CodexAppServerStdio,
    pub termination_error: Option<BoxFuture<'static, CodexAppServerError>>,
    pub log_incoming: bool,
    pub log_outgoing: bool,
    /// `None` is `MAX_INCOMING_MESSAGE_BYTES`; tests set it.
    pub max_incoming_message_bytes: Option<usize>,
    pub logger: Option<CodexAppServerProtocolLogger>,
    pub log_error: LogError,
    pub on_notification: Option<OnNotification>,
    pub on_request: Option<OnRequest>,
    pub on_termination: Option<Box<dyn FnOnce(CodexAppServerError) + Send + Sync>>,
}

impl CodexAppServerPatchedProtocolOptions {
    pub fn new(stdio: CodexAppServerStdio, log_error: LogError) -> Self {
        Self {
            stdio,
            termination_error: None,
            log_incoming: false,
            log_outgoing: false,
            max_incoming_message_bytes: None,
            logger: None,
            log_error,
            on_notification: None,
            on_request: None,
            on_termination: None,
        }
    }
}

/// `Queue.sliding(MAX_BUFFERED_RAW_MESSAGES)`: a full queue drops its oldest message.
struct SlidingQueue<T> {
    items: Mutex<VecDeque<T>>,
    offered: Notify,
}

impl<T> SlidingQueue<T> {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::new()),
            offered: Notify::new(),
        }
    }

    fn offer(&self, item: T) {
        let mut items = lock(&self.items);
        if items.len() == MAX_BUFFERED_RAW_MESSAGES {
            items.pop_front();
        }
        items.push_back(item);
        drop(items);
        self.offered.notify_one();
    }

    async fn take(&self) -> T {
        loop {
            if let Some(item) = lock(&self.items).pop_front() {
                return item;
            }
            self.offered.notified().await;
        }
    }
}

struct PendingRequest {
    deferred: oneshot::Sender<Result<Option<Value>, CodexAppServerError>>,
    method: String,
    on_result: Option<OnResult>,
}

/// Runs on the result of a request before the next frame is read. The caller only wakes later, when
/// notifications that came after the result may already be handled.
pub type OnResult = Box<dyn FnOnce(&Value) + Send>;

/// A request id as a map key; JavaScript keeps `1` and `"1"` apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RequestKey {
    Number(String),
    String(String),
}

impl RequestKey {
    fn new(id: &JsonRpcId) -> Self {
        match id {
            JsonRpcId::Number(number) => Self::Number(number_text(number)),
            JsonRpcId::String(text) => Self::String(text.clone()),
        }
    }

    fn into_text(self) -> String {
        match self {
            Self::Number(text) | Self::String(text) => text,
        }
    }
}

struct RequestHandler {
    /// Tells this handler from a later one under the same id.
    generation: u64,
    task: AbortHandle,
}

#[derive(Default)]
struct State {
    pending: HashMap<String, PendingRequest>,
    next_request_id: u64,
    termination_handled: bool,
    termination_failure: Option<CodexAppServerError>,
    request_handlers: HashMap<RequestKey, RequestHandler>,
    next_generation: u64,
    consecutive_stray_lines: usize,
}

/// The stray line as log text, cut to `MAX_LOGGED_STRAY_LINE_CHARS` characters.
fn capped_line(line: &str) -> String {
    match line.char_indices().nth(MAX_LOGGED_STRAY_LINE_CHARS) {
        Some((index, _)) => format!("{}…", &line[..index]),
        None => line.to_owned(),
    }
}

struct Shared {
    state: Mutex<State>,
    /// `None` once the protocol has ended.
    outgoing: Mutex<Option<mpsc::UnboundedSender<String>>>,
    terminated: watch::Sender<bool>,
    incoming_notifications: SlidingQueue<CodexAppServerIncomingNotification>,
    incoming_requests: SlidingQueue<CodexAppServerIncomingRequest>,
    termination_error: Mutex<Option<BoxFuture<'static, CodexAppServerError>>>,
    log_incoming: bool,
    log_outgoing: bool,
    logger: Option<CodexAppServerProtocolLogger>,
    log_error: LogError,
    on_notification: Option<OnNotification>,
    on_request: Option<OnRequest>,
    on_termination: Mutex<Option<Box<dyn FnOnce(CodexAppServerError) + Send + Sync>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `CodexAppServerPatchedProtocol`.
pub struct CodexAppServerPatchedProtocol {
    shared: Arc<Shared>,
    reader: AbortHandle,
    writer: AbortHandle,
}

/// `makeCodexAppServerPatchedProtocol`. Must run inside a tokio runtime.
pub fn make_codex_app_server_patched_protocol(
    options: CodexAppServerPatchedProtocolOptions,
) -> CodexAppServerPatchedProtocol {
    let (sender, outgoing) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            next_request_id: 1,
            ..State::default()
        }),
        outgoing: Mutex::new(Some(sender)),
        terminated: watch::Sender::new(false),
        incoming_notifications: SlidingQueue::new(),
        incoming_requests: SlidingQueue::new(),
        termination_error: Mutex::new(options.termination_error),
        log_incoming: options.log_incoming,
        log_outgoing: options.log_outgoing,
        logger: options.logger,
        log_error: options.log_error,
        on_notification: options.on_notification,
        on_request: options.on_request,
        on_termination: Mutex::new(options.on_termination),
    });
    let max_message_bytes = options
        .max_incoming_message_bytes
        .unwrap_or(MAX_INCOMING_MESSAGE_BYTES);
    let reader = tokio::spawn(read_input(
        Arc::clone(&shared),
        options.stdio.stdin,
        max_message_bytes,
    ));
    let writer = tokio::spawn(write_output(
        Arc::clone(&shared),
        options.stdio.stdout,
        outgoing,
    ));
    CodexAppServerPatchedProtocol {
        shared,
        reader: reader.abort_handle(),
        writer: writer.abort_handle(),
    }
}

impl Drop for CodexAppServerPatchedProtocol {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
        for (_, handler) in lock(&self.shared.state).request_handlers.drain() {
            handler.task.abort();
        }
    }
}

impl CodexAppServerPatchedProtocol {
    /// The next item of `incomingNotifications`.
    pub async fn take_incoming_notification(&self) -> CodexAppServerIncomingNotification {
        self.shared.incoming_notifications.take().await
    }

    /// The next item of `incomingRequests`.
    pub async fn take_incoming_request(&self) -> CodexAppServerIncomingRequest {
        self.shared.incoming_requests.take().await
    }

    /// `request`. A dropped call forgets the request, and a late answer to it is ignored.
    pub async fn request(
        &self,
        method: &str,
        payload: Option<&Value>,
    ) -> Result<Option<Value>, CodexAppServerError> {
        self.request_then(method, payload, None).await
    }

    /// [`Self::request`], with something to do on its result.
    pub async fn request_then(
        &self,
        method: &str,
        payload: Option<&Value>,
        on_result: Option<OnResult>,
    ) -> Result<Option<Value>, CodexAppServerError> {
        let (deferred, response) = oneshot::channel();
        let request_id = {
            let mut state = lock(&self.shared.state);
            let request_id = state.next_request_id;
            state.next_request_id += 1;
            state.pending.insert(
                request_id.to_string(),
                PendingRequest {
                    deferred,
                    method: method.to_owned(),
                    on_result,
                },
            );
            request_id
        };
        let _remove_pending = RemovePending {
            shared: &self.shared,
            request_id: request_id.to_string(),
        };
        self.shared
            .offer_outgoing(encode_request(request_id, method, payload))
            .await?;
        response
            .await
            .unwrap_or(Err(CodexAppServerError::InputStreamEnded))
    }

    /// `notify`.
    pub async fn notify(
        &self,
        method: &str,
        payload: Option<&Value>,
    ) -> Result<(), CodexAppServerError> {
        self.shared
            .offer_outgoing(encode_notification(method, payload))
            .await
    }

    /// `respond`.
    pub async fn respond(
        &self,
        request_id: &JsonRpcId,
        result: Option<&Value>,
    ) -> Result<(), CodexAppServerError> {
        self.shared
            .offer_outgoing(encode_result(request_id, result))
            .await
    }

    /// `respondError`.
    pub async fn respond_error(
        &self,
        request_id: &JsonRpcId,
        error: &CodexAppServerRequestError,
    ) -> Result<(), CodexAppServerError> {
        self.shared.respond_error(request_id, error).await
    }
}

struct RemovePending<'a> {
    shared: &'a Shared,
    request_id: String,
}

impl Drop for RemovePending<'_> {
    fn drop(&mut self) {
        lock(&self.shared.state).pending.remove(&self.request_id);
    }
}

impl Shared {
    fn termination_failure(&self) -> Option<CodexAppServerError> {
        lock(&self.state).termination_failure.clone()
    }

    async fn log_protocol(
        &self,
        direction: CodexAppServerProtocolLogDirection,
        stage: CodexAppServerProtocolLogStage,
        payload: impl FnOnce() -> Value,
    ) {
        let enabled = match direction {
            CodexAppServerProtocolLogDirection::Incoming => self.log_incoming,
            CodexAppServerProtocolLogDirection::Outgoing => self.log_outgoing,
        };
        if let Some(logger) = self.logger.as_ref().filter(|_| enabled) {
            logger(CodexAppServerProtocolLogEvent {
                direction,
                stage,
                payload: payload(),
            })
            .await;
        }
    }

    /// `offerOutgoing`, with the message already encoded.
    async fn offer_outgoing(&self, encoded: String) -> Result<(), CodexAppServerError> {
        use CodexAppServerProtocolLogDirection::Outgoing;

        if let Some(failure) = self.termination_failure() {
            return Err(failure);
        }
        self.log_protocol(Outgoing, CodexAppServerProtocolLogStage::Decoded, || {
            serde_json::from_str(&encoded).unwrap_or(Value::Null)
        })
        .await;
        self.log_protocol(Outgoing, CodexAppServerProtocolLogStage::Raw, || {
            Value::String(encoded.clone())
        })
        .await;
        let accepted = lock(&self.outgoing)
            .as_ref()
            .is_some_and(|outgoing| outgoing.send(encoded).is_ok());
        if accepted {
            Ok(())
        } else {
            Err(self
                .termination_failure()
                .unwrap_or(CodexAppServerError::InputStreamEnded))
        }
    }

    async fn respond_error(
        &self,
        request_id: &JsonRpcId,
        error: &CodexAppServerRequestError,
    ) -> Result<(), CodexAppServerError> {
        self.offer_outgoing(encode_error(request_id, &error.to_protocol_error()))
            .await
    }

    /// `handleTermination`: only the first caller has an effect.
    async fn handle_termination(&self, classify: impl Future<Output = CodexAppServerError>) {
        {
            let mut state = lock(&self.state);
            if state.termination_handled {
                return;
            }
            state.termination_handled = true;
        }
        let error = classify.await;
        let (pending, handlers) = {
            let mut state = lock(&self.state);
            state.termination_failure = Some(error.clone());
            (
                std::mem::take(&mut state.pending),
                std::mem::take(&mut state.request_handlers),
            )
        };
        for request in pending.into_values() {
            let _ = request.deferred.send(Err(error.clone()));
        }
        // The writer still writes what is queued, then closes the app-server's stdin.
        lock(&self.outgoing).take();
        self.terminated.send_replace(true);
        for handler in handlers.into_values() {
            handler.task.abort();
        }
        let on_termination = lock(&self.on_termination).take();
        if let Some(on_termination) = on_termination {
            on_termination(error);
        }
    }

    /// `exitStatusOr`. stdout can end before the exit of a crashed process is known, so wait
    /// briefly for the exit status. Pipes can also close while the process keeps running, so the
    /// wait must not hang pending requests.
    async fn exit_status_or(&self, fallback: CodexAppServerError) -> CodexAppServerError {
        let termination_error = lock(&self.termination_error).take();
        match termination_error {
            Some(termination_error) => tokio::time::timeout(EXIT_STATUS_GRACE, termination_error)
                .await
                .unwrap_or(fallback),
            None => fallback,
        }
    }

    fn handle_response(&self, id: &JsonRpcId, result: Option<Value>, error: Option<JsonRpcError>) {
        let request_id = RequestKey::new(id).into_text();
        let Some(request) = lock(&self.state).pending.remove(&request_id) else {
            return;
        };
        if let (None, Some(result), Some(on_result)) = (&error, &result, request.on_result) {
            on_result(result);
        }
        let _ = request.deferred.send(match error {
            Some(error) => Err(CodexAppServerRequestError::from_protocol_error(
                error,
                &request.method,
                &request_id,
            )
            .into()),
            None => Ok(result),
        });
    }

    /// `false` when this handler no longer owns its request.
    fn finish_request_handler(&self, key: &RequestKey, generation: u64) -> bool {
        let mut state = lock(&self.state);
        let owned = state
            .request_handlers
            .get(key)
            .is_some_and(|handler| handler.generation == generation);
        if owned {
            state.request_handlers.remove(key);
        }
        owned
    }

    async fn handle_request(self: &Arc<Self>, request: CodexAppServerIncomingRequest) {
        self.incoming_requests.offer(request.clone());
        let Some(on_request) = self.on_request.clone() else {
            return;
        };
        let request_id = request.id.clone();
        if !self.start_request_handler(on_request, request) {
            // This only fails once the protocol has ended, and then nobody waits for the answer.
            let _ = self
                .respond_error(
                    &request_id,
                    &CodexAppServerRequestError::overloaded(Some(
                        "Too many Codex requests are already active.",
                    )),
                )
                .await;
        }
    }

    /// `false` when `MAX_BUFFERED_RAW_MESSAGES` handlers are already active.
    fn start_request_handler(
        self: &Arc<Self>,
        on_request: OnRequest,
        request: CodexAppServerIncomingRequest,
    ) -> bool {
        let key = RequestKey::new(&request.id);
        // Held until the handler is registered, so a handler that ends at once finds its entry.
        let mut state = lock(&self.state);
        if state.termination_failure.is_some() {
            return true;
        }
        if state.request_handlers.len() >= MAX_BUFFERED_RAW_MESSAGES {
            return false;
        }
        state.next_generation += 1;
        let generation = state.next_generation;
        let task = tokio::spawn({
            let shared = Arc::clone(self);
            let key = key.clone();
            async move {
                shared
                    .run_request_handler(on_request, request, key, generation)
                    .await
            }
        })
        .abort_handle();
        if let Some(replaced) = state
            .request_handlers
            .insert(key, RequestHandler { generation, task })
        {
            replaced.task.abort();
        }
        true
    }

    async fn run_request_handler(
        &self,
        on_request: OnRequest,
        request: CodexAppServerIncomingRequest,
        key: RequestKey,
        generation: u64,
    ) {
        let CodexAppServerIncomingRequest { id, method, .. } = request.clone();
        let outcome = on_request(request).await;
        if !self.finish_request_handler(&key, generation) {
            return;
        }
        let error = match outcome {
            Ok(result) => {
                let _ = self
                    .offer_outgoing(encode_result(&id, result.as_ref()))
                    .await;
                return;
            }
            Err(CodexHandlerFailure::Fail(error)) => {
                CodexAppServerRequestError::from_app_server_error(error, &method)
            }
            // Codex waits for an answer regardless.
            Err(CodexHandlerFailure::Die(_)) => {
                let method = if SERVER_REQUEST_METHODS.contains(&method.as_str()) {
                    method.as_str()
                } else {
                    "unknown"
                };
                (self.log_error)("Codex request handler failed", json!({ "method": method }));
                CodexAppServerRequestError::internal_error(None)
            }
        };
        let _ = self.respond_error(&id, &error).await;
    }

    /// `releaseResolvedRequest`. Codex settles requests itself when their turn ends; a handler
    /// still waiting would hold its slot.
    fn release_resolved_request(&self, notification: &CodexAppServerIncomingNotification) {
        if notification.method != "serverRequest/resolved" {
            return;
        }
        let id = match notification
            .params
            .as_ref()
            .and_then(|params| params.get("requestId"))
        {
            Some(Value::Number(number)) => JsonRpcId::Number(number.clone()),
            Some(Value::String(text)) => JsonRpcId::String(text.clone()),
            _ => return,
        };
        if let Some(handler) = lock(&self.state)
            .request_handlers
            .remove(&RequestKey::new(&id))
        {
            handler.task.abort();
        }
    }

    async fn handle_notification(
        &self,
        notification: CodexAppServerIncomingNotification,
    ) -> Result<(), CodexAppServerError> {
        self.release_resolved_request(&notification);
        self.incoming_notifications.offer(notification.clone());
        match &self.on_notification {
            Some(on_notification) => on_notification(notification).await.map_err(|cause| {
                CodexAppServerError::transport(
                    CodexAppServerTransportOperation::ReadInputStream,
                    cause,
                )
            }),
            None => Ok(()),
        }
    }

    /// `skipStrayLine`: a stray stdout line costs only that line, until the stream is only noise.
    fn skip_stray_line(
        &self,
        line: &str,
        error: &CodexAppServerProtocolParseError,
    ) -> Result<(), CodexAppServerError> {
        {
            let mut state = lock(&self.state);
            state.consecutive_stray_lines += 1;
            if state.consecutive_stray_lines > MAX_CONSECUTIVE_STRAY_LINES {
                return Err(error.clone().into());
            }
        }
        let mut annotations = json!({
            "operation": error.operation.as_str(),
            "line": capped_line(line),
            "lineLength": line.len(),
        });
        if let Some(payload_kind) = error.payload_kind {
            annotations["payloadKind"] = json!(payload_kind);
        }
        if let Some(present_fields) = &error.present_fields {
            annotations["presentFields"] = json!(present_fields);
        }
        (self.log_error)(
            "Skipped a Codex App Server stdout line that is not JSON-RPC",
            annotations,
        );
        Ok(())
    }

    fn note_routable_message(&self) {
        lock(&self.state).consecutive_stray_lines = 0;
    }

    async fn route_message(
        self: &Arc<Self>,
        message: Value,
        line: &str,
    ) -> Result<(), CodexAppServerError> {
        if self.termination_failure().is_some() {
            return Ok(());
        }
        match classify(message) {
            IncomingMessage::Request { id, method, params } => {
                self.note_routable_message();
                self.handle_request(CodexAppServerIncomingRequest { id, method, params })
                    .await;
                Ok(())
            }
            IncomingMessage::Notification { method, params } => {
                self.note_routable_message();
                self.handle_notification(CodexAppServerIncomingNotification { method, params })
                    .await
            }
            IncomingMessage::Response { id, result, error } => {
                self.note_routable_message();
                self.handle_response(&id, result, error);
                Ok(())
            }
            IncomingMessage::Unroutable(message) => {
                let error = CodexAppServerProtocolParseError::from_unroutable_message(&message);
                self.skip_stray_line(line, &error)
            }
        }
    }

    /// `handleLine`; the decoder leaves blank lines out.
    async fn handle_line(self: &Arc<Self>, line: String) -> Result<(), CodexAppServerError> {
        use CodexAppServerProtocolLogDirection::Incoming;

        self.log_protocol(Incoming, CodexAppServerProtocolLogStage::Raw, || {
            Value::String(line.clone())
        })
        .await;
        match serde_json::from_str::<Value>(&line) {
            Ok(message) => {
                self.log_protocol(Incoming, CodexAppServerProtocolLogStage::Decoded, || {
                    message.clone()
                })
                .await;
                self.route_message(message, &line).await
            }
            Err(cause) => {
                let error = CodexAppServerProtocolParseError::from_json_error(&cause);
                self.log_protocol(
                    Incoming,
                    CodexAppServerProtocolLogStage::DecodeFailed,
                    || error.log_payload(),
                )
                .await;
                self.skip_stray_line(&line, &error)
            }
        }
    }
}

async fn read_input(
    shared: Arc<Shared>,
    mut stdin: BoxStream<'static, Result<Vec<u8>, String>>,
    max_message_bytes: usize,
) {
    let mut terminated = shared.terminated.subscribe();
    let read_error = |cause: String| {
        CodexAppServerError::transport(CodexAppServerTransportOperation::ReadInputStream, cause)
    };
    let read_lines = async {
        let mut decoder = LineDecoder::new(max_message_bytes);
        let mut lines = Vec::new();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = terminated.wait_for(|terminated| *terminated) => return Ok(false),
                chunk = stdin.next() => chunk,
            };
            let Some(chunk) = chunk else { break };
            let pushed = decoder.push(&chunk.map_err(read_error)?, &mut lines);
            for line in lines.drain(..) {
                shared.handle_line(line).await?;
            }
            pushed.map_err(|error| read_error(error.to_string()))?;
        }
        if let Some(line) = decoder.finish() {
            shared.handle_line(line).await?;
        }
        Ok(true)
    };
    match read_lines.await {
        Ok(true) => {
            shared
                .handle_termination(shared.exit_status_or(CodexAppServerError::InputStreamEnded))
                .await;
        }
        Ok(false) => {}
        Err(error) => shared.handle_termination(std::future::ready(error)).await,
    }
}

async fn write_output(
    shared: Arc<Shared>,
    mut stdout: Box<dyn AsyncWrite + Send + Unpin>,
    mut outgoing: mpsc::UnboundedReceiver<String>,
) {
    let write_all = async {
        while let Some(message) = outgoing.recv().await {
            stdout.write_all(message.as_bytes()).await?;
            stdout.flush().await?;
        }
        stdout.shutdown().await
    };
    if let Err(error) = write_all.await {
        // Writing to a process that already exited fails with EPIPE; report the exit.
        shared
            .handle_termination(shared.exit_status_or(CodexAppServerError::transport(
                CodexAppServerTransportOperation::WriteOutputStream,
                error.to_string(),
            )))
            .await;
    }
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
