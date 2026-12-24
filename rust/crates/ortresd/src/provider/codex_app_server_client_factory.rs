#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of the app-server process parts of `apps/server/src/orchestration-v2/Adapters/
//! CodexAdapterV2.ts`: `CodexAppServerClientFactory`, `makeCodexAppServerSpawnCommand`,
//! `makeCodexAppServerProtocolLogger` and `layerAppServerClientFactory`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::codex_app_server::client::{
    CodexAppServerClient, CodexAppServerClientOptions, layer_child_process,
};
use ortres_provider::codex_app_server::errors::request_id_text;
use ortres_provider::codex_app_server::protocol::{
    CodexAppServerProtocolLogDirection, CodexAppServerProtocolLogStage,
    CodexAppServerProtocolLogger,
};
use ortres_provider::codex_launch_args::{
    ORTRES_CODEX_LAUNCH_ARGS_ENV, codex_app_server_args, resolve_codex_launch_args,
};
use ortres_provider::node_child_process::{ChildCommand, ChildScope, spawn_child};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2RuntimePolicy;
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use serde_json::{Value, json};

use super::codex_gateway::CodexGatewayLaunch;
use super::event_ndjson_logger::summarize_provider_event::bound_provider_event_for_logging;
use super::event_ndjson_logger::{
    EventNdjsonLogger, EventNdjsonStream, encode_unknown_json_string, should_persist_provider_event,
};
use super::provider_host_live::TrackAgent;
use crate::process::node_child_process_spawner::to_platform_error;

/// `CODEX_PROVIDER`.
const CODEX_PROVIDER: &str = "codex";
/// `CODEX_CLIENT_NAME`.
const CODEX_CLIENT_NAME: &str = "Ortres";
/// Without a deadline the spawner waits indefinitely for a process that ignores SIGTERM.
const CODEX_APP_SERVER_FORCE_KILL_AFTER: Duration = Duration::from_secs(2);
/// `shell_environment_policy.set.${PortScanner.AGENT_THREAD_ENV}`.
const CODEX_THREAD_ENV_CONFIG_KEY: &str = "shell_environment_policy.set.ORTRES_THREAD_ID";

/// The `CodexSettings` that `open` reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexAppServerSettings {
    pub binary_path: String,
    pub home_path: String,
    pub launch_args: String,
}

/// The input of `CodexAppServerClientFactoryShape.open`.
pub struct CodexAppServerOpenInput {
    pub instance_id: String,
    pub thread_id: String,
    pub provider_session_id: String,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
    pub settings: CodexAppServerSettings,
    pub environment: HashMap<String, String>,
    pub gateway: Option<CodexGatewayLaunch>,
}

/// An open app-server: its client and what the TypeScript scope releases with it. Dropping it
/// releases everything in the background.
pub struct CodexAppServerSession {
    pub client: CodexAppServerClient,
    _agent: Option<TrackedAgent>,
    process: Option<ChildScope>,
}

impl CodexAppServerSession {
    /// For a client that has no process of its own.
    pub fn new(client: CodexAppServerClient) -> Self {
        Self {
            client,
            _agent: None,
            process: None,
        }
    }

    /// For a client that has no process of its own; `release` runs when the session is released.
    #[cfg(test)]
    pub fn with_release(
        client: CodexAppServerClient,
        release: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            _agent: Some(TrackedAgent(Box::new(release))),
            ..Self::new(client)
        }
    }

    /// For a client of `process`; closing the session ends it.
    pub fn with_process(client: CodexAppServerClient, process: ChildScope) -> Self {
        Self {
            client,
            _agent: None,
            process: Some(process),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().and_then(ChildScope::pid)
    }

    /// Closing the scope; returns once the process has ended.
    pub async fn close(self) {
        let Self {
            client,
            _agent: agent,
            process,
        } = self;
        drop(client);
        drop(agent);
        if let Some(process) = process {
            process.close().await;
        }
    }
}

/// Runs its function when the session is released.
struct TrackedAgent(Box<dyn Fn() + Send + Sync>);

impl Drop for TrackedAgent {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// `CodexAppServerClientFactoryShape`.
pub trait CodexAppServerClientFactory: Send + Sync {
    fn open(
        &self,
        input: CodexAppServerOpenInput,
    ) -> BoxFuture<'_, Result<CodexAppServerSession, ProviderAdapterV2Error>>;
}

/// The input of `makeCodexAppServerSpawnCommand`.
#[derive(Debug, Clone, Default)]
pub struct CodexAppServerSpawnCommandInput {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub extend_env: Option<bool>,
    pub thread_id: Option<String>,
}

/// `makeCodexAppServerSpawnCommand`.
pub async fn make_codex_app_server_spawn_command(
    agent_scope: &dyn AgentScopeShape,
    input: CodexAppServerSpawnCommandInput,
) -> ChildCommand {
    let launch = agent_scope
        .wrap(
            input.command,
            input.args,
            "codex".to_owned(),
            input.thread_id,
            input.env.clone(),
            None,
            Some(true),
        )
        .await;
    let resolved = resolve_spawn_command(
        &launch.command,
        &launch.args,
        &SpawnCommandOptions {
            env: input.env.clone(),
            extend_env: input.extend_env,
            bypass_npm_shim: None,
        },
    );
    ChildCommand {
        command: resolved.command,
        args: resolved.args,
        shell: resolved.shell,
        cwd: input.cwd,
        env: input.env.map(|env| env.into_iter().collect()),
        extend_env: input.extend_env.unwrap_or(false),
        force_kill_after: Some(CODEX_APP_SERVER_FORCE_KILL_AFTER),
    }
}

/// `readCodexProtocolPath`.
fn read_codex_protocol_path<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter()
        .try_fold(value, |current, key| current.as_object()?.get(*key))
}

/// `makeCodexProtocolThreadRouter`. One app-server serves every Codex thread on an instance, so
/// each frame is routed to the Ortres thread it belongs to. Frames tied to no thread, such as
/// `initialize`, go to the global log.
#[derive(Default)]
struct CodexProtocolThreadRouter {
    thread_ids_by_native_id: HashMap<String, String>,
    thread_ids_by_request: HashMap<String, String>,
}

impl CodexProtocolThreadRouter {
    fn route(
        &mut self,
        direction: CodexAppServerProtocolLogDirection,
        frame: &Value,
    ) -> Option<String> {
        let text = |value: &Value, path: &[&str]| {
            read_codex_protocol_path(value, path)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let is_request = text(frame, &["method"]).is_some();
        let request_key = read_codex_protocol_path(frame, &["id"])
            .and_then(request_id_text)
            .map(|id| {
                let from_client = direction == CodexAppServerProtocolLogDirection::Outgoing;
                let side = if is_request == from_client {
                    "client"
                } else {
                    "server"
                };
                format!("{side}:{id}")
            });
        if !is_request {
            let thread_id = self.thread_ids_by_request.remove(&request_key?)?;
            if let Some(native_thread_id) = text(frame, &["result", "thread", "id"]) {
                self.thread_ids_by_native_id
                    .insert(native_thread_id, thread_id.clone());
            }
            return Some(thread_id);
        }

        let params = read_codex_protocol_path(frame, &["params"]).unwrap_or(&Value::Null);
        let native_thread_id = match read_codex_protocol_path(params, &["threadId"]) {
            None | Some(Value::Null) => text(params, &["thread", "id"]),
            Some(thread_id) => thread_id.as_str().map(str::to_owned),
        };
        let thread_id = text(params, &["config", CODEX_THREAD_ENV_CONFIG_KEY]).or_else(|| {
            let native_thread_id = native_thread_id?;
            if let Some(thread_id) = self.thread_ids_by_native_id.get(&native_thread_id) {
                return Some(thread_id.clone());
            }
            let parent_native_thread_id = text(
                params,
                &[
                    "thread",
                    "source",
                    "subAgent",
                    "thread_spawn",
                    "parent_thread_id",
                ],
            )?;
            let thread_id = self
                .thread_ids_by_native_id
                .get(&parent_native_thread_id)?
                .clone();
            self.thread_ids_by_native_id
                .insert(native_thread_id, thread_id.clone());
            Some(thread_id)
        })?;
        if let Some(request_key) = request_key {
            self.thread_ids_by_request
                .insert(request_key, thread_id.clone());
        }
        Some(thread_id)
    }
}

/// `makeCodexAppServerProtocolLogger`.
pub fn make_codex_app_server_protocol_logger(
    native_event_logger: Option<EventNdjsonLogger>,
    provider_session_id: String,
) -> Option<CodexAppServerProtocolLogger> {
    let native_event_logger = native_event_logger?;
    let router = Mutex::new(CodexProtocolThreadRouter::default());
    Some(Arc::new(move |event| {
        let logged = json!({
            "direction": event.direction.as_str(),
            "stage": event.stage.as_str(),
            "payload": event.payload,
        });
        if !should_persist_provider_event(EventNdjsonStream::Native, &logged) {
            return ready(()).boxed();
        }
        let thread_id = (event.stage == CodexAppServerProtocolLogStage::Decoded)
            .then(|| {
                router
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .route(event.direction, &event.payload)
            })
            .flatten();
        let record = json!({
            "provider": CODEX_PROVIDER,
            "protocol": "codex.app-server",
            "kind": "protocol",
            "providerSessionId": provider_session_id,
            "event": redact_codex_protocol_value(bound_provider_event_for_logging(&logged)),
        });
        let native_event_logger = native_event_logger.clone();
        async move { native_event_logger.write(record, thread_id).await }.boxed()
    }))
}

/// `/^Bearer\s+/i`.
fn is_bearer(value: &str) -> bool {
    value.split_at_checked(6).is_some_and(|(scheme, rest)| {
        scheme.eq_ignore_ascii_case("bearer") && rest.starts_with(is_js_space)
    })
}

/// `redactCodexProtocolValue`.
fn redact_codex_protocol_value(value: Value) -> Value {
    match value {
        Value::Array(items) => items.into_iter().map(redact_codex_protocol_value).collect(),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, nested)| {
                    let nested = if is_sensitive_codex_protocol_key(&key) {
                        json!("[REDACTED]")
                    } else {
                        redact_codex_protocol_value(nested)
                    };
                    (key, nested)
                })
                .collect(),
        ),
        Value::String(text) if is_bearer(&text) => json!("[REDACTED]"),
        Value::String(text) => {
            let trimmed = js_trim(&text);
            let is_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']'));
            let redacted = is_json
                .then(|| serde_json::from_str::<Value>(trimmed).ok())
                .flatten()
                .map(|parsed| {
                    redact_codex_protocol_value(bound_provider_event_for_logging(&parsed))
                })
                .and_then(|redacted| encode_unknown_json_string(&redacted).ok());
            Value::String(redacted.unwrap_or(text))
        }
        value => value,
    }
}

/// `isSensitiveCodexProtocolKey`.
fn is_sensitive_codex_protocol_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    ["authorization", "apikey", "token", "password", "secret"]
        .iter()
        .any(|suffix| normalized.ends_with(suffix))
}

/// `codexAppServerEnvironment`.
pub fn codex_app_server_environment(
    environment: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut result = HashMap::from([(
        "CODEX_INTERNAL_ORIGINATOR_OVERRIDE".to_owned(),
        CODEX_CLIENT_NAME.to_owned(),
    )]);
    result.extend(environment.clone());
    result
}

/// `layerAppServerClientFactory` and the services it reads.
pub struct LayerAppServerClientFactory {
    /// `ProviderEventLoggers.native`.
    pub native_event_logger: Option<EventNdjsonLogger>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    /// `PortDiscovery.trackAgent`.
    pub track_agent: TrackAgent,
}

impl CodexAppServerClientFactory for LayerAppServerClientFactory {
    fn open(
        &self,
        input: CodexAppServerOpenInput,
    ) -> BoxFuture<'_, Result<CodexAppServerSession, ProviderAdapterV2Error>> {
        self.open_process(input).boxed()
    }
}

impl LayerAppServerClientFactory {
    async fn spawn_command(&self, input: &CodexAppServerOpenInput) -> ChildCommand {
        let settings = &input.settings;
        let mut env = codex_app_server_environment(&input.environment);
        if !settings.home_path.is_empty() {
            env.insert("CODEX_HOME".to_owned(), settings.home_path.clone());
        }
        let mut args = codex_app_server_args(Some(&resolve_codex_launch_args(
            Some(&settings.launch_args),
            input
                .environment
                .get(ORTRES_CODEX_LAUNCH_ARGS_ENV)
                .map(String::as_str),
        )));
        if let Some(gateway) = &input.gateway {
            env.extend(gateway.environment.iter().cloned());
            args.extend(gateway.args.iter().cloned());
        }
        make_codex_app_server_spawn_command(
            self.agent_scope.as_ref(),
            CodexAppServerSpawnCommandInput {
                command: if settings.binary_path.is_empty() {
                    "codex".to_owned()
                } else {
                    settings.binary_path.clone()
                },
                args,
                env: Some(env),
                thread_id: Some(input.thread_id.clone()),
                ..CodexAppServerSpawnCommandInput::default()
            },
        )
        .await
    }

    async fn open_process(
        &self,
        input: CodexAppServerOpenInput,
    ) -> Result<CodexAppServerSession, ProviderAdapterV2Error> {
        let command = self.spawn_command(&input).await;
        let mut handle =
            spawn_child(&command).map_err(|error| ProviderAdapterV2Error::OpenSession {
                driver: CODEX_PROVIDER.to_owned(),
                provider_session_id: input.provider_session_id.clone(),
                requires_sign_in: None,
                cause: Some(Box::new(to_platform_error(
                    "spawn",
                    &error,
                    &command.command,
                    &command.args,
                ))),
            })?;
        // Its shells carry each thread's ORTRES_THREAD_ID, so port discovery reads listeners'
        // threads.
        let agent = TrackedAgent((self.track_agent)());
        let logger = make_codex_app_server_protocol_logger(
            self.native_event_logger.clone(),
            input.provider_session_id,
        );
        let client = layer_child_process(
            &mut handle,
            CodexAppServerClientOptions {
                log_incoming: logger.is_some(),
                log_outgoing: logger.is_some(),
                logger,
                log_error: Arc::new(|message, annotations| {
                    tracing::error!(%annotations, "{message}");
                }),
            },
        );
        Ok(CodexAppServerSession {
            client,
            _agent: Some(agent),
            process: Some(handle.scope),
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "codex_app_server_client_factory_tests.rs"]
mod tests;
