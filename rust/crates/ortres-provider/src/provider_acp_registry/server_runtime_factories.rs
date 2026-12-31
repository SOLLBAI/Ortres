#![allow(clippy::result_large_err)]

//! The runtimes that `packages/provider-acp-registry/src/server/probe.ts` (the probe) and
//! `auth.ts` (`makeRuntime`) build from `AcpSessionRuntime.layer`.

use std::future::ready;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::server_auth::{AcpAuthRuntimeFactory, Runtime};
use super::server_probe::acp_registry_probe_result::{
    AcpError, AcpSessionRuntime, AcpSessionRuntimeFactory, AcpSessionRuntimeOptions,
    AcpSessionRuntimeStartResult, ElicitationHandler, RequestPermissionHandler,
    SessionUpdateHandler, SetConfigOptionOptions, SetProviderRequest,
};
use crate::acp_session_config::AcpSessionModeState;
use crate::provider_acp::server_adapter::AcpClientInfo;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpPromptOptions, AcpRequestHandler, AcpRuntime, AcpSetConfigOptionOptions,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions as RuntimeOptions;
use crate::provider_options::OptionValue;
use crate::server_acp_session_router::AcpError as RuntimeError;
use crate::server_acp_session_runtime::runtime::AcpSessionRuntime as SessionRuntime;
use crate::server_acp_session_runtime::spawn::AcpProcessHost;

/// Starts the agents of the registry's probe, session management, text generation and sign-in.
pub struct AcpRegistryRuntimes {
    host: AcpProcessHost,
}

/// Dropping it ends the agent process, as `close` does.
struct RegistryRuntime(SessionRuntime);

fn registry_error(error: RuntimeError) -> AcpError {
    let is_request_error = error.tag() == "AcpRequestError";
    // The other operations fail here, before the agent has answered.
    let answered = is_request_error && error.operation.as_deref() == Some("receive-response");
    let reply = answered.then(|| {
        let mut reply = json!({ "code": error.code, "message": error.error_message });
        if let Some(data) = &error.data {
            reply["data"] = data.clone();
        }
        reply
    });
    AcpError {
        tag: error.tag().to_owned(),
        code: is_request_error.then_some(error.code),
        message: error.error_message,
        detail: error.details.detail,
        reply,
    }
}

fn answering(
    handler: Arc<dyn Fn(Value) -> BoxFuture<'static, Value> + Send + Sync>,
) -> AcpRequestHandler {
    Arc::new(move |request, _| handler(request).map(Ok).boxed())
}

impl AcpRegistryRuntimes {
    pub fn new(host: AcpProcessHost) -> Self {
        Self { host }
    }

    async fn start_agent(
        &self,
        options: AcpSessionRuntimeOptions,
    ) -> Result<Arc<RegistryRuntime>, AcpError> {
        let client_info = AcpClientInfo {
            name: options.client_name.to_owned(),
            title: None,
            version: options.client_version.to_owned(),
        };
        let options = RuntimeOptions {
            cwd: options.cwd,
            client_capabilities: Some(options.client_capabilities),
            authenticate_on_auth_required: Some(options.authenticate_on_auth_required),
            auth_method_id: options.auth_method_id,
            on_initialized: options.on_initialized.map(|on_initialized| {
                Arc::new(move |initialized: Value| {
                    on_initialized(&initialized);
                    ready(()).boxed()
                }) as _
            }),
            ..RuntimeOptions::new(options.spawn, client_info)
        };
        let runtime = SessionRuntime::make(options, &self.host)
            .await
            .map_err(registry_error)?;
        runtime.state().core.discard_events();
        Ok(Arc::new(RegistryRuntime(runtime)))
    }
}

impl AcpSessionRuntimeFactory for AcpRegistryRuntimes {
    fn build(
        &self,
        options: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn AcpSessionRuntime>, AcpError>> {
        async move { Ok(self.start_agent(options).await? as Arc<dyn AcpSessionRuntime>) }.boxed()
    }
}

impl AcpAuthRuntimeFactory for AcpRegistryRuntimes {
    fn build(
        &self,
        options: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn Runtime>, AcpError>> {
        async move { Ok(self.start_agent(options).await? as Arc<dyn Runtime>) }.boxed()
    }
}

impl RegistryRuntime {
    // Handlers are registered at once; only the trait of the adapters has them return a future.
    fn on_elicitation(&self, handler: ElicitationHandler) {
        drop(self.0.handle_elicitation(answering(handler)));
    }

    async fn initialize_agent(&self) -> Result<Value, AcpError> {
        self.0.state().initialize().await.map_err(registry_error)
    }

    async fn start_session(&self) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        self.0.state().start().await.map_err(registry_error)
    }

    async fn authenticate_with(&self, method_id: &str) -> Result<(), AcpError> {
        let state = self.0.state();
        state.initialize().await.map_err(registry_error)?;
        let payload = json!({ "methodId": method_id });
        let request = state.connection.acp.agent().authenticate(payload.clone());
        let answered = state.run_logged_request("authenticate", &payload, request);
        discard(answered.await)
    }

    async fn log_out(&self) -> Result<(), AcpError> {
        discard(self.0.state().logout().await)
    }
}

fn discard<T>(result: Result<T, RuntimeError>) -> Result<(), AcpError> {
    result.map(|_| ()).map_err(registry_error)
}

impl AcpSessionRuntime for RegistryRuntime {
    fn handle_elicitation(&self, handler: ElicitationHandler) {
        self.on_elicitation(handler);
    }

    fn handle_session_update(&self, handler: SessionUpdateHandler) {
        drop(self.0.handle_session_update(Arc::new(move |notification| {
            handler(notification);
            ready(Ok(())).boxed()
        })));
    }

    fn handle_request_permission(&self, handler: RequestPermissionHandler) {
        drop(self.0.handle_request_permission(answering(handler)));
    }

    fn initialize(&self) -> BoxFuture<'_, Result<Value, AcpError>> {
        self.initialize_agent().boxed()
    }

    fn start(&self) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.start_session().boxed()
    }

    fn get_mode_state(&self) -> BoxFuture<'_, Option<AcpSessionModeState>> {
        self.0.get_mode_state()
    }

    fn get_config_options(&self) -> BoxFuture<'_, Value> {
        self.0.get_config_options().map(Value::Array).boxed()
    }

    fn set_config_option<'a>(
        &'a self,
        config_id: &'a str,
        value: &'a str,
        options: SetConfigOptionOptions,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        let options = AcpSetConfigOptionOptions {
            allow_unlisted_value: options.allow_unlisted_value,
            resend_current_value: options.resend_current_value,
        };
        let value = OptionValue::String(value.to_owned());
        AcpRuntime::set_config_option(&self.0, config_id, value, options)
            .map(discard)
            .boxed()
    }

    fn set_session_model<'a>(&'a self, model_id: &'a str) -> BoxFuture<'a, Result<(), AcpError>> {
        AcpRuntime::set_session_model(&self.0, model_id, None)
            .map(discard)
            .boxed()
    }

    fn prompt(&self, request: Value) -> BoxFuture<'_, Result<Value, AcpError>> {
        AcpRuntime::prompt(&self.0, request, AcpPromptOptions::default())
            .map(|answer| answer.map_err(registry_error))
            .boxed()
    }

    fn list_sessions<'a>(
        &'a self,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, AcpError>> {
        async move {
            let listed = self.0.state().list_sessions(cursor).await;
            listed.map_err(registry_error)
        }
        .boxed()
    }

    fn delete_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), AcpError>> {
        async move { discard(self.0.state().delete_session(session_id).await) }.boxed()
    }

    fn list_providers(&self) -> BoxFuture<'_, Result<Value, AcpError>> {
        async move {
            let listed = self.0.state().list_providers().await;
            listed.map_err(registry_error)
        }
        .boxed()
    }

    fn set_provider(&self, provider: SetProviderRequest) -> BoxFuture<'_, Result<(), AcpError>> {
        async move { discard(self.0.state().set_provider(provider).await) }.boxed()
    }

    fn disable_provider<'a>(&'a self, provider_id: &'a str) -> BoxFuture<'a, Result<(), AcpError>> {
        async move { discard(self.0.state().disable_provider(provider_id).await) }.boxed()
    }

    fn logout(&self) -> BoxFuture<'_, Result<(), AcpError>> {
        self.log_out().boxed()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        self.0.dispose()
    }
}

impl Runtime for RegistryRuntime {
    fn initialize(&self) -> BoxFuture<'_, Result<Value, AcpError>> {
        self.initialize_agent().boxed()
    }

    fn authenticate<'a>(
        &'a self,
        method_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<(), AcpError>>> {
        Some(self.authenticate_with(method_id).boxed())
    }

    fn start(&self) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.start_session().boxed()
    }

    fn handle_elicitation(&self, handler: ElicitationHandler) {
        self.on_elicitation(handler);
    }

    fn logout(&self) -> BoxFuture<'_, Result<(), AcpError>> {
        self.log_out().boxed()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        self.0.dispose()
    }
}

#[cfg(test)]
#[path = "server_runtime_factories_tests.rs"]
mod tests;
