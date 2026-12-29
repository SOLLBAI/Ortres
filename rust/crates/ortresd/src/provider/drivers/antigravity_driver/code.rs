#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/provider/Drivers/AntigravityDriver.ts` lines 452–748 (part 2), from the
//! code sign-in on: the auth flow, the catalog refresh and `create`. `makeDisposableRuntime`, which
//! only these use, is here as well.

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, ready};
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::acp_session_update::AcpParsedSessionEvent;
use ortres_provider::node_child_process::{ChildCommand, chunks, spawn_child};
use ortres_provider::provider_acp::server_adapter::acp_runtime::{
    AcpPromptOptions, AcpRequestHandler, AcpRuntime, AcpRuntimeRef, AcpSessionRuntimeEvent,
    AcpSetConfigOptionOptions,
};
use ortres_provider::provider_acp::server_adapter::acp_session_scope::AcpScope;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result as acp_probe;
use ortres_provider::provider_adapter_input::RuntimeMode;
use ortres_provider::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
    default_provider_continuation_identity,
};
use ortres_provider::provider_core::server_errors::ProviderDriverError;
use ortres_provider::provider_core::server_instance_identity::{
    WithInstanceIdentityInput, with_instance_identity,
};
use ortres_provider::provider_core::server_managed_provider::ManagedProviderHost;
use ortres_provider::provider_core::server_model_catalog::apply_model_catalog;
use ortres_provider::provider_core::server_snapshot::ServerProvider;
use ortres_provider::provider_core::server_snapshot_probe::timeout_option;
use ortres_provider::provider_options::OptionValue;
use ortres_provider::server_acp_session_router::AcpError;
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWriteExt as _, BufReader};
use tokio::sync::oneshot;

use super::{
    AntigravityDriverEnv, AntigravityDriverSettings, AntigravityLaunch, AntigravityLaunchServices,
    DRIVER_KIND, DriverRuntime, OwnedScope, RunAntigravityUsageCommand, RuntimeFactory,
    RuntimeRequest, close_scope, error_surface, lock, refresh_failure_detail, refused_by_setup,
    refused_runtime_detail, requires_sign_in,
};
use crate::antigravity_auth_support::rule_copies_json::OnAuthorizationUrlFn;
use crate::antigravity_auth_support::{
    AcpErrorSurface, AntigravityAuthMethod, antigravity_auth_config_issue, antigravity_auth_label,
    antigravity_auth_uses_browser, resolve_antigravity_instance_directories,
};
use crate::antigravity_callback::ProviderSetupError;
use crate::antigravity_session_files::{
    ReadMetadataRowsFn, RemoveSessionFilesInput, remove_antigravity_session_files,
    retire_antigravity_runtime_temp_dirs,
};
use crate::antigravity_skills::{discover_antigravity_skills, resolve_antigravity_user_home};
use crate::provider::acp::antigravity_acp_support::{
    AntigravityModelRuntime, antigravity_model_options, antigravity_thinking_config,
};
use crate::provider::antigravity_adapter_v2::{
    AntigravityAdapterV2Options, AntigravityRuntimeError, MakeAntigravityRuntime,
    make_antigravity_adapter_v2,
};
use crate::provider::antigravity_auth::{
    AcpSessionRuntimeStartResult, AntigravityAuth, AntigravityAuthClock, AntigravityAuthFailure,
    AntigravityAuthOptions, AntigravityAuthRuntime, AntigravityCodeLogin, ProcessLease,
    StopProcessFn, WithProcessError, make_antigravity_auth,
};
use crate::provider::antigravity_provider::{
    AntigravityAuthLabel, AntigravityProbeError, AntigravityProvider, AntigravityProviderOptions,
    make_antigravity_provider,
};
use crate::provider::antigravity_usage_limits::{
    AntigravityUsageCommandOutput, AntigravityUsageProbeError, AntigravityUsageProbeInput,
    make_antigravity_usage_probe,
};
use crate::provider::drivers::antigravity_usage::ANTIGRAVITY_USAGE_READER;
use crate::provider::provider_instance_registry::Scope;
use crate::provider::session_members::{AntigravitySessionRequest, AntigravitySessions};
use crate::text_generation::antigravity_text_generation::{
    AntigravityHelperRequest, AntigravityRequestHandler,
    AntigravityRuntimeError as TextRuntimeError, AntigravitySessionUpdateHandler,
    AntigravityTextGenerationOptions, AntigravityTextRuntime,
    is_antigravity_text_generation_available, make_antigravity_text_generation,
};

const REFRESH_TIMEOUT_MS: u64 = 90_000;
const GOOGLE_ACCOUNTS: &str = "https://accounts.google.com/";

type Auth = AntigravityAuth<DisposableRuntime>;

/// The workspace rows of a session database, for CLIs that write no sidecar. Any failure is `None`.
fn read_metadata_rows() -> ReadMetadataRowsFn {
    Arc::new(|database_path, max_bytes| {
        Box::pin(async move {
            let read = tokio::task::spawn_blocking(move || {
                use rusqlite::{Connection, OpenFlags};
                let database =
                    Connection::open_with_flags(database_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                database.busy_timeout(std::time::Duration::from_millis(100))?;
                let mut statement = database.prepare(
                    "SELECT data FROM trajectory_metadata_blob WHERE length(data) <= ? LIMIT 2",
                )?;
                let max_bytes = i64::try_from(max_bytes).unwrap_or(i64::MAX);
                statement
                    .query_map([max_bytes], |row| row.get::<_, Vec<u8>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            });
            read.await.ok()?.ok()
        })
    })
}

/// The process that `makeAntigravityUsageProbe` spawns.
pub fn live_antigravity_usage_command() -> RunAntigravityUsageCommand {
    Arc::new(|command| {
        async move {
            let failed = |cause: String| AntigravityUsageProbeError { cause };
            let child = spawn_child(&ChildCommand {
                command: command.executable,
                args: command.args,
                cwd: Some(command.cwd),
                env: Some(command.env.into_iter().collect()),
                extend_env: false,
                ..ChildCommand::default()
            })
            .map_err(|error| failed(error.to_string()))?;
            // An unauthenticated CLI never blocks waiting for an auth code.
            drop(child.scope.take_stdin());
            let (stdout, stderr, exit_code) = tokio::join!(
                chunks(child.stdout).collect::<Vec<_>>(),
                chunks(child.stderr).collect::<Vec<_>>(),
                child.scope.exit_code(),
            );
            child.scope.close().await;
            Ok(AntigravityUsageCommandOutput {
                stdout: stdout.concat(),
                stderr: stderr.concat(),
                exit_code: exit_code.map_err(failed)?,
            })
        }
        .boxed()
    })
}

fn auth_failure(error: AcpError) -> AntigravityAuthFailure {
    match error.error_tag {
        "AcpRequestError" => AntigravityAuthFailure::AcpRequest {
            code: error.code,
            error_message: error.error_message,
            method: error.method,
        },
        "AcpProcessExitedError" => AntigravityAuthFailure::AcpProcessExited {
            code: error.details.exit_code,
            signal: error.details.signal,
        },
        _ => AntigravityAuthFailure::Other,
    }
}

fn made_auth_failure(error: AntigravityRuntimeError) -> AntigravityAuthFailure {
    match error {
        AntigravityRuntimeError::Acp(error) => auth_failure(error),
        AntigravityRuntimeError::Setup(error) => error.into(),
    }
}

/// The runtime of `makeDisposableRuntime`, whose session files go when its scope closes.
pub struct DisposableRuntime {
    runtime: Arc<DriverRuntime>,
    session_id: Arc<Mutex<Option<String>>>,
    /// Set when nothing else closes the scope.
    owner: Mutex<Option<OwnedScope>>,
}

impl DisposableRuntime {
    async fn open(&self) -> Result<acp_probe::AcpSessionRuntimeStartResult, AcpError> {
        let started = self.runtime.start().await?;
        *lock(&self.session_id) = Some(started.session_id.clone());
        Ok(started)
    }
}

impl AntigravityAuthRuntime for DisposableRuntime {
    fn initialize(&self) -> BoxFuture<'_, Result<Value, AntigravityAuthFailure>> {
        async { self.runtime.initialize().await.map_err(auth_failure) }.boxed()
    }

    fn start(&self) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AntigravityAuthFailure>> {
        async {
            let started = self.open().await.map_err(auth_failure)?;
            Ok(AcpSessionRuntimeStartResult {
                session_id: started.session_id,
                initialize_result: started.initialize_result,
                session_setup_result: started.session_setup_result,
            })
        }
        .boxed()
    }

    fn request<'a>(
        &'a self,
        method: &'a str,
        payload: Value,
    ) -> BoxFuture<'a, Result<Value, AntigravityAuthFailure>> {
        async move {
            let answer = self.runtime.request(method, payload).await;
            answer.map_err(auth_failure)
        }
        .boxed()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        async {
            let owner = lock(&self.owner).take();
            match owner {
                Some(owner) => owner.close().await,
                None => self.runtime.dispose().await,
            }
        }
        .boxed()
    }
}

/// A runtime factory with the rest of the instance.
#[derive(Clone)]
struct DriverFactory {
    runtimes: RuntimeFactory,
    provider: Arc<AntigravityProvider>,
    env: Arc<AntigravityDriverEnv>,
}

impl RuntimeFactory {
    /// `makeDisposableRuntime`.
    async fn make_disposable_runtime(
        &self,
        scope: &AcpScope,
        on_authorization_url: Option<OnAuthorizationUrlFn>,
    ) -> Result<DisposableRuntime, AntigravityRuntimeError> {
        let cwd = self
            .launch
            .setup_directory(scope, "t3-antigravity-setup-")
            .await
            .map_err(AntigravityRuntimeError::Setup)?;
        let session_id: Arc<Mutex<Option<String>>> = Arc::default();
        scope
            .add_finalizer({
                let session_id = Arc::clone(&session_id);
                let profile_directory = self.launch.directories.profile.clone();
                let cwd = cwd.clone();
                async move {
                    let session_id = lock(&session_id).clone();
                    remove_antigravity_session_files(
                        &RemoveSessionFilesInput {
                            profile_directory: &profile_directory,
                            session_id: session_id.as_deref(),
                            cwd: &cwd,
                        },
                        &read_metadata_rows(),
                    )
                    .await;
                }
            })
            .await;
        let request = RuntimeRequest::Helper {
            cwd,
            on_authorization_url,
        };
        Ok(DisposableRuntime {
            runtime: self.make_runtime(scope, request).await?,
            session_id,
            owner: Mutex::new(None),
        })
    }

    /// `makeDisposableRuntime` in a scope of its own.
    pub(crate) async fn make_auth_runtime(
        &self,
        on_authorization_url: Option<OnAuthorizationUrlFn>,
    ) -> Result<Arc<DisposableRuntime>, AntigravityAuthFailure> {
        let owned = OwnedScope::make();
        let scope = owned.scope();
        match self
            .make_disposable_runtime(&scope, on_authorization_url)
            .await
        {
            Ok(mut runtime) => {
                runtime.owner = Mutex::new(Some(owned));
                Ok(Arc::new(runtime))
            }
            Err(error) => {
                owned.close().await;
                Err(made_auth_failure(error))
            }
        }
    }
}

/// Hands every trimmed line that is a Google link to `on_authorization_url`.
async fn read_login_output(
    stdout: Option<impl AsyncRead + Unpin>,
    on_authorization_url: OnAuthorizationUrlFn,
) -> Result<(), String> {
    let Some(stdout) = stdout else {
        return Ok(());
    };
    let mut stdout = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = stdout.read_until(b'\n', &mut line).await;
        if read.map_err(|error| error.to_string())? == 0 {
            return Ok(());
        }
        for line in String::from_utf8_lossy(&line).split('\r').map(js_trim) {
            if line.starts_with(GOOGLE_ACCOUNTS) {
                on_authorization_url(line.to_owned())
                    .await
                    .map_err(|error| format!("{error:?}"))?;
            }
        }
    }
}

/// `codeLogin`. The agy CLI ignores T3's browser helper during ACP `authenticate`, so Google
/// sign-in runs its remote-friendly `--login`, which stores the sign-in where the ACP process
/// reads it.
pub(crate) async fn code_login(
    launch: Arc<AntigravityLaunch>,
    on_authorization_url: OnAuthorizationUrlFn,
) -> Result<Option<AntigravityCodeLogin>, AntigravityAuthFailure> {
    if launch.auth.auth_method != AntigravityAuthMethod::OauthPersonal {
        return Ok(None);
    }
    let owned = OwnedScope::make();
    let scope = owned.scope();
    match start_code_login(&launch, &scope, on_authorization_url).await {
        Ok((submit, completed)) => Ok(Some(AntigravityCodeLogin {
            submit,
            completed,
            close: owned.close().boxed(),
        })),
        Err(error) => {
            owned.close().await;
            Err(made_auth_failure(error))
        }
    }
}

type StartedLogin = (
    Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>,
    BoxFuture<'static, Result<(), ProviderSetupError>>,
);

async fn start_code_login(
    launch: &Arc<AntigravityLaunch>,
    scope: &AcpScope,
    on_authorization_url: OnAuthorizationUrlFn,
) -> Result<StartedLogin, AntigravityRuntimeError> {
    let cwd = launch
        .setup_directory(scope, "t3-antigravity-login-")
        .await
        .map_err(AntigravityRuntimeError::Setup)?;
    let spawn = launch
        .prepare_spawn(scope, &cwd, &launch.process_environment)
        .await?
        .spawn;
    // Without a display it prints the link only, instead of opening a browser on this machine.
    let env = spawn
        .env
        .unwrap_or_default()
        .into_iter()
        .filter(|(name, _)| name != "DISPLAY" && name != "WAYLAND_DISPLAY")
        .collect();
    let mut args = spawn.args;
    args.push("--login".to_owned());
    let child = spawn_child(&ChildCommand {
        command: spawn.command,
        args,
        shell: false,
        cwd: Some(cwd),
        env: Some(env),
        extend_env: false,
        ..ChildCommand::default()
    })
    .map_err(|_| {
        AntigravityRuntimeError::Setup(
            launch.setup_error("start", "Could not start Antigravity sign-in."),
        )
    })?;
    let process = child.scope;
    let stdin = process.take_stdin();
    let exit_code = process.exit_code();
    scope
        .add_finalizer(async move { process.close().await })
        .await;

    let (submitted, code) = oneshot::channel::<String>();
    // A link that is never answered leaves stdin open.
    scope.fork_in(async move {
        if let (Ok(code), Some(mut stdin)) = (code.await, stdin) {
            // The exit code says whether the sign-in worked.
            let _ = stdin.write_all(format!("{code}\n").as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
    });
    let (ended, output) = oneshot::channel();
    let stdout = child.stdout;
    scope.fork_in(async move {
        // The receiver is gone once the sign-in was given up.
        let _ = ended.send(read_login_output(stdout, on_authorization_url).await);
    });
    let mut stderr = chunks(child.stderr);
    scope.fork_in(async move { while stderr.next().await.is_some() {} });

    let submitted = Arc::new(Mutex::new(Some(submitted)));
    let submit = Arc::new(move |response: String| {
        if let Some(submitted) = lock(&submitted).take() {
            let _ = submitted.send(response);
        }
        ready(()).boxed()
    });
    let launch = Arc::clone(launch);
    let completed = async move {
        let failed = |detail: &str| launch.setup_error("start", detail);
        // Stdout closes when the process exits, or this fails first on an unusable link.
        match output.await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                let detail = "Antigravity returned an invalid Google sign-in link.";
                return Err(failed(detail));
            }
            Err(_) => return Err(failed("Antigravity sign-in stopped unexpectedly.")),
        }
        match exit_code.await {
            Ok(0) => Ok(()),
            Ok(_) => Err(failed(
                "Antigravity could not finish Google sign-in. Start sign-in again.",
            )),
            Err(_) => Err(failed("Antigravity sign-in stopped unexpectedly.")),
        }
    }
    .boxed();
    Ok((submit, completed))
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn values(options: Option<&Value>) -> &[Value] {
    options
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// `publishCatalog` after `onSessionStarted`. The refresh also calls `onSignedInElsewhere`, which
/// does nothing during a sign-in.
async fn publish_catalog(
    provider: &Arc<AntigravityProvider>,
    session_setup_result: &Value,
    runtime: &DriverRuntime,
) {
    let mut events = runtime.get_events();
    let forwarded = Arc::clone(provider);
    let _events = AbortOnDrop(tokio::spawn(async move {
        while let Some(event) = events.next().await {
            match event {
                AcpSessionRuntimeEvent::EventStreamBarrier { acknowledge } => {
                    acknowledge.succeed(());
                }
                AcpSessionRuntimeEvent::Parsed(AcpParsedSessionEvent::ConfigOptionsUpdated {
                    config_options,
                    ..
                }) => forwarded.on_config_options_updated(values(Some(&config_options))),
                AcpSessionRuntimeEvent::Parsed(
                    AcpParsedSessionEvent::AvailableCommandsUpdated {
                        available_commands, ..
                    },
                ) => forwarded.on_available_commands(values(Some(&available_commands)), None),
                _ => {}
            }
        }
    }));
    // Thinking levels differ per model and are reported only for the selected one.
    let config_options = values(session_setup_result.get("configOptions"));
    let text =
        |option: &Value, key: &str| option.get(key).and_then(Value::as_str).map(str::to_owned);
    let current = config_options
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some("model"))
        .and_then(|option| text(option, "currentValue"));
    if antigravity_thinking_config(Some(config_options)).is_some()
        && let Some(current) = current
    {
        let models = antigravity_model_options(config_options)
            .into_iter()
            .filter_map(|model| text(model, "value"))
            .chain([current]);
        for model in models {
            if let Err(error) = runtime.set_model(&model).await {
                tracing::debug!(%error, model, "Could not select an Antigravity model");
            }
        }
    }
    runtime.drain_events().await;
}

/// `authFlow.withProcess`. The process stays registered while the lease lives.
async fn with_process<A: Send + 'static>(
    launch: &AntigravityLaunch,
    auth: &Auth,
    stop: StopProcessFn,
    task: BoxFuture<'static, A>,
) -> Result<(A, ProcessLease), ProviderSetupError> {
    let task = async move { Ok::<A, Infallible>(task.await) };
    auth.with_process(stop, task)
        .await
        .map_err(|error| match error {
            WithProcessError::Setup(error) => error,
            WithProcessError::Interrupted => launch.setup_error(
                "startProcess",
                "Antigravity sign-in or sign-out is in progress. Try again after it finishes.",
            ),
            WithProcessError::Task(never) => match never {},
        })
}

/// A text helper's runtime.
struct HelperRuntime {
    runtime: Arc<DriverRuntime>,
    _scope: OwnedScope,
}

impl AntigravityModelRuntime for HelperRuntime {
    fn get_config_options(&self) -> BoxFuture<'_, Vec<Value>> {
        self.runtime.get_config_options()
    }

    fn set_model<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        let set = self.runtime.set_model(model);
        async move { set.await.map_err(|error| error_surface(&error)) }.boxed()
    }

    fn set_config_option<'a>(
        &'a self,
        config_id: &'a str,
        value: &'a str,
        allow_unlisted_value: bool,
    ) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        let set = self.runtime.set_config_option(
            config_id,
            OptionValue::String(value.to_owned()),
            AcpSetConfigOptionOptions {
                allow_unlisted_value,
                ..AcpSetConfigOptionOptions::default()
            },
        );
        async move {
            let set = set.await;
            set.map(|_| ()).map_err(|error| error_surface(&error))
        }
        .boxed()
    }
}

impl AntigravityTextRuntime for HelperRuntime {
    fn start(&self) -> BoxFuture<'_, Result<String, AcpErrorSurface>> {
        async {
            let started = self.runtime.start().await;
            started
                .map(|started| started.session_id)
                .map_err(|error| error_surface(&error))
        }
        .boxed()
    }

    fn set_mode<'a>(&'a self, mode_id: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        async move {
            let set = self.runtime.set_mode(mode_id).await;
            set.map(|_| ()).map_err(|error| error_surface(&error))
        }
        .boxed()
    }

    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        self.runtime.get_events()
    }

    fn prompt(&self, payload: Value) -> BoxFuture<'_, Result<Value, AcpErrorSurface>> {
        async move {
            let answer = self.runtime.prompt(payload, AcpPromptOptions::default());
            answer.await.map_err(|error| error_surface(&error))
        }
        .boxed()
    }

    fn cancel(&self) -> BoxFuture<'_, Result<(), AcpErrorSurface>> {
        async {
            let cancelled = self.runtime.cancel().await;
            cancelled.map_err(|error| error_surface(&error))
        }
        .boxed()
    }

    fn handle_session_update(&self, handler: AntigravitySessionUpdateHandler) -> BoxFuture<'_, ()> {
        self.runtime
            .handle_session_update(Arc::new(move |notification| {
                handler(notification);
                ready(Ok(())).boxed()
            }))
    }

    fn handle_requests(&self, handler: AntigravityRequestHandler) -> BoxFuture<'_, ()> {
        let answer = move |request: AntigravityHelperRequest| -> AcpRequestHandler {
            let handler = Arc::clone(&handler);
            Arc::new(move |_, _| {
                let answer = handler(request)
                    .map_err(|error| AcpError::from(AcpErrorSurface::Request(error)));
                ready(answer).boxed()
            })
        };
        async move {
            use AntigravityHelperRequest as Request;
            let runtime = &self.runtime;
            runtime
                .handle_request_permission(answer(Request::Permission))
                .await;
            runtime
                .handle_elicitation(answer(Request::Elicitation))
                .await;
            runtime
                .handle_read_text_file(answer(Request::ReadTextFile))
                .await;
            runtime
                .handle_write_text_file(answer(Request::WriteTextFile))
                .await;
            runtime
                .handle_create_terminal(answer(Request::CreateTerminal))
                .await;
            runtime
                .handle_terminal_output(answer(Request::TerminalOutput))
                .await;
            runtime
                .handle_terminal_wait_for_exit(answer(Request::TerminalWaitForExit))
                .await;
            runtime
                .handle_terminal_kill(answer(Request::TerminalKill))
                .await;
            runtime
                .handle_terminal_release(answer(Request::TerminalRelease))
                .await;
            runtime
                .handle_unknown_ext_request(answer(Request::UnknownExtension))
                .await;
        }
        .boxed()
    }
}

/// `RememberedRuntimeModes`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RememberedRuntimeModes {
    auth_method: String,
    modes: Vec<RuntimeMode>,
}

fn read_runtime_modes(path: &Path, auth_method: AntigravityAuthMethod) -> Option<Vec<String>> {
    let contents = std::fs::read_to_string(path).ok()?;
    let saved: RememberedRuntimeModes = serde_json::from_str(&contents).ok()?;
    if saved.auth_method != auth_method.as_str() {
        return None;
    }
    serde_json::from_value(json!(saved.modes)).ok()
}

/// The `stampIdentity` option: `classifyModels`. A draft that is no `ServerProvider` leaves the
/// last one published.
fn stamp_identity(
    env: &AntigravityDriverEnv,
    identity: WithInstanceIdentityInput,
    enabled: bool,
) -> serde_json::Result<Arc<dyn Fn(Map<String, Value>) -> ServerProvider + Send + Sync>> {
    let stamp = move |draft: Value| {
        let draft = match draft {
            Value::Object(draft) => draft.into_iter().collect(),
            _ => std::collections::BTreeMap::new(),
        };
        serde_json::from_value::<ServerProvider>(json!(with_instance_identity(&identity, draft)))
    };
    let last = Mutex::new(stamp(json!({
        "enabled": enabled,
        "installed": false,
        "version": null,
        "status": "warning",
        "auth": { "status": "unknown" },
        "checkedAt": (env.snapshot.now_iso)(),
        "models": [],
        "slashCommands": [],
        "skills": [],
    }))?);
    let current_model_catalog = Arc::clone(&env.current_model_catalog);
    Ok(Arc::new(move |draft| {
        let catalog = current_model_catalog();
        let draft = apply_model_catalog(&Value::Object(draft), catalog.as_ref(), None);
        let mut last = lock(&last);
        match stamp(draft) {
            Ok(stamped) => *last = stamped,
            Err(error) => tracing::error!(%error, "Could not publish the Antigravity status."),
        }
        last.clone()
    }))
}

impl AntigravityLaunch {
    fn driver_error(
        &self,
        detail: impl Into<String>,
        cause: Option<String>,
    ) -> ProviderDriverError {
        ProviderDriverError {
            driver: DRIVER_KIND.to_owned(),
            instance_id: self.instance_id.clone(),
            detail: detail.into(),
            cause,
        }
    }

    /// `probe`. It must not spawn: the agent is a PyInstaller one-file bundle that unpacks about
    /// 1 GB per launch, and the health check runs every minute.
    async fn probe(&self, env: &AntigravityDriverEnv) -> Result<Value, AntigravityProbeError> {
        (env.refresh_model_catalog)();
        if let Some(issue) = self.auth_config_issue {
            return Err(AntigravityProbeError::Setup(
                self.setup_error("configure", issue),
            ));
        }
        let installation = (env.installation)().await.ok_or_else(|| {
            let detail = "Could not read provider installation settings.";
            AntigravityProbeError::Setup(self.setup_error("resolve", detail))
        })?;
        let executable = installation
            .resolve(
                Some(&self.settings.binary_path),
                Some(&self.process_environment),
            )
            .await
            .map_err(|cause| {
                AntigravityProbeError::Setup(self.setup_error("resolve", cause.detail))
            })?;
        Ok(json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": { "image": true, "audio": true, "embeddedContext": true },
                "sessionCapabilities": { "list": {}, "resume": {} },
            },
            "authMethods": [{ "id": "oauth-personal", "name": "Log in with Google" }],
            "agentInfo": {
                "name": "antigravity-acp",
                "title": "Google Antigravity",
                "version": executable.version.as_deref().unwrap_or("unknown"),
            },
        }))
    }

    fn provider_options(
        self: &Arc<Self>,
        env: &Arc<AntigravityDriverEnv>,
        stamp_identity: Arc<dyn Fn(Map<String, Value>) -> ServerProvider + Send + Sync>,
        runtime_modes_path: std::path::PathBuf,
    ) -> AntigravityProviderOptions {
        let auth_method = self.auth.auth_method;
        let (probe, probe_usage) = (Arc::clone(self), Arc::clone(self));
        let (probe_env, usage_env) = (Arc::clone(env), Arc::clone(env));
        let profile_directory = self.directories.profile.clone();
        AntigravityProviderOptions {
            enabled: self.settings.enabled,
            environment: self.process_environment.clone(),
            stamp_identity,
            probe: Arc::new(move || {
                let (launch, env) = (Arc::clone(&probe), Arc::clone(&probe_env));
                async move { launch.probe(&env).await }.boxed()
            }),
            supports_text_generation: Arc::new(move || {
                let profile_directory = profile_directory.clone();
                async move {
                    let available = tokio::task::spawn_blocking(move || {
                        is_antigravity_text_generation_available(&profile_directory)
                    });
                    matches!(available.await, Ok(Ok(true)))
                }
                .boxed()
            }),
            probe_usage: Some(Arc::new(move || {
                let (launch, env) = (Arc::clone(&probe_usage), Arc::clone(&usage_env));
                async move {
                    let resolved = match (env.installation)().await {
                        Some(installation) => installation
                            .resolve(
                                Some(&launch.settings.binary_path),
                                Some(&launch.process_environment),
                            )
                            .await
                            .ok(),
                        None => None,
                    };
                    let run = Arc::clone(&env.run_usage_command);
                    let usage = make_antigravity_usage_probe(
                        AntigravityUsageProbeInput {
                            profile_directory: launch.directories.profile.clone(),
                            auth_method: auth_method.as_str().to_owned(),
                            resolve_executable: resolved
                                .map(|executable| executable.executable_path),
                            base_env: Some(launch.process_environment.clone()),
                        },
                        move |command| run(command),
                    );
                    usage.probe().await
                }
                .boxed()
            })),
            // `usage.clear` is `Effect.void`.
            clear_usage: None,
            auth: Some(AntigravityAuthLabel {
                auth_type: auth_method.as_str().to_owned(),
                label: antigravity_auth_label(auth_method).to_owned(),
            }),
            remembered_runtime_modes: read_runtime_modes(&runtime_modes_path, auth_method),
            remember_runtime_modes: Some(Arc::new(move |modes| {
                let path = runtime_modes_path.clone();
                async move {
                    let contents =
                        json!({ "authMethod": auth_method.as_str(), "modes": modes }).to_string();
                    let saved = tokio::task::spawn_blocking(move || {
                        write_file_string_atomically(path, &contents)
                    });
                    if !matches!(saved.await, Ok(Ok(()))) {
                        tracing::warn!("Could not save Antigravity permission modes.");
                    }
                }
                .boxed()
            })),
            now_iso: Arc::clone(&env.snapshot.now_iso),
            sleep: Arc::clone(&env.snapshot.commands.sleep),
        }
    }
}

struct Refresh {
    factory: DriverFactory,
    auth: Auth,
}

impl Refresh {
    /// Starts a runtime and publishes what it offers, then waits for its process to be gone.
    async fn run(&self) -> Result<(), AntigravityRuntimeError> {
        let owned = OwnedScope::make();
        let scope = owned.scope();
        let stop: StopProcessFn = {
            let scope = scope.clone();
            Arc::new(move || close_scope(scope.clone()).boxed())
        };
        let (factory, auth) = (self.factory.clone(), self.auth.clone());
        let task = async move {
            let runtime = factory
                .runtimes
                .make_disposable_runtime(&scope, None)
                .await?;
            let started = runtime.open().await.map_err(AntigravityRuntimeError::Acp)?;
            let provider = &factory.provider;
            let (initialized, setup) = (&started.initialize_result, &started.session_setup_result);
            provider.on_session_started(initialized, setup, None).await;
            auth.on_signed_in_elsewhere().await;
            publish_catalog(provider, setup, &runtime.runtime).await;
            Ok(())
        }
        .boxed();
        let result = with_process(&self.factory.runtimes.launch, &self.auth, stop, task).await;
        owned.close().await;
        match result {
            Ok((refreshed, _lease)) => refreshed,
            Err(refused) => Err(AntigravityRuntimeError::Setup(refused)),
        }
    }

    /// `refreshModels`.
    async fn refresh_models(self: Arc<Self>) -> Result<(), ProviderDriverError> {
        let launch = &self.factory.runtimes.launch;
        let sleep = &self.factory.env.snapshot.commands.sleep;
        let Some(refreshed) = timeout_option(sleep, REFRESH_TIMEOUT_MS, self.run()).await else {
            return Err(launch.driver_error(
                "Antigravity model refresh timed out. Try again or check Google sign-in.",
                None,
            ));
        };
        let Err(cause) = refreshed else {
            return Ok(());
        };
        let detail = if requires_sign_in(&cause) {
            self.factory.provider.on_auth_required().await;
            "Sign in to Antigravity in provider settings before refreshing models.".to_owned()
        } else {
            match &cause {
                AntigravityRuntimeError::Setup(error)
                    if matches!(error.operation.as_str(), "configure" | "resolve" | "start") =>
                {
                    error.detail.clone()
                }
                AntigravityRuntimeError::Setup(_) => super::REFRESH_FAILED.to_owned(),
                AntigravityRuntimeError::Acp(error) => refused_runtime_detail(error)
                    .map_or_else(|| refresh_failure_detail(error), str::to_owned),
            }
        };
        let cause = match cause {
            AntigravityRuntimeError::Acp(error) => error.to_string(),
            AntigravityRuntimeError::Setup(error) => error.detail,
        };
        Err(launch.driver_error(detail, Some(cause)))
    }
}

/// What a sign-in of the instance takes from `makeAntigravityDriver`.
pub(crate) fn sign_in_options(
    factory: &RuntimeFactory,
    on_authenticated: OnAuthenticated,
    on_signed_out: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
) -> AntigravityAuthOptions<DisposableRuntime> {
    let launch = &factory.launch;
    AntigravityAuthOptions {
        instance_id: launch.instance_id.clone(),
        make_runtime: {
            let factory = factory.clone();
            Arc::new(move |on_authorization_url| {
                let factory = factory.clone();
                async move { factory.make_auth_runtime(on_authorization_url).await }.boxed()
            })
        },
        on_authenticated,
        on_signed_out,
        forward_callback: None,
        uses_browser: antigravity_auth_uses_browser(launch.auth.auth_method),
        code_login: Some({
            let launch = Arc::clone(launch);
            Arc::new(move |on_authorization_url| {
                code_login(Arc::clone(&launch), on_authorization_url).boxed()
            })
        }),
        clock: AntigravityAuthClock::system(),
    }
}

pub(crate) type OnAuthenticated = Arc<
    dyn Fn(AcpSessionRuntimeStartResult, Arc<DisposableRuntime>) -> BoxFuture<'static, ()>
        + Send
        + Sync,
>;

/// `authFlow`.
fn make_auth(factory: &DriverFactory) -> Auth {
    let on_authenticated: OnAuthenticated = {
        let provider = Arc::clone(&factory.provider);
        Arc::new(
            move |started: AcpSessionRuntimeStartResult, runtime: Arc<DisposableRuntime>| {
                let provider = Arc::clone(&provider);
                async move {
                    // A new sign-in may be another account; drop any in-flight quota read first.
                    provider.on_signed_in().await;
                    let (initialized, setup) =
                        (&started.initialize_result, &started.session_setup_result);
                    provider.on_session_started(initialized, setup, None).await;
                    publish_catalog(&provider, setup, &runtime.runtime).await;
                }
                .boxed()
            },
        )
    };
    let provider = Arc::clone(&factory.provider);
    make_antigravity_auth(sign_in_options(
        &factory.runtimes,
        on_authenticated,
        Arc::new(move || {
            let provider = Arc::clone(&provider);
            async move { provider.on_signed_out().await }.boxed()
        }),
    ))
}

/// The runtimes of threads. Each closes with its own `dispose`.
pub(crate) fn session_runtimes(factory: &RuntimeFactory) -> MakeAntigravityRuntime {
    let factory = factory.clone();
    Arc::new(move |input| {
        let factory = factory.clone();
        async move {
            let owned = OwnedScope::make();
            let scope = owned.scope();
            let request = RuntimeRequest::Session(Box::new(input));
            match factory.make_runtime(&scope, request).await {
                Ok(runtime) => {
                    owned.release();
                    Ok(runtime as AcpRuntimeRef)
                }
                Err(error) => {
                    owned.close().await;
                    Err(match error {
                        // The adapter would drop what kind of error this is, which the turn's
                        // failure message is read from.
                        AntigravityRuntimeError::Setup(error) => AntigravityRuntimeError::Acp(
                            refused_by_setup(&error.operation, &error.detail),
                        ),
                        error => error,
                    })
                }
            }
        }
        .boxed()
    })
}

fn adapter_options(driver: &DriverFactory, auth: &Auth) -> AntigravityAdapterV2Options {
    let factory = &driver.runtimes;
    let launch = &factory.launch;
    let acp = &driver.env.acp;
    let provider = &driver.provider;
    AntigravityAdapterV2Options {
        instance_id: launch.instance_id.clone(),
        self_invocation: acp.self_invocation.clone(),
        make_runtime: session_runtimes(factory),
        with_process: {
            let (launch, auth) = (Arc::clone(launch), auth.clone());
            Arc::new(move |stop, task| {
                let (launch, auth) = (Arc::clone(&launch), auth.clone());
                async move {
                    let (runtime, lease) = match with_process(&launch, &auth, stop, task).await {
                        Ok((Ok(runtime), lease)) => (runtime, lease),
                        Ok((Err(error), _)) => return Ok(Err(error)),
                        Err(refused) => {
                            return Ok(Err(AntigravityRuntimeError::Acp(refused_by_setup(
                                &refused.operation,
                                &refused.detail,
                            ))));
                        }
                    };
                    let scope = AcpScope::make();
                    scope.add_finalizer(async move { drop(lease) }).await;
                    let runtime = DriverRuntime::in_scope(runtime, scope).await;
                    Ok(Ok(Arc::new(runtime) as AcpRuntimeRef))
                }
                .boxed()
            })
        },
        default_model: default_model(&driver.env),
        supports_native_goals: Some({
            let provider = Arc::clone(provider);
            Arc::new(move || ready(supports_native_goals(&provider)).boxed())
        }),
        on_session_started: Some({
            let (provider, auth) = (Arc::clone(provider), auth.clone());
            Arc::new(
                move |started: acp_probe::AcpSessionRuntimeStartResult, cwd: String| {
                    let (provider, auth) = (Arc::clone(&provider), auth.clone());
                    async move {
                        provider
                            .on_session_started(
                                &started.initialize_result,
                                &started.session_setup_result,
                                Some(&cwd),
                            )
                            .await;
                        auth.on_signed_in_elsewhere().await;
                    }
                    .boxed()
                },
            )
        }),
        on_session_event: Some({
            let provider = Arc::clone(provider);
            Arc::new(move |event: Value, cwd: String| {
                match event.get("_tag").and_then(Value::as_str) {
                    Some("ConfigOptionsUpdated") => {
                        provider.on_config_options_updated(values(event.get("configOptions")));
                    }
                    Some("AvailableCommandsUpdated") => {
                        let commands = values(event.get("availableCommands"));
                        provider.on_available_commands(commands, Some(&cwd));
                    }
                    _ => {}
                }
                ready(()).boxed()
            })
        }),
        native_logging: Some(acp.native_logging(DRIVER_KIND)),
        continuation_requests: driver.env.continuation_requests.clone(),
        profile_directory: Some(launch.directories.profile.clone()),
        attachments_dir: acp.adapter.paths.attachments_dir.clone(),
    }
}

fn supports_native_goals(provider: &AntigravityProvider) -> bool {
    let snapshot = json!(provider.get_snapshot());
    values(snapshot.get("slashCommands"))
        .iter()
        .any(|command| command.get("name").and_then(Value::as_str) == Some("goal"))
}

fn session_answers(driver: &DriverFactory, auth: &Auth) -> AntigravitySessions {
    let (driver, auth) = (driver.clone(), auth.clone());
    Arc::new(move |request| {
        let (driver, auth) = (driver.clone(), auth.clone());
        async move { answer_session(&driver, &auth, request).await }.boxed()
    })
}

async fn answer_session(
    driver: &DriverFactory,
    auth: &Auth,
    request: AntigravitySessionRequest,
) -> Value {
    let (launch, provider) = (&driver.runtimes.launch, &driver.provider);
    match request {
        AntigravitySessionRequest::Launch => {
            let host = &driver.env.profile.host;
            return json!({
                "instanceId": launch.instance_id,
                "stateDir": driver.env.acp.adapter.paths.state_dir,
                "authMethod": launch.auth.auth_method,
                "apiKey": launch.auth.api_key,
                "gcpProject": launch.auth.gcp_project,
                "gcpLocation": launch.auth.gcp_location,
                "binaryPath": launch.settings.binary_path,
                "environment": launch.process_environment,
                "executablePath": host.executable_path,
                "isExecutable": host.is_executable,
            });
        }
        AntigravitySessionRequest::ProcessRefusal => {
            let nothing_to_stop: StopProcessFn = Arc::new(|| ready(()).boxed());
            let started = with_process(launch, auth, nothing_to_stop, ready(()).boxed()).await;
            return started.err().map_or(
                Value::Null,
                |refused| json!({ "operation": refused.operation, "detail": refused.detail }),
            );
        }
        AntigravitySessionRequest::DefaultModel => {
            return json!({ "defaultChatModel": default_model(&driver.env)().await });
        }
        AntigravitySessionRequest::SupportsNativeGoals => {
            return json!(supports_native_goals(provider));
        }
        AntigravitySessionRequest::AuthRequired => provider.on_auth_required().await,
        AntigravitySessionRequest::Started { cwd, started } => {
            let (initialized, setup) = (&started.initialize_result, &started.session_setup_result);
            provider
                .on_session_started(initialized, setup, Some(&cwd))
                .await;
            auth.on_signed_in_elsewhere().await;
        }
        AntigravitySessionRequest::ConfigOptions { config_options } => {
            provider.on_config_options_updated(&config_options);
        }
        AntigravitySessionRequest::AvailableCommands { cwd, commands } => {
            provider.on_available_commands(&commands, Some(&cwd));
        }
    }
    Value::Null
}

fn default_model(
    env: &AntigravityDriverEnv,
) -> Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync> {
    let current = Arc::clone(&env.current_model_catalog);
    Arc::new(move || {
        let model = current().and_then(|catalog| catalog.default_chat_model);
        ready(model).boxed()
    })
}

fn text_generation_options(
    driver: &DriverFactory,
    auth: &Auth,
) -> AntigravityTextGenerationOptions {
    let factory = &driver.runtimes;
    let launch = &factory.launch;
    AntigravityTextGenerationOptions {
        profile_directory: launch.directories.profile.clone(),
        default_model: Some(default_model(&driver.env)),
        make_runtime: {
            let factory = factory.clone();
            Arc::new(move |cwd| {
                let factory = factory.clone();
                async move {
                    let owned = OwnedScope::make();
                    let scope = owned.scope();
                    let request = RuntimeRequest::Helper {
                        cwd,
                        on_authorization_url: None,
                    };
                    match factory.make_runtime(&scope, request).await {
                        Ok(runtime) => Ok(Box::new(HelperRuntime {
                            runtime,
                            _scope: owned,
                        })
                            as Box<dyn AntigravityTextRuntime>),
                        Err(error) => {
                            owned.close().await;
                            Err(match error {
                                AntigravityRuntimeError::Acp(error) => {
                                    TextRuntimeError::Acp(error_surface(&error))
                                }
                                AntigravityRuntimeError::Setup(error) => {
                                    TextRuntimeError::Setup(error)
                                }
                            })
                        }
                    }
                }
                .boxed()
            })
        },
        with_process: {
            let (launch, auth) = (Arc::clone(launch), auth.clone());
            Arc::new(move |stop, task| {
                let (launch, auth) = (Arc::clone(&launch), auth.clone());
                async move {
                    let (answer, _lease) = with_process(&launch, &auth, stop, task).await?;
                    Ok(answer)
                }
                .boxed()
            })
        },
        read_rows: read_metadata_rows(),
        sleep: Arc::clone(&driver.env.snapshot.commands.sleep),
    }
}

pub struct AntigravityDriverInstance {
    pub instance: ProviderInstance,
    pub provider: Arc<AntigravityProvider>,
    pub auth: AntigravityAuth<DisposableRuntime>,
    pub sessions: AntigravitySessions,
}

/// `AntigravityDriver.create`. The sign-in flow ends with `scope`.
pub async fn create_antigravity_provider_instance(
    input: ProviderDriverCreateInput<AntigravityDriverSettings>,
    env: AntigravityDriverEnv,
    scope: &Scope,
) -> Result<AntigravityDriverInstance, ProviderDriverError> {
    let settings = AntigravityDriverSettings {
        enabled: input.enabled,
        ..input.config
    };
    let process_environment: HashMap<String, String> =
        env.acp.merge_environment(&input.environment);
    let auth_config = settings.auth();
    let launch = Arc::new(AntigravityLaunch {
        instance_id: input.instance_id.clone(),
        auth_config_issue: antigravity_auth_config_issue(&auth_config),
        user_home: resolve_antigravity_user_home(
            &env.acp.platform,
            &process_environment,
            &env.acp.home,
        ),
        directories: resolve_antigravity_instance_directories(
            &env.acp.adapter.paths.state_dir,
            &input.instance_id,
        ),
        auth: auth_config,
        settings,
        process_environment,
        services: AntigravityLaunchServices {
            installation: Arc::clone(&env.installation),
            profile: env.profile.clone(),
            session_runtime: Arc::clone(&env.acp.session_runtime),
        },
    });
    let env = Arc::new(env);
    let profile_directory = Path::new(&launch.directories.profile);
    // Only a session reports whether agy offers Auto, so keep the last answer across restarts.
    let runtime_modes_path = profile_directory.join("t3-runtime-modes.json");
    let legacy_temp = profile_directory.join("antigravity-acp").join("tmp");
    for directory in [
        launch.directories.runtime_temp.clone(),
        legacy_temp.to_string_lossy().into_owned(),
    ] {
        // Moving a leftover aside uses blocking calls, and it must be done before a runtime
        // unpacks there.
        let retired = tokio::task::spawn_blocking(move || {
            retire_antigravity_runtime_temp_dirs(&directory).now_or_never()
        });
        if let Ok(Some(remove_retired)) = retired.await {
            let removing = tokio::spawn(remove_retired);
            scope
                .add_finalizer(move || async move {
                    removing.abort();
                    let _ = removing.await;
                })
                .await;
        }
    }

    let continuation_identity =
        default_provider_continuation_identity(DRIVER_KIND, &input.instance_id);
    let status_error = |cause: String| {
        launch.driver_error(
            "Could not prepare the Antigravity provider status.",
            Some(cause),
        )
    };
    let stamp = stamp_identity(
        &env,
        WithInstanceIdentityInput {
            instance_id: input.instance_id.clone(),
            driver_kind: DRIVER_KIND.to_owned(),
            display_name: input.display_name.clone(),
            accent_color: input.accent_color.clone(),
            continuation_group_key: continuation_identity.continuation_key.clone(),
        },
        input.enabled,
    )
    .map_err(|error| status_error(error.to_string()))?;
    let services = &env.snapshot;
    let provider = make_antigravity_provider(
        launch.provider_options(&env, stamp, runtime_modes_path),
        ManagedProviderHost {
            get_settings: Arc::clone(&services.get_settings),
            subscribe_settings: Arc::clone(&services.subscribe_settings),
            should_run_background_work: Arc::clone(&services.should_run_background_work),
            await_server_ready: services.await_server_ready.as_ref().map(|wait| wait()),
            log_error: Arc::clone(&services.log_error),
        },
    )
    .await
    .map_err(|error| status_error(json!(error).to_string()))?;
    let provider = Arc::new(provider);
    let factory = DriverFactory {
        runtimes: RuntimeFactory {
            launch: Arc::clone(&launch),
            on_auth_required: {
                let provider = Arc::clone(&provider);
                Arc::new(move || {
                    let provider = Arc::clone(&provider);
                    async move { provider.on_auth_required().await }.boxed()
                })
            },
        },
        provider: Arc::clone(&provider),
        env: Arc::clone(&env),
    };
    let auth = make_auth(&factory);
    scope
        .add_finalizer({
            let auth = auth.clone();
            move || async move { auth.close().await }
        })
        .await;

    let sessions = session_answers(&factory, &auth);
    let orchestration_adapter =
        make_antigravity_adapter_v2(adapter_options(&factory, &auth), env.acp.adapter.clone())
            .await;
    let text_generation = make_antigravity_text_generation(
        text_generation_options(&factory, &auth),
        Arc::clone(&env.branch_names),
    );
    let refresh = Arc::new(Refresh {
        factory: factory.clone(),
        auth: auth.clone(),
    });
    let snapshot_for_cwd = move |cwd: &str| {
        let factory = factory.clone();
        let cwd = cwd.to_owned();
        async move {
            let (launch, provider) = (&factory.runtimes.launch, &factory.provider);
            if !launch.settings.enabled {
                return Ok(json!(provider.get_snapshot()));
            }
            let failed = |cause: String| {
                let detail = "Could not read Antigravity workspace skills.";
                launch.driver_error(detail, Some(cause))
            };
            let user_home = launch.user_home.clone();
            let profile_directory = launch.directories.profile.clone();
            let folder = cwd.clone();
            let skills = tokio::task::spawn_blocking(move || {
                discover_antigravity_skills(&folder, &user_home, &profile_directory)
                    .map_err(|error| format!("{error:?}"))
            })
            .await
            .map_err(|error| failed(error.to_string()))?
            .map_err(failed)?;
            Ok(json!(provider.snapshot_for_cwd(&cwd, Some(&skills))))
        }
        .boxed()
    };
    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: DRIVER_KIND.to_owned(),
        continuation_identity,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: json!(provider.get_snapshot()),
        snapshot_for_cwd: Some(Box::new(snapshot_for_cwd)),
        workspace_rescans: None,
        refresh_models: Some(Box::new(move || {
            Arc::clone(&refresh).refresh_models().boxed()
        })),
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter: Arc::new(orchestration_adapter),
        text_generation: Arc::new(text_generation),
        auth: Some(Box::new(auth.clone())),
        acp_session_management: None,
    };
    Ok(AntigravityDriverInstance {
        instance,
        provider,
        auth,
        sessions,
    })
}

/// `AntigravityDriver`.
pub fn antigravity_driver(env: AntigravityDriverEnv) -> ProviderDriver<AntigravityDriverSettings> {
    ProviderDriver::new(
        DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: "Antigravity".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(AntigravityDriverSettings::default()),
        Box::new(AntigravityDriverSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move {
                let scope = env.scope.clone();
                let made = create_antigravity_provider_instance(input, env, &scope).await?;
                Ok(made.instance)
            }
            .boxed()
        }),
        Some(Box::new(ANTIGRAVITY_USAGE_READER)),
    )
}
