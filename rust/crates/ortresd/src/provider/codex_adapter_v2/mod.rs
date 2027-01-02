#![allow(dead_code, clippy::result_large_err, clippy::type_complexity)]
//! Port of `apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.ts`: the app-server session,
//! its threads and turns, the agents and commands Codex starts by itself, and what it asks the user.
//!
//! Nothing uses this adapter yet.

pub mod create;
pub mod node_host;
mod params;
mod session;
mod state;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use ortres_provider::codex_app_server::errors::CodexAppServerError;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::selection_transition::{
    ProviderSelectionTransitionPlan, turn_scoped_selection_transition,
};
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthScope, ProviderSetupError,
};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use serde_json::{Value, json};

use super::codex_app_server_client_factory::{
    CodexAppServerClientFactory, CodexAppServerOpenInput, CodexAppServerSettings,
};
use super::codex_gateway::CodexGatewaySource;
use super::codex_usage_limits::codex_time_zone;
use super::drivers::codex_driver::{CheckCompatibility, OnUsageLimits};
use super::drivers::codex_managed_provider::ResolveManagedRuntime;
use crate::preview::port_scanner::discovery::{AgentCommandStopWatcher, Registration};
use crate::text_generation::codex_text_generation::CodexModelsSource;

use params::codex_capabilities;
pub use session::CodexSession;

/// `CODEX_PROVIDER`.
pub const CODEX_PROVIDER: &str = "codex";

fn now_iso() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    iso_from_epoch_ms(i64::try_from(now.as_millis()).unwrap_or(i64::MAX))
}

/// The time of a JSON number of milliseconds.
fn timestamp_from_ms(ms: &Value) -> Option<String> {
    ms.as_f64().map(|ms| iso_from_epoch_ms(ms as i64))
}

/// `codexTimestamp`: Codex counts seconds, and leaves out a time it does not know.
fn codex_timestamp(seconds: &Value) -> String {
    seconds.as_f64().map_or_else(now_iso, |seconds| {
        iso_from_epoch_ms((seconds * 1000.0) as i64)
    })
}

/// What can stop a call to the adapter; it becomes the `cause` of the call's own error.
#[derive(Debug, Clone)]
enum CodexFailure {
    AppServer(CodexAppServerError),
    Adapter(ProviderAdapterV2Error),
    Setup(ProviderSetupError),
    /// `CodexAppServerUnresponsiveError`.
    Unresponsive(&'static str),
    /// `CodexAppServerRetiredError`.
    Retired,
    /// An answer that lacks what the TypeScript decodes from it.
    InvalidResponse(&'static str),
    /// `TimeoutError`.
    TimedOut(Duration),
    /// `CodexGoalObjectiveTooLongError`.
    ObjectiveTooLong {
        length: usize,
        limit: usize,
    },
    /// A runtime policy Codex's schema refuses.
    InvalidPolicy(&'static str),
}

impl From<CodexAppServerError> for CodexFailure {
    fn from(error: CodexAppServerError) -> Self {
        Self::AppServer(error)
    }
}

impl From<ProviderAdapterV2Error> for CodexFailure {
    fn from(error: ProviderAdapterV2Error) -> Self {
        Self::Adapter(error)
    }
}

impl CodexFailure {
    /// The error's `_tag`, fields and `message`, which the orchestrator reads.
    fn into_cause(self) -> Box<Value> {
        Box::new(match self {
            Self::AppServer(error) => app_server_error_cause(&error),
            Self::Adapter(error) => error.to_cause(),
            Self::Setup(error) => {
                let mut cause = json!(error);
                cause["_tag"] = json!("ProviderSetupError");
                cause["message"] = json!(error.detail);
                cause
            }
            Self::Unresponsive(method) => json!({
                "_tag": "CodexAppServerUnresponsiveError",
                "method": method,
                "message": format!("Codex app-server did not answer {method} within 2 minutes."),
            }),
            Self::Retired => json!({
                "_tag": "CodexAppServerRetiredError",
                "message": "Codex app-server was retired and accepts no new work.",
            }),
            Self::InvalidResponse(method) => {
                json!({ "message": format!("Codex answered {method} with something unexpected.") })
            }
            Self::TimedOut(limit) => json!({
                "_tag": "TimeoutError",
                "message": format!("Codex did not answer within {} seconds.", limit.as_secs()),
            }),
            Self::ObjectiveTooLong { length, limit } => json!({
                "_tag": "CodexGoalObjectiveTooLongError",
                "length": length,
                "limit": limit,
                "message": format!("The goal objective is {length} characters; Codex supports at most {limit}. Shorten it and send /goal again. The current goal was not changed."),
            }),
            Self::InvalidPolicy(policy) => json!({
                "_tag": "SchemaError",
                "message": format!("Codex does not accept this {policy}."),
            }),
        })
    }
}

/// A `CodexAppServerError` as a `cause`; absent fields are left out.
fn app_server_error_cause(error: &CodexAppServerError) -> Value {
    let mut cause = match error {
        CodexAppServerError::Request(error) => json!({
            "code": error.code,
            "errorMessage": error.error_message,
            "data": error.data,
            "method": error.method,
            "requestId": error.request_id,
            "operation": error.operation.map(|operation| operation.as_str()),
        }),
        CodexAppServerError::Spawn { command, cause } => {
            json!({ "command": command, "cause": cause })
        }
        CodexAppServerError::ProcessExited {
            code,
            signal,
            pid,
            stderr,
        } => {
            json!({ "code": code, "signal": signal, "pid": pid, "stderr": stderr })
        }
        CodexAppServerError::ProtocolParse(error) => {
            json!({ "operation": error.operation.as_str(), "method": error.method })
        }
        CodexAppServerError::Transport {
            operation,
            pid,
            cause,
        } => json!({ "operation": operation.as_str(), "pid": pid, "cause": cause }),
        CodexAppServerError::InputStreamEnded => json!({}),
    };
    if let Some(fields) = cause.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
        fields.insert("_tag".to_owned(), json!(error.tag()));
        fields.insert("message".to_owned(), json!(error.to_string()));
    }
    cause
}

fn open_session_error(provider_session_id: &str, cause: Box<Value>) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::OpenSession {
        driver: CODEX_PROVIDER.to_owned(),
        provider_session_id: provider_session_id.to_owned(),
        requires_sign_in: None,
        cause: Some(cause),
    }
}

/// `PortDiscovery.watchAgentCommandStops`.
pub type WatchCommandStops = Arc<dyn Fn(AgentCommandStopWatcher) -> Registration + Send + Sync>;

/// `CodexAdapterV2Options`.
pub struct CodexAdapterV2Options {
    pub instance_id: String,
    pub settings: CodexAppServerSettings,
    pub environment: HashMap<String, String>,
    pub client_factory: Arc<dyn CodexAppServerClientFactory>,
    /// Routes a linked inference server through the gateway; absent means unmanaged.
    pub gateway: Option<CodexGatewaySource>,
    pub linked_to_inference_server: bool,
    pub on_usage_limits: Option<OnUsageLimits>,
    /// The provider's published models, read per turn for catalog defaults.
    pub models: Option<CodexModelsSource>,
    pub resolve_runtime: Option<ResolveManagedRuntime>,
    pub compatibility: Option<CheckCompatibility>,
    pub mcp_sessions: McpProviderSessions,
    /// `serverConfig.baseDir`, which holds the MCP library.
    pub base_dir: String,
    /// `serverConfig.attachmentsDir`.
    pub attachments_dir: String,
    pub id_allocator: IdAllocatorV2,
    /// Takes the wakes of idle threads whose commands or children finished.
    pub continuation_requests: Option<ProviderContinuationRequests>,
    /// `watchCommandStops`.
    pub watch_command_stops: Option<WatchCommandStops>,
}

/// `makeCodexAdapterV2`.
#[derive(Clone)]
pub struct CodexAdapterV2 {
    options: Arc<CodexAdapterV2Options>,
    capabilities: Value,
    delete_native_thread: Option<create::DeleteNativeThread>,
}

impl CodexAdapterV2 {
    pub fn new(options: CodexAdapterV2Options) -> Self {
        Self {
            capabilities: codex_capabilities(options.linked_to_inference_server),
            options: Arc::new(options),
            delete_native_thread: None,
        }
    }

    /// `getCapabilities`.
    pub fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    pub fn checks_version_at_handshake(&self) -> bool {
        self.options.compatibility.is_some()
    }

    pub fn plan_selection_transition(&self) -> ProviderSelectionTransitionPlan {
        turn_scoped_selection_transition()
    }

    /// `openSession`. The session ends when the last reference to it goes, or at its `close`.
    pub async fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Result<Arc<CodexSession>, ProviderAdapterV2Error> {
        let options = &self.options;
        let session_id = input.provider_session_id.clone();
        let scope = ProviderAuthScope::make();
        let runtime = match &options.resolve_runtime {
            None => None,
            Some(resolve) => match resolve(scope.clone()).await {
                Ok(runtime) => Some(runtime),
                Err(error) => {
                    scope.close().await;
                    let cause = CodexFailure::Setup(error).into_cause();
                    return Err(open_session_error(&session_id, cause));
                }
            },
        };
        let gateway = match &options.gateway {
            None => None,
            Some(source) => {
                let mcp_session = options.mcp_sessions.read(&input.thread_id);
                let credential = mcp_session.and_then(|session| session.inference_gateway);
                let launch = source.for_session(credential.as_ref()).await;
                if launch.is_none()
                    && let Some(refusal) = source.without_gateway().await
                {
                    scope.close().await;
                    let cause = Box::new(json!({ "message": refusal }));
                    return Err(open_session_error(&session_id, cause));
                }
                launch
            }
        };
        let (settings, environment) = match runtime {
            None => (options.settings.clone(), options.environment.clone()),
            Some(runtime) => (
                CodexAppServerSettings {
                    binary_path: runtime.config.binary_path,
                    home_path: runtime.config.home_path,
                    launch_args: runtime.config.launch_args,
                },
                runtime.environment,
            ),
        };
        let time_zone = codex_time_zone(environment.get("TZ").map(String::as_str));
        let opened = options
            .client_factory
            .open(CodexAppServerOpenInput {
                instance_id: options.instance_id.clone(),
                thread_id: input.thread_id.clone(),
                provider_session_id: session_id.clone(),
                runtime_policy: input.runtime_policy.clone(),
                settings,
                environment,
                gateway,
            })
            .await;
        let app_server = match opened {
            Ok(app_server) => app_server,
            Err(error) => {
                scope.close().await;
                return Err(error);
            }
        };
        let session = CodexSession::start(
            Arc::clone(options),
            app_server,
            scope,
            time_zone,
            &self.capabilities,
            &input,
        );
        // A failed open is discarded, so the next turn spawns the updated binary.
        if options.compatibility.is_some()
            && let Err(failure) = session.ensure_initialized().await
        {
            session.close().await;
            return Err(open_session_error(&session_id, failure.into_cause()));
        }
        Ok(session)
    }
}

#[cfg(test)]
pub(super) mod adapter_tests;
