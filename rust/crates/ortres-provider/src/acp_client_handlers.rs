#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! The handlers of `packages/effect-acp/src/client.ts` (`make` and its `handle…` members) with
//! `isolateNotificationHandler`, `runHandler` and the extension decoders of `_internal/shared.ts`.
//!
//! Effect checks a handler's answer against the method's schema; here it goes out as given.

use std::collections::{HashMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::pin::pin;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::{FutureExt, poll};
use serde_json::{Map, Value, json};
use tokio::io::AsyncWrite;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::acp_client::{AcpAgentMethods, AcpClientState};
use crate::acp_connection::{
    AcpConnection, AcpConnectionOptions, AcpIncomingNotification, AcpLogFn, AcpRawNotifications,
    AcpRpcError, AcpServerRequest, lock,
};
use crate::acp_decode::{
    decode_client_request, decode_elicitation_request, decode_message_mcp_notification,
};
use crate::acp_normalize_setup::normalize_permission_request;
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpStdout;
use crate::server_acp_session_router::{
    AcpClient, AcpError, AcpRequestContext, ExtRequest, Notify, RequestHandler,
    UnknownExtNotificationHandler, UnknownExtRequestHandler,
};

const REQUEST_PERMISSION: &str = "session/request_permission";
const ELICITATION: &str = "elicitation/create";
const LEGACY_ELICITATION: &str = "session/elicitation";
/// Recorded Devin 2026-09-10 called the older underscore method.
const UNSTABLE_ELICITATION: &str = "_session/elicitation";
const MCP_CONNECT: &str = "mcp/connect";
const MCP_MESSAGE: &str = "mcp/message";
const MCP_DISCONNECT: &str = "mcp/disconnect";
const READ_TEXT_FILE: &str = "fs/read_text_file";
const WRITE_TEXT_FILE: &str = "fs/write_text_file";
const TERMINAL_CREATE: &str = "terminal/create";
const TERMINAL_OUTPUT: &str = "terminal/output";
const TERMINAL_RELEASE: &str = "terminal/release";
const TERMINAL_WAIT_FOR_EXIT: &str = "terminal/wait_for_exit";
const TERMINAL_KILL: &str = "terminal/kill";

/// The methods of `CompatClientRpcs`. An extension handler never sees them.
const CLIENT_METHODS: [&str; 14] = [
    REQUEST_PERMISSION,
    ELICITATION,
    LEGACY_ELICITATION,
    UNSTABLE_ELICITATION,
    MCP_CONNECT,
    MCP_MESSAGE,
    MCP_DISCONNECT,
    READ_TEXT_FILE,
    WRITE_TEXT_FILE,
    TERMINAL_CREATE,
    TERMINAL_OUTPUT,
    TERMINAL_RELEASE,
    TERMINAL_WAIT_FOR_EXIT,
    TERMINAL_KILL,
];

fn log(sink: Option<&AcpLogFn>, message: &str) {
    match sink {
        Some(sink) => sink(message, json!({})),
        None => eprintln!("{message}"),
    }
}

/// `isolateNotificationHandler`: an error is the handler's own business, a panic is a bug.
async fn isolate_notification_handler(
    handled: impl Future<Output = Result<(), AcpError>>,
    sink: Option<&AcpLogFn>,
) {
    if AssertUnwindSafe(handled).catch_unwind().await.is_err() {
        log(sink, "ACP notification handler failed");
    }
}

/// `runHandler`.
async fn run_handler(
    handler: Option<RequestHandler>,
    payload: Value,
    method: &str,
    context: AcpRequestContext,
    sink: Option<&AcpLogFn>,
) -> Result<Value, AcpRpcError> {
    let Some(handler) = handler else {
        return Err(AcpError::method_not_found(method).to_protocol_error());
    };
    let handled = AssertUnwindSafe(async { handler(payload, context).await })
        .catch_unwind()
        .await;
    match handled {
        Ok(response) => response
            .map_err(|error| AcpError::from_core_handler_error(error, method).to_protocol_error()),
        Err(_) => {
            log(sink, &format!("ACP request handler failed for '{method}'"));
            Err(AcpError::internal_error(None, None).to_protocol_error())
        }
    }
}

/// `decodeExtRequestRegistration`. `decode` fails with where the payload is wrong, not with what
/// it holds.
pub fn decode_ext_request_registration<A: 'static>(
    method: &str,
    decode: impl Fn(Value) -> Result<A, String> + Send + Sync + 'static,
    handler: impl Fn(A, AcpRequestContext) -> BoxFuture<'static, Result<Value, AcpError>>
    + Send
    + Sync
    + 'static,
) -> ExtRequest {
    let method = method.to_owned();
    Arc::new(move |payload, context| match decode(payload) {
        Ok(payload) => handler(payload, context),
        Err(cause) => {
            let error = AcpError::invalid_extension_payload(&method, cause);
            Box::pin(std::future::ready(Err(error)))
        }
    })
}

/// `decodeExtNotificationRegistration`. See [`decode_ext_request_registration`].
pub fn decode_ext_notification_registration<A: 'static>(
    method: &str,
    decode: impl Fn(Value) -> Result<A, String> + Send + Sync + 'static,
    handler: impl Fn(A) -> BoxFuture<'static, Result<(), AcpError>> + Send + Sync + 'static,
) -> Notify {
    let method = method.to_owned();
    Arc::new(move |payload| match decode(payload) {
        Ok(payload) => handler(payload),
        Err(cause) => {
            let error = AcpError::protocol_parse(
                "decode-notification-payload",
                Some(&method),
                None,
                Some(cause.clone()),
                cause,
            );
            Box::pin(std::future::ready(Err(error)))
        }
    })
}

#[derive(Default)]
struct Subscription {
    handlers: Vec<Notify>,
    pending: VecDeque<Value>,
}

/// `BufferedNotificationHandler`: keeps notifications until the first handler is there.
#[derive(Default)]
struct BufferedNotifications {
    subscription: Mutex<Subscription>,
    /// Held while handlers run, so what is buffered goes out before what arrives meanwhile.
    delivering: tokio::sync::Mutex<()>,
}

impl BufferedNotifications {
    /// Whether buffered notifications now wait for [`Self::deliver`].
    fn subscribe(&self, handler: Notify) -> bool {
        let mut subscription = lock(&self.subscription);
        subscription.handlers.push(handler);
        !subscription.pending.is_empty()
    }

    fn buffer(&self, notification: Value) {
        lock(&self.subscription).pending.push_back(notification);
    }

    fn next(&self) -> Option<(Value, Vec<Notify>)> {
        let mut subscription = lock(&self.subscription);
        if subscription.handlers.is_empty() {
            return None;
        }
        let notification = subscription.pending.pop_front()?;
        Some((notification, subscription.handlers.clone()))
    }

    async fn deliver(&self, sink: Option<&AcpLogFn>) {
        let _delivering = self.delivering.lock().await;
        while let Some((notification, handlers)) = self.next() {
            for handler in handlers {
                let handled = async { handler(notification.clone()).await };
                isolate_notification_handler(handled, sink).await;
            }
        }
    }
}

#[derive(Default)]
struct Registrations {
    /// By method; the three elicitation methods share `ELICITATION`.
    requests: HashMap<&'static str, RequestHandler>,
    ext_requests: HashMap<String, ExtRequest>,
    ext_notifications: HashMap<String, Notify>,
    unknown_ext_request: Option<UnknownExtRequestHandler>,
    unknown_ext_notification: Option<UnknownExtNotificationHandler>,
}

struct Handlers {
    state: AcpClientState,
    registrations: Mutex<Registrations>,
    session_update: BufferedNotifications,
    elicitation_complete: BufferedNotifications,
    log: Option<AcpLogFn>,
}

impl Handlers {
    fn sink(&self) -> Option<&AcpLogFn> {
        self.log.as_ref()
    }

    /// `dispatchNotification`.
    async fn notification(&self, notification: &AcpIncomingNotification) -> Result<(), AcpError> {
        match notification {
            AcpIncomingNotification::SessionUpdate { params } => {
                self.session_update.buffer(params.clone());
                let mut delivered = pin!(self.session_update.deliver(self.sink()));
                // Node resumes the prompt only after the handlers ran up to their first wait, so
                // whoever awaits the prompt finds this update handled. A handler that waits, maybe
                // for that prompt, does not hold it back.
                let waiting = poll!(delivered.as_mut()).is_pending();
                self.state.complete_prompt(params);
                if waiting {
                    delivered.await;
                }
                Ok(())
            }
            AcpIncomingNotification::ElicitationComplete { params, .. } => {
                self.elicitation_complete.buffer(params.clone());
                self.elicitation_complete.deliver(self.sink()).await;
                Ok(())
            }
            AcpIncomingNotification::ExtNotification { method, params } => {
                let (handler, unknown) = {
                    let registrations = lock(&self.registrations);
                    (
                        registrations.ext_notifications.get(method).cloned(),
                        registrations.unknown_ext_notification.clone(),
                    )
                };
                match (handler, unknown) {
                    (Some(handler), _) => handler(params.clone()).await,
                    (None, Some(unknown)) => unknown(method.clone(), params.clone()).await,
                    (None, None) => Ok(()),
                }
            }
        }
    }

    /// `dispatchExtRequest`.
    async fn ext_request(
        &self,
        method: String,
        params: Value,
        context: AcpRequestContext,
    ) -> Result<Value, AcpError> {
        let (handler, unknown) = {
            let registrations = lock(&self.registrations);
            (
                registrations.ext_requests.get(&method).cloned(),
                registrations.unknown_ext_request.clone(),
            )
        };
        match (handler, unknown) {
            (Some(handler), _) => handler(params, context).await,
            (None, Some(unknown)) => unknown(method, params, context).await,
            (None, None) => Err(AcpError::method_not_found(&method)),
        }
    }

    /// `layerClientHandler`.
    async fn request(
        &self,
        method: &str,
        params: Value,
        context: AcpRequestContext,
    ) -> Result<Value, AcpRpcError> {
        let payload = self.request_payload(method, &params, &context)?;
        let legacy_elicitation = matches!(method, LEGACY_ELICITATION | UNSTABLE_ELICITATION);
        let slot = if legacy_elicitation {
            ELICITATION
        } else {
            method
        };
        let handler = lock(&self.registrations).requests.get(slot).cloned();
        let response = run_handler(handler, payload, method, context, self.sink()).await?;
        Ok(match method {
            _ if legacy_elicitation => legacy_elicitation_response(response),
            WRITE_TEXT_FILE | TERMINAL_KILL | TERMINAL_RELEASE if response.is_null() => json!({}),
            _ => response,
        })
    }

    fn request_payload(
        &self,
        method: &str,
        params: &Value,
        context: &AcpRequestContext,
    ) -> Result<Value, AcpRpcError> {
        if method == ELICITATION {
            let request = decode_elicitation_request(params).map_err(|cause| {
                AcpError::invalid_extension_payload(method, cause.to_string()).to_protocol_error()
            })?;
            let mode = request["mode"].as_str().unwrap_or_default();
            if !self.state.allows_elicitation(mode) {
                let message =
                    format!("Elicitation mode '{mode}' was not advertised by the client.");
                return Err(AcpError::invalid_params(message).to_protocol_error());
            }
            return Ok(request);
        }
        // Effect's RPC server answers params it cannot decode as a defect.
        let payload = decode_client_request(method, params)
            .map_err(|_| AcpError::internal_error(None, None).to_protocol_error())?;
        if method == REQUEST_PERMISSION && payload.get("toolCall").is_none() {
            return Ok(normalize_permission_request(&payload, &context.request_id));
        }
        Ok(payload)
    }
}

fn legacy_elicitation_response(response: Value) -> Value {
    let Value::Object(mut action) = response else {
        return json!({ "action": response });
    };
    let meta = action.shift_remove("_meta");
    let mut wrapped = Map::new();
    wrapped.insert("action".to_owned(), Value::Object(action));
    if let Some(meta) = meta {
        wrapped.insert("_meta".to_owned(), meta);
    }
    Value::Object(wrapped)
}

/// `RpcServer.make`: every request runs on its own, so one that waits for the user holds nothing
/// up. They stop when the connection ends.
async fn serve_requests(
    connection: AcpConnection,
    mut requests: mpsc::UnboundedReceiver<AcpServerRequest>,
    handlers: Arc<Handlers>,
) {
    let mut running = JoinSet::new();
    loop {
        let request = tokio::select! {
            request = requests.recv() => request,
            Some(_) = running.join_next() => continue,
        };
        let Some(AcpServerRequest { id, method, params }) = request else {
            return;
        };
        let connection = connection.clone();
        let handlers = Arc::clone(&handlers);
        running.spawn(async move {
            let context = AcpRequestContext {
                request_id: id.identity(),
                method: method.clone(),
            };
            let response = handlers.request(&method, params, context).await;
            // `on_outgoing_response_failure` reports an answer that was not sent.
            let _ = connection.answer(&id, response).await;
        });
    }
}

/// `AcpClient`. Dropping it closes the connection, whoever still holds its agent methods.
pub struct AcpConnectionClient {
    connection: AcpConnection,
    agent: AcpAgentMethods,
    handlers: Arc<Handlers>,
    runtime: Handle,
}

impl Drop for AcpConnectionClient {
    fn drop(&mut self) {
        self.connection.request_shutdown();
    }
}

impl AcpConnectionClient {
    /// `AcpClient.make`. The client sets `server_request_methods`, `on_notification` and
    /// `on_ext_request` itself, and `transform_session_update` gets updates already normalized.
    /// Must be called on a tokio runtime.
    pub fn make(
        input: AcpStdout,
        output: impl AsyncWrite + Unpin + Send + 'static,
        options: AcpConnectionOptions,
    ) -> Self {
        let state = AcpClientState::default();
        let handlers = Arc::new(Handlers {
            state: state.clone(),
            registrations: Mutex::default(),
            session_update: BufferedNotifications::default(),
            elicitation_complete: BufferedNotifications::default(),
            log: options.log_warning.clone(),
        });
        let on_notification = Arc::clone(&handlers);
        let on_ext_request = Arc::clone(&handlers);
        let normalizer = state.clone();
        let transform = options.transform_session_update;
        let options = AcpConnectionOptions {
            server_request_methods: CLIENT_METHODS.map(str::to_owned).into(),
            transform_session_update: Some(Arc::new(move |notification| {
                let normalized = normalizer.normalize_update(&notification);
                match &transform {
                    Some(transform) => transform(normalized),
                    None => normalized,
                }
            })),
            on_notification: Some(Arc::new(move |notification| {
                let handlers = Arc::clone(&on_notification);
                Box::pin(async move { handlers.notification(&notification).await })
            })),
            on_ext_request: Some(Arc::new(move |method, params, context| {
                let handlers = Arc::clone(&on_ext_request);
                Box::pin(async move { handlers.ext_request(method, params, context).await })
            })),
            ..options
        };
        let (connection, requests) = AcpConnection::connect_with(input, output, options);
        tokio::spawn(serve_requests(
            connection.clone(),
            requests,
            Arc::clone(&handlers),
        ));
        Self {
            agent: AcpAgentMethods::new(connection.clone(), state),
            connection,
            handlers,
            runtime: Handle::current(),
        }
    }

    /// Closes the connection and forgets the handlers, which often hold their client.
    pub async fn close(&self) {
        self.connection.shutdown().await;
        *lock(&self.handlers.registrations) = Registrations::default();
        for buffered in [
            &self.handlers.session_update,
            &self.handlers.elicitation_complete,
        ] {
            *lock(&buffered.subscription) = Subscription::default();
        }
    }

    pub fn agent(&self) -> &AcpAgentMethods {
        &self.agent
    }

    pub fn connection(&self) -> &AcpConnection {
        &self.connection
    }

    /// `raw.notifications`.
    pub fn raw_notifications(&self) -> AcpRawNotifications {
        self.connection.raw_notifications()
    }

    /// `raw.request`.
    pub async fn raw_request(&self, method: &str, payload: Value) -> Result<Value, AcpError> {
        self.connection
            .start_ext_request(method, payload)
            .await?
            .wait()
            .await
    }

    /// `raw.notify`.
    pub async fn raw_notify(&self, method: &str, payload: Value) -> Result<(), AcpError> {
        self.connection.send_notification(method, payload).await
    }

    /// Returns once the handlers registered so far got everything that was buffered for them. In
    /// Node `handleSessionUpdate` and `handleElicitationComplete` wait for that themselves.
    pub async fn deliver_buffered(&self) {
        let sink = self.handlers.sink();
        self.handlers.session_update.deliver(sink).await;
        self.handlers.elicitation_complete.deliver(sink).await;
    }

    fn register(&self, method: &'static str, handler: RequestHandler) {
        lock(&self.handlers.registrations)
            .requests
            .insert(method, handler);
    }

    fn deliver_later(&self, buffered: fn(&Handlers) -> &BufferedNotifications) {
        let handlers = Arc::clone(&self.handlers);
        self.runtime
            .spawn(async move { buffered(&handlers).deliver(handlers.sink()).await });
    }
}

impl AcpClient for AcpConnectionClient {
    fn handle_request_permission(&self, handler: RequestHandler) {
        self.register(REQUEST_PERMISSION, handler);
    }

    fn handle_elicitation(&self, handler: RequestHandler) {
        self.register(ELICITATION, handler);
    }

    fn handle_mcp_connect(&self, handler: RequestHandler) {
        self.register(MCP_CONNECT, handler);
    }

    fn handle_mcp_message(&self, handler: RequestHandler) {
        self.register(MCP_MESSAGE, handler);
    }

    fn handle_mcp_disconnect(&self, handler: RequestHandler) {
        self.register(MCP_DISCONNECT, handler);
    }

    fn handle_read_text_file(&self, handler: RequestHandler) {
        self.register(READ_TEXT_FILE, handler);
    }

    fn handle_write_text_file(&self, handler: RequestHandler) {
        self.register(WRITE_TEXT_FILE, handler);
    }

    fn handle_create_terminal(&self, handler: RequestHandler) {
        self.register(TERMINAL_CREATE, handler);
    }

    fn handle_terminal_output(&self, handler: RequestHandler) {
        self.register(TERMINAL_OUTPUT, handler);
    }

    fn handle_terminal_wait_for_exit(&self, handler: RequestHandler) {
        self.register(TERMINAL_WAIT_FOR_EXIT, handler);
    }

    fn handle_terminal_kill(&self, handler: RequestHandler) {
        self.register(TERMINAL_KILL, handler);
    }

    fn handle_terminal_release(&self, handler: RequestHandler) {
        self.register(TERMINAL_RELEASE, handler);
    }

    fn handle_mcp_notification(&self, handler: Notify) {
        let decoded: Notify =
            Arc::new(
                move |params| match decode_message_mcp_notification(&params) {
                    Ok(params) => handler(params),
                    Err(_) => {
                        let error = AcpError::invalid_params("Invalid params");
                        Box::pin(std::future::ready(Err(error)))
                    }
                },
            );
        self.handle_ext_notification(MCP_MESSAGE, decoded);
    }

    fn handle_session_update(&self, handler: Notify) {
        if self.handlers.session_update.subscribe(handler) {
            self.deliver_later(|handlers| &handlers.session_update);
        }
    }

    fn handle_elicitation_complete(&self, handler: Notify) {
        if self.handlers.elicitation_complete.subscribe(handler) {
            self.deliver_later(|handlers| &handlers.elicitation_complete);
        }
    }

    fn handle_unknown_ext_request(&self, handler: UnknownExtRequestHandler) {
        lock(&self.handlers.registrations).unknown_ext_request = Some(handler);
    }

    fn handle_unknown_ext_notification(&self, handler: UnknownExtNotificationHandler) {
        lock(&self.handlers.registrations).unknown_ext_notification = Some(handler);
    }

    fn handle_ext_request(&self, method: &str, handler: ExtRequest) {
        lock(&self.handlers.registrations)
            .ext_requests
            .insert(method.to_owned(), handler);
    }

    fn handle_ext_notification(&self, method: &str, handler: Notify) {
        lock(&self.handlers.registrations)
            .ext_notifications
            .insert(method.to_owned(), handler);
    }
}

#[cfg(test)]
#[path = "acp_client_handlers_tests.rs"]
mod tests;
