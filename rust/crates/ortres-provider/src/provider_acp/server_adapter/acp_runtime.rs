#![allow(dead_code)]

//! What the ACP session closure of `packages/provider-acp/src/server/adapter.ts` calls on the
//! `AcpSessionRuntime` service (`AcpSessionRuntime.ts`). ACP payloads stay decoded JSON.

use std::any::Any;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::Value;

use super::AcpMcpServer;
use super::node_status::AcpDeferred;
use crate::acp_session_config::AcpSessionModeState;
use crate::acp_session_update::AcpParsedSessionEvent;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_options::OptionValue;
use crate::server_acp_session_router::{AcpError, AcpRequestContext};
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;

pub type AcpRuntimeRef = Arc<dyn AcpRuntime>;

/// `AcpSharedProcessPool`. The closure hands it to `makeRuntime` unread, and asks `canJoin`.
pub trait AcpSharedProcessPool: Any + Send + Sync {
    /// Whether a session in `cwd` could join the process that `key` names.
    fn can_join(&self, key: &str, cwd: &str) -> bool;
}

pub type AcpSharedProcessPoolRef = Arc<dyn AcpSharedProcessPool>;

/// `AcpSessionRuntimeEvent`.
#[derive(Clone)]
pub enum AcpSessionRuntimeEvent {
    Parsed(AcpParsedSessionEvent),
    EventStreamBarrier {
        acknowledge: AcpDeferred,
    },
    ConnectionTerminated {
        error: AcpError,
    },
    /// A `session/load` response that arrived after replay idle replaced the provisional setup;
    /// its config and mode events were emitted just before.
    SessionSetupAdopted {
        result: AcpSessionRuntimeStartResult,
    },
}

/// `AcpSessionActivationOptions`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpSessionActivationOptions {
    pub mcp_servers: Option<Vec<AcpMcpServer>>,
    pub acp_mcp_servers: Option<Vec<AcpMcpServer>>,
    pub http_mcp_servers: Option<Vec<AcpMcpServer>>,
}

/// The options of `prompt`.
#[derive(Clone, Default)]
pub struct AcpPromptOptions {
    /// Settles when `cancel` can target this prompt.
    pub dispatched: Option<AcpDeferred>,
    /// Lets the next prompt go out while this one's response is still held.
    pub released: Option<AcpDeferred>,
}

/// The options of `setConfigOption`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AcpSetConfigOptionOptions {
    pub allow_unlisted_value: bool,
    /// Sends the write even when the cached value already matches it.
    pub resend_current_value: bool,
}

/// Answers an agent request. A handler that must never answer (TypeScript `Effect.never`) returns
/// `std::future::pending()`.
pub type AcpRequestHandler = Arc<
    dyn Fn(Value, AcpRequestContext) -> BoxFuture<'static, Result<Value, AcpError>> + Send + Sync,
>;
pub type AcpNotificationHandler =
    Arc<dyn Fn(Value) -> BoxFuture<'static, Result<(), AcpError>> + Send + Sync>;

/// `AcpSessionRuntime`: only the members the closure and the providers' flavors use.
pub trait AcpRuntime: Send + Sync {
    fn handle_request_permission(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_elicitation(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_mcp_connect(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_mcp_message(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_mcp_disconnect(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_mcp_notification(&self, handler: AcpNotificationHandler) -> BoxFuture<'static, ()>;
    fn handle_read_text_file(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_write_text_file(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_create_terminal(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_terminal_output(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_terminal_wait_for_exit(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_terminal_kill(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_terminal_release(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    fn handle_session_update(&self, handler: AcpNotificationHandler) -> BoxFuture<'static, ()>;
    /// `handler` gets the params undecoded, and decodes them as the TypeScript schema does.
    fn handle_ext_request(
        &self,
        method: &str,
        handler: AcpRequestHandler,
    ) -> BoxFuture<'static, ()>;
    /// `handleUnknownExtRequest`: answers every request of the agent that no other handler takes.
    fn handle_unknown_ext_request(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()>;
    /// See `handle_ext_request`.
    fn handle_ext_notification(
        &self,
        method: &str,
        handler: AcpNotificationHandler,
    ) -> BoxFuture<'static, ()>;

    /// The `initialize` result, without opening a session.
    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>>;
    fn start(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>>;
    /// Set when the session runs in a pooled agent process; sessions with one key share it.
    fn shared_process_key(&self) -> Option<String>;
    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent>;
    fn drain_events(&self) -> BoxFuture<'static, ()>;
    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>>;
    /// `SessionConfigOption` values.
    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>>;
    /// `configOptionChanges`: the current options, then every change. It never ends.
    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>>;
    /// Sends `method` as it is, past the checks and the cached state of the setters.
    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>>;
    fn load_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>>;
    fn resume_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>>;
    fn fork_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>>;
    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>>;
    /// `payload` is a `PromptRequest` without `sessionId`; resolves to the `PromptResponse`.
    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>>;
    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>>;
    /// `None` when the runtime has no `terminateProcessGroup`.
    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>>;
    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>>;
    /// `meta` is the request's `_meta`.
    fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>>;
    /// Writes the session's model config option.
    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>>;
    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>>;
    /// Ends what TypeScript's `makeRuntime` attached to its `Scope`: the process and its fibers.
    /// `spawnAcpRuntime` adds it to `runtimeScope` as a finalizer.
    fn dispose(&self) -> BoxFuture<'static, ()>;
}

/// The `handle*` members of an [`AcpRuntime`] that wraps the one in `self.$inner`;
/// `own handle_ext_notification` leaves that one to the wrapper.
macro_rules! forward_acp_handlers {
    ($inner:tt) => {
        $crate::provider_acp::server_adapter::acp_runtime::forward_acp_handlers!(
            $inner, own handle_ext_notification
        );

        fn handle_ext_notification(
            &self,
            method: &str,
            handler: $crate::provider_acp::server_adapter::acp_runtime::AcpNotificationHandler,
        ) -> futures::future::BoxFuture<'static, ()> {
            self.$inner.handle_ext_notification(method, handler)
        }
    };
    ($inner:tt, own handle_ext_notification) => {
        $crate::provider_acp::server_adapter::acp_runtime::forward_acp_handlers!(@each $inner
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
            AcpRequestHandler handle_unknown_ext_request,
            AcpNotificationHandler handle_session_update,
        );

        fn handle_ext_request(
            &self,
            method: &str,
            handler: $crate::provider_acp::server_adapter::acp_runtime::AcpRequestHandler,
        ) -> futures::future::BoxFuture<'static, ()> {
            self.$inner.handle_ext_request(method, handler)
        }
    };
    (@each $inner:tt $($handler:ident $method:ident,)+) => {
        $(
            fn $method(
                &self,
                handler: $crate::provider_acp::server_adapter::acp_runtime::$handler,
            ) -> futures::future::BoxFuture<'static, ()> {
                self.$inner.$method(handler)
            }
        )+
    };
}
pub(crate) use forward_acp_handlers;
