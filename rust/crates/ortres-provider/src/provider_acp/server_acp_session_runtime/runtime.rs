#![allow(clippy::result_large_err)]

//! The runtime service and its layer in `packages/provider-acp/src/server/AcpSessionRuntime.ts`:
//! `make`, `layer` and the members of the service.

use std::future::ready;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::Value;

use super::AcpProcessGroupTerminationError;
use super::connection::{AcpRuntimeConnection, CloseDetached, spawn_acp_connection};
use super::pool::{AcpSharedProcesses, make_shared_process_pool};
use super::spawn::AcpProcessHost;
use super::state::{AcpRuntimeCore, AcpRuntimeState};
use crate::acp_session_config::AcpSessionModeState;
use crate::provider_acp::server_adapter::acp_completed_turn_should_terminalize_tool::AcpSharedProcessPoolArgs;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpNotificationHandler, AcpPromptOptions, AcpRequestHandler, AcpRuntime, AcpRuntimeRef,
    AcpSessionActivationOptions, AcpSessionRuntimeEvent, AcpSetConfigOptionOptions,
    AcpSharedProcessPoolRef,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp::server_adapter::acp_session_scope::AcpScope;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_options::OptionValue;
use crate::server_acp_session_router::{
    AcpClient, AcpError, AcpRoutedSessionCallbacks, UnknownExtRequestHandler,
};

/// The service `AcpSessionRuntime` of one session. [`AcpRuntime`] has the members the adapters
/// call; the others are on `state`.
#[derive(Clone)]
pub(crate) struct AcpSessionRuntime(Arc<Inner>);

struct Inner {
    state: AcpRuntimeState,
    /// For an owner that lets go of the runtime without `dispose`.
    _closing: CloseDetached,
}

/// Opens the connection of a session, in `scope`.
async fn connect(
    core: &Arc<AcpRuntimeCore>,
    host: &AcpProcessHost,
    scope: &AcpScope,
) -> Result<AcpRuntimeConnection, AcpError> {
    let options = &core.options;
    let hooks = core.connection_hooks(scope.clone());
    let Some(pool) = &options.shared_processes else {
        return spawn_acp_connection(options, host, hooks).await;
    };
    let Some(pool) = AcpSharedProcesses::from_ref(pool) else {
        return Err(AcpError::transport(
            "The shared process pool does not belong to the ACP session runtime.",
            "",
        ));
    };
    let (closing, record_termination) = (scope.clone(), hooks.on_termination);
    let callbacks = AcpRoutedSessionCallbacks {
        on_incoming_request: hooks.on_incoming_request,
        on_outgoing_response: hooks.on_outgoing_response,
        on_outgoing_response_failure: hooks.on_outgoing_response_failure,
        // The end of a process of its own closes the scope of that process; this session must
        // close its scope itself.
        on_termination: Arc::new(move |error| {
            let closing = CloseDetached(closing.clone());
            let recorded = record_termination(error);
            Box::pin(async move {
                let _closing = closing;
                recorded.await;
            })
        }),
    };
    pool.acquire(options, host, scope, callbacks).await
}

impl AcpSessionRuntime {
    /// `make`: starts or joins the agent process. `start` opens the session.
    pub(crate) async fn make(
        options: AcpSessionRuntimeOptions,
        host: &AcpProcessHost,
    ) -> Result<Self, AcpError> {
        let scope = AcpScope::make();
        let closing = CloseDetached(scope.clone());
        let core = AcpRuntimeCore::make(options);
        let connection = match connect(&core, host, &scope).await {
            Ok(connection) => connection,
            Err(error) => {
                scope.close().await;
                return Err(error);
            }
        };
        let state = AcpRuntimeState::make(core, connection, scope).await;
        Ok(Self(Arc::new(Inner {
            state,
            _closing: closing,
        })))
    }

    pub(crate) fn state(&self) -> &AcpRuntimeState {
        &self.0.state
    }
}

/// [`AcpSessionRuntime::make`] for the adapters.
pub async fn make_acp_session_runtime(
    options: AcpSessionRuntimeOptions,
    host: &AcpProcessHost,
) -> Result<AcpRuntimeRef, AcpError> {
    Ok(Arc::new(AcpSessionRuntime::make(options, host).await?))
}

/// `AcpSessionRuntime.layer` on `host`, which holds the platform, the process launcher and the
/// agent scope.
pub fn acp_session_runtime_layer(host: AcpProcessHost) -> AcpSessionRuntimeLayer {
    let host = Arc::new(host);
    Arc::new(move |options| {
        let host = Arc::clone(&host);
        async move { make_acp_session_runtime(options, &host).await }.boxed()
    })
}

/// The `make_shared_process_pool` of the adapter services. The runtimes of
/// [`acp_session_runtime_layer`] join only pools made here.
pub fn acp_shared_process_pools()
-> Arc<dyn Fn(AcpSharedProcessPoolArgs) -> AcpSharedProcessPoolRef + Send + Sync> {
    Arc::new(make_shared_process_pool)
}

/// Members that only register a handler. A shared connection routes agent requests to the session
/// they name.
macro_rules! register_handlers {
    ($($handler:ident $method:ident,)+) => {
        $(
            fn $method(&self, handler: $handler) -> BoxFuture<'static, ()> {
                let connection = &self.0.state.connection;
                match &connection.route {
                    Some(route) => route.handlers.$method(handler),
                    None => connection.acp.$method(handler),
                }
                ready(()).boxed()
            }
        )+
    };
}

impl AcpRuntime for AcpSessionRuntime {
    register_handlers!(
        AcpRequestHandler handle_request_permission,
        AcpRequestHandler handle_elicitation,
        AcpRequestHandler handle_mcp_connect,
        AcpRequestHandler handle_mcp_message,
        AcpRequestHandler handle_mcp_disconnect,
        AcpNotificationHandler handle_mcp_notification,
        AcpRequestHandler handle_read_text_file,
        AcpRequestHandler handle_write_text_file,
        AcpRequestHandler handle_create_terminal,
        AcpRequestHandler handle_terminal_output,
        AcpRequestHandler handle_terminal_wait_for_exit,
        AcpRequestHandler handle_terminal_kill,
        AcpRequestHandler handle_terminal_release,
        AcpNotificationHandler handle_session_update,
    );

    fn handle_ext_request(
        &self,
        method: &str,
        handler: AcpRequestHandler,
    ) -> BoxFuture<'static, ()> {
        let connection = &self.0.state.connection;
        match &connection.route {
            // The handlers of the adapters decode their own payload.
            Some(route) => {
                let as_sent = |params: &Value| Ok(params.clone());
                route.handlers.handle_ext_request(method, as_sent, handler);
            }
            None => connection.acp.handle_ext_request(method, handler),
        }
        ready(()).boxed()
    }

    fn handle_unknown_ext_request(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        let connection = &self.0.state.connection;
        let handler: UnknownExtRequestHandler =
            Arc::new(move |_method, params, context| handler(params, context));
        match &connection.route {
            Some(route) => route.handlers.handle_unknown_ext_request(handler),
            None => connection.acp.handle_unknown_ext_request(handler),
        }
        ready(()).boxed()
    }

    fn handle_ext_notification(
        &self,
        method: &str,
        handler: AcpNotificationHandler,
    ) -> BoxFuture<'static, ()> {
        let connection = &self.0.state.connection;
        match &connection.route {
            // The handlers of the adapters decode their own payload.
            Some(route) => {
                let as_sent = |params: &Value| Ok(params.clone());
                route
                    .handlers
                    .handle_ext_notification(method, as_sent, handler);
            }
            None => connection.acp.handle_ext_notification(method, handler),
        }
        ready(()).boxed()
    }

    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        let runtime = Arc::clone(&self.0);
        async move { runtime.state.initialize().await }.boxed()
    }

    fn start(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let runtime = Arc::clone(&self.0);
        async move { runtime.state.start().await }.boxed()
    }

    fn shared_process_key(&self) -> Option<String> {
        self.0.state.connection.shared_process_key.clone()
    }

    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        self.0.state.core.get_events()
    }

    fn drain_events(&self) -> BoxFuture<'static, ()> {
        let runtime = Arc::clone(&self.0);
        async move { runtime.state.core.drain_events().await }.boxed()
    }

    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        let runtime = Arc::clone(&self.0);
        async move { runtime.state.core.mode_state() }.boxed()
    }

    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        let runtime = Arc::clone(&self.0);
        async move { runtime.state.core.config_options().to_vec() }.boxed()
    }

    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        self.0.state.core.config_option_changes()
    }

    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        let runtime = Arc::clone(&self.0);
        let method = method.to_owned();
        async move {
            let state = &runtime.state;
            state.core.ensure_connected()?;
            let request = state.connection.acp.raw_request(&method, params.clone());
            state.run_logged_request(&method, &params, request).await
        }
        .boxed()
    }

    fn load_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let runtime = Arc::clone(&self.0);
        let session_id = session_id.to_owned();
        async move { runtime.state.load_session(&session_id, &options).await }.boxed()
    }

    fn resume_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let runtime = Arc::clone(&self.0);
        let session_id = session_id.to_owned();
        async move { runtime.state.resume_session(&session_id, &options).await }.boxed()
    }

    fn fork_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let runtime = Arc::clone(&self.0);
        let session_id = session_id.to_owned();
        async move {
            let state = &runtime.state;
            state.fork_session(&session_id, &options, meta).await
        }
        .boxed()
    }

    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        let runtime = Arc::clone(&self.0);
        async move { runtime.state.close_session(None).await }.boxed()
    }

    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        let runtime = Arc::clone(&self.0);
        async move { runtime.state.prompt(payload, options).await }.boxed()
    }

    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        let runtime = Arc::clone(&self.0);
        async move { runtime.state.cancel().await }.boxed()
    }

    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        self.0.state.terminate_process_group()
    }

    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        let runtime = Arc::clone(&self.0);
        let mode_id = mode_id.to_owned();
        async move { runtime.state.set_mode(&mode_id).await }.boxed()
    }

    fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        let runtime = Arc::clone(&self.0);
        let model_id = model_id.to_owned();
        async move {
            let state = &runtime.state;
            state.set_session_model(&model_id, meta.as_ref()).await
        }
        .boxed()
    }

    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        let runtime = Arc::clone(&self.0);
        let model = model.to_owned();
        async move { runtime.state.set_model(&model).await }.boxed()
    }

    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        let runtime = Arc::clone(&self.0);
        let config_id = config_id.to_owned();
        async move {
            let state = &runtime.state;
            state.set_config_option(&config_id, &value, options).await
        }
        .boxed()
    }

    fn dispose(&self) -> BoxFuture<'static, ()> {
        let scope = self.0.state.runtime_scope.clone();
        async move { scope.close().await }.boxed()
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
pub(crate) mod tests;
