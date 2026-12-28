#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/effect-codex-app-server/src/client.ts`.
//!
//! Payloads stay raw JSON: the generated schemas neither check nor strip them, so a malformed
//! notification reaches its handlers instead of being dropped with a warning.

use std::collections::HashMap;
use std::future::ready;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::Value;
use tokio::sync::watch;

use super::errors::{
    CodexAppServerError, CodexAppServerRequestError, CodexAppServerRequestOperation,
};
use super::meta::{
    CLIENT_NOTIFICATION_METHODS_WITHOUT_PARAMS, CLIENT_REQUEST_METHODS_WITHOUT_PARAMS,
    SERVER_NOTIFICATION_METHODS, SERVER_REQUEST_METHODS,
};
use super::protocol::{
    CodexAppServerIncomingNotification, CodexAppServerIncomingRequest,
    CodexAppServerPatchedProtocol, CodexAppServerPatchedProtocolOptions,
    CodexAppServerProtocolLogger, CodexAppServerStdio, CodexHandlerFailure, LogError, OnResult,
    make_codex_app_server_patched_protocol,
};
use super::stdio::{StderrTail, make_child_stdio, make_stderr_tail, make_termination_error};
use crate::node_child_process::SpawnedChild;

/// `CodexAppServerClientOptions`.
#[derive(Clone)]
pub struct CodexAppServerClientOptions {
    pub log_incoming: bool,
    pub log_outgoing: bool,
    pub logger: Option<CodexAppServerProtocolLogger>,
    pub log_error: LogError,
}

impl CodexAppServerClientOptions {
    pub fn new(log_error: LogError) -> Self {
        Self {
            log_incoming: false,
            log_outgoing: false,
            logger: None,
            log_error,
        }
    }
}

pub type ServerRequestHandler = Arc<
    dyn Fn(Option<Value>) -> BoxFuture<'static, Result<Option<Value>, CodexHandlerFailure>>
        + Send
        + Sync,
>;
/// `CodexHandlerFailure::Fail` skips the remaining handlers of that notification; `Die` ends the
/// client.
pub type ServerNotificationHandler =
    Arc<dyn Fn(Option<Value>) -> BoxFuture<'static, Result<(), CodexHandlerFailure>> + Send + Sync>;
pub type UnknownServerRequestHandler = Arc<
    dyn Fn(String, Option<Value>) -> BoxFuture<'static, Result<Option<Value>, CodexHandlerFailure>>
        + Send
        + Sync,
>;
pub type UnknownServerNotificationHandler = Arc<
    dyn Fn(String, Option<Value>) -> BoxFuture<'static, Result<(), CodexHandlerFailure>>
        + Send
        + Sync,
>;

#[derive(Default)]
struct Handlers {
    requests: HashMap<String, ServerRequestHandler>,
    notifications: HashMap<String, Vec<ServerNotificationHandler>>,
    unknown_request: Option<UnknownServerRequestHandler>,
    unknown_notification: Option<UnknownServerNotificationHandler>,
}

/// `CodexAppServerClient`. Dropping it closes the transport. A handler that needs the client must
/// hold it weakly, because the client owns its handlers.
pub struct CodexAppServerClient {
    /// The untyped transport.
    pub raw: CodexAppServerPatchedProtocol,
    handlers: Arc<Mutex<Handlers>>,
    termination: watch::Receiver<Option<CodexAppServerError>>,
    _stderr_tail: Option<StderrTail>,
}

/// `make`. Must run inside a tokio runtime.
pub fn make(
    stdio: CodexAppServerStdio,
    options: CodexAppServerClientOptions,
    termination_error: Option<BoxFuture<'static, CodexAppServerError>>,
) -> CodexAppServerClient {
    let handlers = Arc::new(Mutex::new(Handlers::default()));
    let (terminate, termination) = watch::channel(None);
    let raw = make_codex_app_server_patched_protocol(CodexAppServerPatchedProtocolOptions {
        termination_error,
        log_incoming: options.log_incoming,
        log_outgoing: options.log_outgoing,
        logger: options.logger,
        on_notification: Some({
            let handlers = Arc::clone(&handlers);
            Arc::new(move |notification| dispatch_notification(&handlers, notification))
        }),
        on_request: Some({
            let handlers = Arc::clone(&handlers);
            Arc::new(move |request| dispatch_request(&handlers, request))
        }),
        on_termination: Some(Box::new(move |error| {
            terminate.send_replace(Some(error));
        })),
        ..CodexAppServerPatchedProtocolOptions::new(stdio, options.log_error)
    });
    CodexAppServerClient {
        raw,
        handlers,
        termination,
        _stderr_tail: None,
    }
}

/// `layerChildProcess`. Takes the child's pipes; its scope stays with the caller.
pub fn layer_child_process(
    handle: &mut SpawnedChild,
    options: CodexAppServerClientOptions,
) -> CodexAppServerClient {
    let stderr_tail = make_stderr_tail(handle.stderr.take());
    let client = make(
        make_child_stdio(
            handle.stdout.take(),
            handle.scope.take_stdin(),
            stderr_tail.await_drained(),
        ),
        options,
        Some(make_termination_error(
            handle.scope.pid(),
            handle.scope.exit_code(),
            stderr_tail.read(),
        )),
    );
    CodexAppServerClient {
        _stderr_tail: Some(stderr_tail),
        ..client
    }
}

fn lock(handlers: &Mutex<Handlers>) -> MutexGuard<'_, Handlers> {
    handlers.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Effect.ignore`, which keeps defects.
fn ignore_failure(result: Result<(), CodexHandlerFailure>) -> Result<(), String> {
    match result {
        Ok(()) | Err(CodexHandlerFailure::Fail(_)) => Ok(()),
        Err(CodexHandlerFailure::Die(cause)) => Err(cause),
    }
}

/// `dispatchNotification`.
fn dispatch_notification(
    handlers: &Mutex<Handlers>,
    notification: CodexAppServerIncomingNotification,
) -> BoxFuture<'static, Result<(), String>> {
    let CodexAppServerIncomingNotification { method, params } = notification;
    if SERVER_NOTIFICATION_METHODS.contains(&method.as_str()) {
        let handlers = lock(handlers)
            .notifications
            .get(&method)
            .cloned()
            .unwrap_or_default();
        return async move {
            for handler in handlers {
                if let Err(failure) = handler(params.clone()).await {
                    return ignore_failure(Err(failure));
                }
            }
            Ok(())
        }
        .boxed();
    }
    let handler = lock(handlers).unknown_notification.clone();
    match handler {
        Some(handler) => handler(method, params).map(ignore_failure).boxed(),
        None => ready(Ok(())).boxed(),
    }
}

/// `dispatchRequest`.
fn dispatch_request(
    handlers: &Mutex<Handlers>,
    request: CodexAppServerIncomingRequest,
) -> BoxFuture<'static, Result<Option<Value>, CodexHandlerFailure>> {
    let CodexAppServerIncomingRequest { method, params, .. } = request;
    let not_found = CodexAppServerRequestError::method_not_found(&method);
    if SERVER_REQUEST_METHODS.contains(&method.as_str()) {
        if let Some(handler) = lock(handlers).requests.get(&method).cloned() {
            return handler(params);
        }
    } else if let Some(handler) = lock(handlers).unknown_request.clone() {
        return handler(method, params);
    }
    ready(Err(not_found.into())).boxed()
}

/// `encodeOptionalPayload` for a method without a payload schema.
fn reject_payload(
    methods_without_params: &[&str],
    method: &str,
    payload: Option<&Value>,
) -> Result<(), CodexAppServerError> {
    match payload {
        Some(payload) if methods_without_params.contains(&method) => {
            Err(CodexAppServerRequestError::unexpected_payload(
                method,
                CodexAppServerRequestOperation::EncodePayload,
                payload,
            )
            .into())
        }
        _ => Ok(()),
    }
}

impl CodexAppServerClient {
    /// `awaitTermination`: resolves with the error that ended the transport.
    pub async fn await_termination(&self) -> CodexAppServerError {
        let mut termination = self.termination.clone();
        if let Ok(error) = termination.wait_for(Option::is_some).await
            && let Some(error) = error.clone()
        {
            return error;
        }
        std::future::pending().await
    }

    /// `request`.
    pub async fn request(
        &self,
        method: &str,
        payload: Option<&Value>,
    ) -> Result<Option<Value>, CodexAppServerError> {
        reject_payload(&CLIENT_REQUEST_METHODS_WITHOUT_PARAMS, method, payload)?;
        self.raw.request(method, payload).await
    }

    /// [`Self::request`], with something to do on its result before what follows it is read.
    pub async fn request_then(
        &self,
        method: &str,
        payload: Option<&Value>,
        on_result: OnResult,
    ) -> Result<Option<Value>, CodexAppServerError> {
        reject_payload(&CLIENT_REQUEST_METHODS_WITHOUT_PARAMS, method, payload)?;
        self.raw
            .request_then(method, payload, Some(on_result))
            .await
    }

    /// `notify`.
    pub async fn notify(
        &self,
        method: &str,
        payload: Option<&Value>,
    ) -> Result<(), CodexAppServerError> {
        reject_payload(&CLIENT_NOTIFICATION_METHODS_WITHOUT_PARAMS, method, payload)?;
        self.raw.notify(method, payload).await
    }

    /// `handleServerRequest`: a later handler replaces an earlier one.
    pub fn handle_server_request(&self, method: &str, handler: ServerRequestHandler) {
        lock(&self.handlers)
            .requests
            .insert(method.to_owned(), handler);
    }

    /// `handleServerNotification`: handlers run in the order they were added.
    pub fn handle_server_notification(&self, method: &str, handler: ServerNotificationHandler) {
        lock(&self.handlers)
            .notifications
            .entry(method.to_owned())
            .or_default()
            .push(handler);
    }

    /// `handleUnknownServerRequest`.
    pub fn handle_unknown_server_request(&self, handler: UnknownServerRequestHandler) {
        lock(&self.handlers).unknown_request = Some(handler);
    }

    /// `handleUnknownServerNotification`.
    pub fn handle_unknown_server_notification(&self, handler: UnknownServerNotificationHandler) {
        lock(&self.handlers).unknown_notification = Some(handler);
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
