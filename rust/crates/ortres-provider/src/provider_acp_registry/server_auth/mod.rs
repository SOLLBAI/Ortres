#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp-registry/src/server/auth.ts`.
//!
//! `AcpSessionRuntime.layer` is passed in as [`AcpAuthRuntimeFactory`]; the spawner and random
//! services that the TypeScript layer takes belong to whoever implements it. ACP values stay
//! decoded JSON.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _};
use ortres_shared::js_text::{js_trim, js_trim_end, js_trim_start};
use ortres_shared::pty_adapter::{PtyAdapter, PtyProcess, PtySpawnError, PtySpawnInput, pty_input};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{broadcast, watch};

use crate::codex_stderr::strip_vt_control_characters;
use crate::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use crate::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use crate::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent,
};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpError, AcpRegistryCatalog, AcpSessionRuntimeOptions, AcpSessionRuntimeStartResult,
    ElicitationHandler,
};
use crate::provider_acp_registry::server_probe::{
    normalize_acp_registry_auth_methods, normalize_acp_registry_web_url,
};
use crate::provider_core::server_provider_auth_flow::{
    self as provider_auth_flow, Controller, CredentialBinding, ProviderAuthFlowContext,
    ProviderAuthFlowOptions, ProviderAuthInteraction, ProviderAuthMethod, ProviderAuthMethodType,
    ProviderAuthResponse, ProviderAuthScope, ProviderSetupError,
};
use crate::settings::{AcpRegistrySettings, is_local_acp_source};

const MAX_ERROR_MESSAGE_LENGTH: usize = 500;

/// JavaScript's `length`.
fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `slice(-max)`; a surrogate pair cut in half is dropped.
fn utf16_suffix(text: &str, max: usize) -> &str {
    let mut length = 0;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        length += character.len_utf16();
        if length > max {
            break;
        }
        start = index;
    }
    &text[start..]
}

/// `slice(0, max)`; a surrogate pair cut in half is dropped.
fn utf16_prefix(text: &str, max: usize) -> &str {
    let mut length = 0;
    for (index, character) in text.char_indices() {
        length += character.len_utf16();
        if length > max {
            return &text[..index];
        }
    }
    text
}

fn append_detail(detail: &str, reason: &str) -> String {
    let mut message = js_trim(reason).to_owned();
    if utf16_length(&message) > MAX_ERROR_MESSAGE_LENGTH {
        message = format!(
            "{}…",
            js_trim_end(utf16_prefix(&message, MAX_ERROR_MESSAGE_LENGTH))
        );
    }
    if message.is_empty() {
        return detail.to_owned();
    }
    let trimmed = js_trim_end(detail);
    let prefix = if trimmed.ends_with('.') {
        format!("{trimmed} ")
    } else {
        format!("{trimmed}. ")
    };
    format!("{prefix}{message}")
}

/// `formatFailureDetail`. Only an `AcpRequestError` adds its message to `detail`.
pub fn format_failure_detail(detail: &str, cause: Option<&dyn Any>) -> String {
    match cause.and_then(|cause| cause.downcast_ref::<AcpError>()) {
        Some(error) if error.tag == "AcpRequestError" => append_detail(detail, &error.message),
        _ => detail.to_owned(),
    }
}

/// The `cause` of a failed step as `Schema.Defect` encodes it, for the errors sign-in meets.
fn failure_cause(cause: &dyn Any) -> Option<Value> {
    if let Some(error) = cause.downcast_ref::<AcpError>() {
        error.cause()
    } else if let Some(error) = cause.downcast_ref::<AcpRegistryError>() {
        Some(json!({ "name": "AcpRegistryError", "message": error.detail }))
    } else {
        cause
            .downcast_ref::<PtySpawnError>()
            .map(|error| json!({ "name": error.tag, "message": error.message() }))
    }
}

const MAX_LOGIN_OUTPUT_LINES: usize = 5;

fn last_printed_lines(output: &str) -> String {
    let stripped = strip_vt_control_characters(output);
    let printed: Vec<&str> = stripped
        .split('\n')
        .map(js_trim_end)
        // A carriage return inside a line redraws it, so only the text after the last one is
        // visible.
        .map(|line| js_trim(line.rsplit('\r').next().unwrap_or(line)))
        .filter(|line| !line.is_empty())
        .collect();
    let lines = printed[printed.len().saturating_sub(MAX_LOGIN_OUTPUT_LINES)..].join(" ");
    if utf16_length(&lines) > MAX_ERROR_MESSAGE_LENGTH {
        format!(
            "…{}",
            js_trim_start(utf16_suffix(&lines, MAX_ERROR_MESSAGE_LENGTH))
        )
    } else {
        lines
    }
}

/// `Runtime`: the `AcpSessionRuntime` members sign-in uses.
pub trait Runtime: Send + Sync {
    fn initialize(&self) -> BoxFuture<'_, Result<Value, AcpError>>;
    /// `None` when the runtime has no `authenticate`.
    fn authenticate<'a>(
        &'a self,
        method_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<(), AcpError>>>;
    fn start(&self) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AcpError>>;
    fn handle_elicitation(&self, handler: ElicitationHandler);
    fn logout(&self) -> BoxFuture<'_, Result<(), AcpError>>;
    /// Closes the scope the runtime was built in, which ends the agent process.
    fn close(&self) -> BoxFuture<'_, ()>;
}

/// `AcpSessionRuntime.layer`.
pub trait AcpAuthRuntimeFactory: Send + Sync {
    fn build(
        &self,
        options: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn Runtime>, AcpError>>;
}

/// The `AcpRegistryCatalog` methods sign-in uses.
pub trait AcpRegistryAuthCatalog: AcpRegistryCatalog {
    fn inspect<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<AcpRegistryInspection, AcpRegistryError>>;
}

/// The options of `makeAcpRegistryAuth`.
pub struct AcpRegistryAuthOptions {
    pub instance_id: String,
    pub settings: AcpRegistrySettings,
    pub cwd: String,
    pub environment: HashMap<String, String>,
    pub on_changed: Arc<dyn Fn(bool) -> BoxFuture<'static, ()> + Send + Sync>,
}

/// The services `makeAcpRegistryAuth` reads from its Effect context.
pub struct AcpRegistryAuthServices {
    pub catalog: Arc<dyn AcpRegistryAuthCatalog>,
    pub runtimes: Arc<dyn AcpAuthRuntimeFactory>,
    pub pty: Option<Arc<dyn PtyAdapter>>,
    pub coordinator: Option<Arc<dyn AcpAuthStartups>>,
}

type SetupFuture<T> = BoxFuture<'static, Result<T, ProviderSetupError>>;

/// `AcpRegistryRuntimeCoordinator`: how the agents that sign-in starts take turns with the agents
/// of sessions and probes.
pub trait AcpAuthStartups: Send + Sync {
    /// `withForegroundStartup`.
    fn foreground(&self, agent_key: &str, work: SetupFuture<()>) -> SetupFuture<()>;

    /// `runBackgroundProbe`; `None` when a foreground startup of the agent stopped it.
    fn background_probe(
        &self,
        agent_key: &str,
        work: SetupFuture<Vec<ProviderAuthMethod>>,
    ) -> SetupFuture<Option<Vec<ProviderAuthMethod>>>;
}

impl AcpAuthStartups for AcpRegistryRuntimeCoordinator {
    fn foreground(&self, agent_key: &str, work: SetupFuture<()>) -> SetupFuture<()> {
        let (coordinator, agent_key) = (self.clone(), agent_key.to_owned());
        async move {
            coordinator
                .with_foreground_startup(&agent_key, move || work)
                .await
        }
        .boxed()
    }

    fn background_probe(
        &self,
        agent_key: &str,
        work: SetupFuture<Vec<ProviderAuthMethod>>,
    ) -> SetupFuture<Option<Vec<ProviderAuthMethod>>> {
        let (coordinator, agent_key) = (self.clone(), agent_key.to_owned());
        async move {
            coordinator
                .run_background_probe(&agent_key, move || work)
                .await
        }
        .boxed()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Closes the scope when the work that owns it is dropped before it could close it itself.
struct CloseScopeOnDrop(ProviderAuthScope);

impl Drop for CloseScopeOnDrop {
    fn drop(&mut self) {
        if let Ok(runtime) = Handle::try_current() {
            let scope = self.0.clone();
            runtime.spawn(async move { scope.close().await });
        }
    }
}

/// Ends the sign-in terminal, also when the sign-in is cancelled.
struct LoginTerminal {
    process: Arc<dyn PtyProcess>,
    detach_data: Box<dyn Fn() + Send + Sync>,
    detach_exit: Box<dyn Fn() + Send + Sync>,
}

impl Drop for LoginTerminal {
    fn drop(&mut self) {
        (self.detach_data)();
        (self.detach_exit)();
        self.process.kill(None);
    }
}

#[derive(Default)]
struct LoginOutput {
    /// The start of a character that the next chunk completes.
    pending: Vec<u8>,
    // Kept in the callback so output that arrives just before exit is not lost to the reader.
    printed: String,
}

fn decode_chunk(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);
    let mut text = String::new();
    let mut consumed = 0;
    for part in pending.utf8_chunks() {
        text.push_str(part.valid());
        consumed += part.valid().len();
        let invalid = part.invalid();
        if invalid.is_empty() {
            continue;
        }
        let incomplete = consumed + invalid.len() == pending.len()
            && std::str::from_utf8(invalid).is_err_and(|error| error.error_len().is_none());
        if incomplete {
            break;
        }
        text.push('\u{fffd}');
        consumed += invalid.len();
    }
    pending.drain(..consumed);
    text
}

type KnownMethods = (Option<String>, Vec<ProviderAuthMethod>);

struct AcpRegistryAuth {
    options: AcpRegistryAuthOptions,
    services: AcpRegistryAuthServices,
    agent_key: String,
    known_methods: Mutex<Option<KnownMethods>>,
}

impl AcpRegistryAuth {
    fn failure(
        &self,
        operation: &str,
        detail: &str,
        cause: Option<&dyn Any>,
    ) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: self.options.instance_id.clone(),
            operation: operation.to_owned(),
            detail: format_failure_detail(detail, cause),
            cause: cause.and_then(failure_cause).map(Box::new),
        }
    }

    async fn resolve(&self) -> Result<ResolvedAcpRegistryAgent, ProviderSetupError> {
        self.services
            .catalog
            .resolve(
                &self.options.settings,
                &self.options.cwd,
                &self.options.environment,
            )
            .await
            .map_err(|cause| {
                self.failure(
                    "start",
                    "Could not prepare the selected ACP agent.",
                    Some(&cause),
                )
            })
    }

    /// `makeRuntime`; the runtime is closed with `scope`.
    async fn make_runtime(
        &self,
        spawn: &AcpSpawnInput,
        scope: &ProviderAuthScope,
    ) -> Result<Arc<dyn Runtime>, ProviderSetupError> {
        let runtime = self
            .services
            .runtimes
            .build(AcpSessionRuntimeOptions {
                spawn: spawn.clone(),
                cwd: self.options.cwd.clone(),
                authenticate_on_auth_required: false,
                client_capabilities: json!({
                    "auth": { "terminal": self.services.pty.is_some() },
                    "elicitation": { "url": {} },
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false,
                }),
                client_name: "t3-code-provider-auth",
                client_version: "0.0.0",
                auth_method_id: None,
                on_initialized: None,
            })
            .await
            .map_err(|cause| {
                self.failure(
                    "start",
                    "Could not start the selected ACP agent.",
                    Some(&cause),
                )
            })?;
        let closing = Arc::clone(&runtime);
        scope.add_finalizer(async move { closing.close().await });
        Ok(runtime)
    }

    async fn inspect_methods(
        &self,
        scope: &ProviderAuthScope,
    ) -> Result<Vec<ProviderAuthMethod>, ProviderSetupError> {
        let inspected = self
            .services
            .catalog
            .inspect(&self.options.settings, &self.options.environment)
            .await
            .map_err(|cause| {
                self.failure(
                    "methods",
                    "Could not inspect the selected ACP agent.",
                    Some(&cause),
                )
            })?;
        let AcpRegistryInspection::Ready { version, .. } = inspected else {
            return Err(self.failure("methods", "Prepare this ACP agent before signing in.", None));
        };
        // Path overrides can change in place; cache discovery only for registry versions.
        if version.is_some()
            && let Some((known_version, methods)) = lock(&self.known_methods).as_ref()
            && *known_version == version
        {
            return Ok(methods.clone());
        }
        let resolved = self.resolve().await?;
        let runtime = self.make_runtime(&resolved.spawn, scope).await?;
        let initialized = runtime.initialize().await.map_err(|cause| {
            self.failure(
                "methods",
                "Could not discover this agent's sign-in methods.",
                Some(&cause),
            )
        })?;
        let auth_methods = initialized
            .get("authMethods")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let advertised: Vec<ProviderAuthMethod> =
            normalize_acp_registry_auth_methods(auth_methods, None)
                .into_iter()
                .filter(|method| {
                    utf16_length(&method.id) <= 128
                        && (method.method_type != "terminal" || self.services.pty.is_some())
                })
                .take(32)
                .filter_map(|method| {
                    let method_type = match method.method_type.as_str() {
                        "env_var" => ProviderAuthMethodType::Credentials,
                        "terminal" => ProviderAuthMethodType::Terminal,
                        "agent" => ProviderAuthMethodType::Agent,
                        _ => return None,
                    };
                    Some(ProviderAuthMethod {
                        id: method.id,
                        account_email: None,
                        can_remove: None,
                        name: method.name,
                        description: method.description,
                        method_type,
                    })
                })
                .collect();
        *lock(&self.known_methods) = Some((version, advertised.clone()));
        Ok(advertised)
    }

    async fn discover_methods(
        self: Arc<Self>,
    ) -> Result<Vec<ProviderAuthMethod>, ProviderSetupError> {
        let scope = ProviderAuthScope::make();
        let _guard = CloseScopeOnDrop(scope.clone());
        let discovered =
            tokio::time::timeout(Duration::from_secs(30), self.inspect_methods(&scope)).await;
        scope.close().await;
        discovered.unwrap_or_else(|_| {
            Err(self.failure(
                "methods",
                "The ACP agent did not advertise sign-in methods in time.",
                None,
            ))
        })
    }

    async fn methods(self: Arc<Self>) -> Result<Vec<ProviderAuthMethod>, ProviderSetupError> {
        let Some(coordinator) = self.services.coordinator.clone() else {
            return self.discover_methods().await;
        };
        let discovering = Arc::clone(&self);
        coordinator
            .background_probe(&self.agent_key, discovering.discover_methods().boxed())
            .await?
            .ok_or_else(|| {
                self.failure(
                    "methods",
                    "Sign-in discovery was interrupted by an active provider session. Try again.",
                    None,
                )
            })
    }

    async fn run_terminal(
        &self,
        resolved: &ResolvedAcpRegistryAgent,
        method: &Value,
        context: &ProviderAuthFlowContext,
    ) -> Result<(), ProviderSetupError> {
        let Some(pty) = &self.services.pty else {
            return Err(self.failure(
                "start",
                "Interactive provider login is unavailable on this environment.",
                None,
            ));
        };
        let (exited, mut exit) = watch::channel(None::<i64>);
        let (output, mut chunks) = broadcast::channel::<String>(64);
        let mut args = resolved.spawn.args.clone();
        args.extend(
            method
                .get("args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        let mut env = self.options.environment.clone();
        env.extend(resolved.spawn.env.clone().unwrap_or_default());
        env.extend(
            method
                .get("env")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned()))),
        );
        let process: Arc<dyn PtyProcess> = Arc::from(
            pty.spawn(&PtySpawnInput {
                shell: resolved.spawn.command.clone(),
                args: Some(args),
                cwd: self.options.cwd.clone(),
                cols: 80,
                rows: 24,
                env,
            })
            .map_err(|cause| {
                self.failure(
                    "start",
                    "Could not open the provider sign-in terminal.",
                    Some(&cause),
                )
            })?,
        );
        let login_output = Arc::new(Mutex::new(LoginOutput::default()));
        let received = Arc::clone(&login_output);
        let sending = output.clone();
        let detach_data = process.on_data(Box::new(move |bytes| {
            let mut received = lock(&received);
            let data = decode_chunk(&mut received.pending, &bytes);
            if data.is_empty() {
                return;
            }
            let printed = format!("{}{data}", received.printed);
            received.printed = utf16_suffix(&printed, 4_096).to_owned();
            // Sending under the lock keeps chunk order; it fails only when nobody reads.
            let _ = sending.send(utf16_suffix(&data, 16_384).to_owned());
        }));
        let detach_exit = process.on_exit(Box::new(move |event| {
            exited.send_if_modified(|code| {
                let first = code.is_none();
                code.get_or_insert(event.exit_code);
                first
            });
        }));
        let terminal = LoginTerminal {
            process,
            detach_data,
            detach_exit,
        };
        let process = Arc::clone(&terminal.process);
        let update = |transcript: &str, output_offset: u64| {
            let process = Arc::clone(&process);
            context.set_interaction(
                ProviderAuthInteraction::Terminal {
                    id: "terminal".to_owned(),
                    output: transcript.to_owned(),
                    output_offset: Some(output_offset),
                },
                Some(Arc::new(move |response, _| {
                    // `PtyProcess` cannot fail a write or a resize, so there is no "terminal is
                    // no longer available" answer.
                    if let ProviderAuthResponse::Terminal { data, binary, size } = response {
                        if let Some(size) = size {
                            process.resize(size.cols, size.rows);
                        }
                        if !data.is_empty() {
                            process.write(&pty_input(&data, binary));
                        }
                    }
                    Box::pin(std::future::ready(Ok(())))
                })),
                None,
            );
        };
        let mut transcript = String::new();
        let mut output_offset = 0_u64;
        update(&transcript, output_offset);
        let code = loop {
            tokio::select! {
                biased;
                chunk = chunks.recv() => match chunk {
                    Ok(data) => {
                        output_offset += utf16_length(&data) as u64;
                        let joined = format!("{transcript}{data}");
                        transcript = utf16_suffix(&joined, 16_384).to_owned();
                        update(&transcript, output_offset);
                    }
                    // The oldest chunks are dropped when the reader falls behind. `output` is
                    // alive here, so the channel cannot be closed.
                    Err(_) => continue,
                },
                code = async { exit.wait_for(Option::is_some).await.map(|code| *code) } => {
                    break code.ok().flatten();
                }
            }
        };
        if code != Some(0) {
            let printed = lock(&login_output).printed.clone();
            return Err(ProviderSetupError {
                instance_id: self.options.instance_id.clone(),
                operation: "start".to_owned(),
                detail: append_detail(
                    "The provider login command did not finish successfully.",
                    &last_printed_lines(&printed),
                ),
                cause: None,
            });
        }
        Ok(())
    }

    fn elicitation_handler(context: ProviderAuthFlowContext) -> ElicitationHandler {
        Arc::new(move |request: Value| {
            let context = context.clone();
            Box::pin(async move {
                let decline = json!({ "action": "decline" });
                let field = |name: &str| request.get(name).and_then(Value::as_str);
                let (Some("url"), Some(url), Some(id)) =
                    (field("mode"), field("url"), field("elicitationId"))
                else {
                    return decline;
                };
                let url = normalize_acp_registry_web_url(url);
                let id = js_trim(id);
                let Some(url) = url.filter(|_| !id.is_empty() && utf16_length(id) <= 128) else {
                    return decline;
                };
                let consent = Arc::new(watch::channel(None::<bool>).0);
                let mut answered = consent.subscribe();
                let answering = Arc::clone(&consent);
                context.set_interaction(
                    ProviderAuthInteraction::Browser {
                        id: id.to_owned(),
                        url,
                        requires_consent: true,
                        accepts_callback: None,
                    },
                    Some(Arc::new(move |response, _| {
                        if let ProviderAuthResponse::Browser { action } = response {
                            answering.send_if_modified(|answer| {
                                let first = answer.is_none();
                                answer.get_or_insert(
                                    action == provider_auth_flow::ProviderAuthBrowserAction::Accept,
                                );
                                first
                            });
                        }
                        Box::pin(std::future::ready(Ok(())))
                    })),
                    None,
                );
                let accepted = answered
                    .wait_for(Option::is_some)
                    .await
                    .is_ok_and(|answer| *answer == Some(true));
                if accepted {
                    json!({ "action": "accept" })
                } else {
                    decline
                }
            })
        })
    }

    async fn login(
        &self,
        method_id: &str,
        context: &ProviderAuthFlowContext,
        scope: &ProviderAuthScope,
    ) -> Result<(), ProviderSetupError> {
        let resolved = self.resolve().await?;
        let runtime_scope = ProviderAuthScope::make();
        let closing = runtime_scope.clone();
        scope.add_finalizer(async move { closing.close().await });
        let runtime = self.make_runtime(&resolved.spawn, &runtime_scope).await?;
        runtime.handle_elicitation(Self::elicitation_handler(context.clone()));
        let initialized = runtime.initialize().await.map_err(|cause| {
            self.failure(
                "start",
                "Could not initialize the selected ACP agent.",
                Some(&cause),
            )
        })?;
        let Some(method) = initialized
            .get("authMethods")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|method| method.get("id").and_then(Value::as_str) == Some(method_id))
        else {
            return Err(self.failure(
                "start",
                "The agent no longer advertises this sign-in method.",
                None,
            ));
        };
        let method_type = method.get("type").and_then(Value::as_str);
        if method_type == Some("terminal") {
            runtime_scope.close().await;
            self.run_terminal(&resolved, method, context).await?;
            // Terminal login is a separate invocation. Reconnect after it exits so
            // the ACP process reads the credentials its login command persisted.
            let verified = self.make_runtime(&resolved.spawn, scope).await?;
            context.verifying();
            verified.start().await.map_err(|cause| {
                self.failure(
                    "verify",
                    "The provider could not create a session after terminal sign-in.",
                    Some(&cause),
                )
            })?;
        } else {
            if matches!(method_type, None | Some("agent")) {
                let Some(authenticating) = runtime.authenticate(method_id) else {
                    return Err(self.failure(
                        "start",
                        "This runtime does not support explicit ACP sign-in.",
                        None,
                    ));
                };
                authenticating.await.map_err(|cause| {
                    self.failure(
                        "start",
                        "The ACP agent could not complete sign-in.",
                        Some(&cause),
                    )
                })?;
            }
            // Legacy env_var methods use the secret-backed environment fields in
            // provider settings. Never send their ID to authenticate.
            context.verifying();
            runtime.start().await.map_err(|cause| {
                self.failure(
                    "verify",
                    "The provider could not create a session after sign-in.",
                    Some(&cause),
                )
            })?;
        }
        Ok(())
    }

    async fn scoped_login(
        self: Arc<Self>,
        method_id: String,
        context: ProviderAuthFlowContext,
    ) -> Result<(), ProviderSetupError> {
        let scope = ProviderAuthScope::make();
        // The flow's scope is closed, and waited for, when the sign-in is cancelled.
        let closing = scope.clone();
        context
            .scope
            .add_finalizer(async move { closing.close().await });
        let result = self.login(&method_id, &context, &scope).await;
        scope.close().await;
        result
    }

    /// `authenticate`.
    async fn authenticate(
        self: Arc<Self>,
        method_id: String,
        context: ProviderAuthFlowContext,
    ) -> Result<(), ProviderSetupError> {
        if !self.options.settings.enabled {
            return Err(self.failure("start", "Enable this provider before signing in.", None));
        }
        let signing_in = Arc::clone(&self);
        match &self.services.coordinator {
            Some(coordinator) => {
                coordinator
                    .foreground(
                        &self.agent_key,
                        signing_in.scoped_login(method_id, context).boxed(),
                    )
                    .await?;
            }
            None => signing_in.scoped_login(method_id, context).await?,
        }
        (self.options.on_changed)(true).await;
        Ok(())
    }

    async fn logout(self: Arc<Self>) -> Result<(), ProviderSetupError> {
        let scope = ProviderAuthScope::make();
        let _guard = CloseScopeOnDrop(scope.clone());
        let signed_out = tokio::time::timeout(Duration::from_secs(60), async {
            let resolved = self.resolve().await?;
            let runtime = self.make_runtime(&resolved.spawn, &scope).await?;
            runtime.logout().await.map_err(|cause| {
                self.failure(
                    "logout",
                    "This ACP agent could not sign out. It may not advertise logout support.",
                    Some(&cause),
                )
            })
        })
        .await;
        scope.close().await;
        signed_out.unwrap_or_else(|_| {
            Err(self.failure(
                "logout",
                "The ACP agent did not finish signing out in time.",
                None,
            ))
        })
    }

    async fn sign_out(self: Arc<Self>) -> Result<Option<String>, ProviderSetupError> {
        match &self.services.coordinator {
            Some(coordinator) => {
                let signing_out = Arc::clone(&self);
                coordinator
                    .foreground(&self.agent_key, signing_out.logout().boxed())
                    .await?;
            }
            None => Arc::clone(&self).logout().await?,
        }
        (self.options.on_changed)(false).await;
        Ok(None)
    }
}

fn agent_key(options: &AcpRegistryAuthOptions) -> String {
    if is_local_acp_source(&options.settings.source) {
        format!("local:{}", options.instance_id)
    } else {
        options.settings.agent_id.clone()
    }
}

/// ACP omits credential scope; assume an agent's instances share credentials in this
/// environment.
fn credential_binding(agent_key: &str) -> CredentialBinding {
    CredentialBinding {
        owner: "provider".to_owned(),
        key: format!("acp:{agent_key}"),
    }
}

/// The flow that signs in with `method_id` and nothing else, for a process that runs it for a
/// server which found the methods itself and keeps the rest of the controller. The agent still has
/// to advertise the method.
pub fn make_acp_registry_sign_in(
    options: AcpRegistryAuthOptions,
    services: AcpRegistryAuthServices,
    method_id: String,
    scope: &ProviderAuthScope,
) -> Controller {
    let agent_key = agent_key(&options);
    let instance_id = options.instance_id.clone();
    let binding = credential_binding(&agent_key);
    let refused = ProviderSetupError {
        instance_id: instance_id.clone(),
        operation: "logout".to_owned(),
        detail: "The server signs out of ACP agents.".to_owned(),
        cause: None,
    };
    let auth = Arc::new(AcpRegistryAuth {
        options,
        services,
        agent_key,
        known_methods: Mutex::new(None),
    });
    let method = ProviderAuthMethod {
        id: method_id.clone(),
        account_email: None,
        can_remove: None,
        name: method_id.clone(),
        description: None,
        method_type: ProviderAuthMethodType::Agent,
    };
    provider_auth_flow::make(
        ProviderAuthFlowOptions {
            instance_id,
            credential_binding: binding,
            methods: Arc::new(move || Box::pin(std::future::ready(Ok(vec![method.clone()])))),
            default_method_id: Some(method_id),
            refresh_methods_after_auth: false,
            authenticate: Arc::new(move |method_id, context| {
                Box::pin(Arc::clone(&auth).authenticate(method_id, context))
            }),
            logout: Arc::new(move || Box::pin(std::future::ready(Err(refused.clone())))),
            remove_method: None,
            timeout_ms: None,
        },
        scope,
    )
}

/// `makeAcpRegistryAuth`. Closing `scope` ends a running sign-in.
pub fn make_acp_registry_auth(
    options: AcpRegistryAuthOptions,
    services: AcpRegistryAuthServices,
    scope: &ProviderAuthScope,
) -> Controller {
    let agent_key = agent_key(&options);
    let instance_id = options.instance_id.clone();
    let default_method_id =
        Some(options.settings.auth_method_id.clone()).filter(|id| !id.is_empty());
    let credential_binding = credential_binding(&agent_key);
    let auth = Arc::new(AcpRegistryAuth {
        options,
        services,
        agent_key,
        known_methods: Mutex::new(None),
    });
    let (discovering, authenticating, signing_out) = (Arc::clone(&auth), Arc::clone(&auth), auth);
    provider_auth_flow::make(
        ProviderAuthFlowOptions {
            instance_id,
            credential_binding,
            methods: Arc::new(move || Box::pin(Arc::clone(&discovering).methods())),
            default_method_id,
            refresh_methods_after_auth: false,
            authenticate: Arc::new(move |method_id, context| {
                Box::pin(Arc::clone(&authenticating).authenticate(method_id, context))
            }),
            logout: Arc::new(move || Box::pin(Arc::clone(&signing_out).sign_out())),
            remove_method: None,
            timeout_ms: None,
        },
        scope,
    )
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
