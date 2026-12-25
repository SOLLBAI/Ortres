#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/OpenCodeRuntime.ts` lines 307–757 (part 2 of 3):
//! variant resolution, the model/question/attachment mappers, and the `OpenCodeRuntime` service up
//! to a ready server. Part 3 (`squashed.rs`) holds the retry, connect and inventory methods.
//!
//! The host pieces Effect provides (process spawner, `resolveSpawnCommand`, the
//! `@opencode-ai/sdk/v2` client factory, random bytes) are explicit dependencies;
//! `squashed::layer_live` fills them in for this host.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::js_text::js_trim;
use ortres_shared::net::NetService;
pub use ortres_shared::shell::ResolvedSpawnCommand;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio::task::{AbortHandle, JoinHandle};

use super::{
    DEFAULT_OPENCODE_SERVER_TIMEOUT_MS, FilePartInput, OPENCODE_SERVER_EXIT_DRAIN_TIMEOUT,
    OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS, OPENCODE_SERVER_TERMINATE_GRACE,
    OpenCodeFileAttachment, OpenCodeQuestion, OpenCodeRuntimeError, ParsedOpenCodeModelSlug,
    open_code_runtime_error_detail, parse_server_url_from_output,
};
use crate::claude_process::{ProcessSignal, signal_process_group};
use crate::node_child_process::{
    ChildCommand, ChildScope, chunks, spawn_child, spawn_error_message,
};
use crate::provider_core::server_collect_stream_text::decode_utf8;
use crate::provider_failure::encode_uri_component;
use crate::provider_opencode::server_open_code_runtime_environment::{
    ProcessEnv, command_failure_error, command_not_found_error, is_windows_command_not_found,
    plan_server_start, resolve_provider_probe_timeout_ms, sdk_client_headers,
};
use crate::provider_opencode::server_open_code_runtime_execution::{
    port_failure_error, spawn_failure_error, startup_exit_error, startup_timeout_error,
};
use crate::provider_opencode::server_open_code_runtime_inventory::{
    OpenCodeCommandResult, OpenCodeVariantCache, SdkCallFn, read_open_code_catalog_model,
    verify_open_code_server_version,
};
use crate::provider_opencode::server_open_code_server_ledger::{
    OpenCodeServerLedger, TrackHandle, TrackedServer,
};
use crate::provider_options::{
    DEFAULT_VARIANT_CHOICE_ID, ModelSelection, get_model_selection_string_option_value,
};

/// `resolveOpenCodeVariant`. Dropping the future is the `abortSignal`.
pub async fn resolve_open_code_variant(
    client: &SdkCallFn,
    model: Option<&ParsedOpenCodeModelSlug>,
    variant: Option<&str>,
    cache: Option<&mut OpenCodeVariantCache>,
) -> Option<String> {
    let (Some(selected), Some(model)) = (variant.filter(|value| !value.is_empty()), model) else {
        return variant.map(str::to_owned);
    };
    // Only a confirmed catalog mismatch can invalidate a persisted selection.
    let entry =
        read_open_code_catalog_model(client, cache, &model.provider_id, &model.model_id).await;
    match entry {
        Some(entry) if !entry.variants.contains(selected) => None,
        _ => Some(selected.to_owned()),
    }
}

/// `openCodeVariant`; the TS default for `optionId` is `"variant"`.
pub fn open_code_variant(selection: &ModelSelection, option_id: Option<&str>) -> Option<String> {
    get_model_selection_string_option_value(Some(selection), option_id.unwrap_or("variant"))
        .filter(|variant| variant != DEFAULT_VARIANT_CHOICE_ID)
}

/// `openCodeQuestionId`.
pub fn open_code_question_id(index: usize, question: &OpenCodeQuestion) -> String {
    super::open_code_question_id(i64::try_from(index).unwrap_or(i64::MAX), &question.header)
}

/// `toOpenCodeFileParts`.
pub fn to_open_code_file_parts(
    attachments: Option<&[OpenCodeFileAttachment]>,
    resolve_attachment_path: &dyn Fn(&OpenCodeFileAttachment) -> Option<String>,
) -> Vec<FilePartInput> {
    super::to_open_code_file_parts(
        attachments,
        &|attachment| resolve_attachment_path(attachment).filter(|path| !path.is_empty()),
        &|path| {
            std::path::absolute(path)
                .ok()
                .and_then(|absolute| reqwest::Url::from_file_path(absolute).ok())
                .map_or_else(|| format!("file://{path}"), String::from)
        },
    )
}

/// `toOpenCodeQuestionAnswers`.
pub fn to_open_code_question_answers(
    questions: &[OpenCodeQuestion],
    answers: &Map<String, Value>,
) -> Vec<Vec<String>> {
    let answer = |key: &str| answers.get(key).filter(|value| !value.is_null());
    questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let raw = answer(&open_code_question_id(index, question))
                .or_else(|| answer(&question.header))
                .or_else(|| answer(&question.question));
            match raw {
                Some(Value::Array(values)) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                Some(Value::String(text)) if !js_trim(text).is_empty() => vec![text.clone()],
                _ => Vec::new(),
            }
        })
        .collect()
}

/// `ensureRuntimeError`; `Err` is a cause that is not an `OpenCodeRuntimeError` yet.
fn ensure_runtime_error(
    cause: Result<OpenCodeRuntimeError, String>,
    wrap: impl FnOnce(&str) -> OpenCodeRuntimeError,
) -> OpenCodeRuntimeError {
    cause.unwrap_or_else(|message| {
        let mut error = wrap(&error_detail(&message));
        error.cause = Some(message);
        error
    })
}

/// `openCodeRuntimeErrorDetail` for an `Error` known by its message.
pub(in crate::provider_opencode) fn error_detail(message: &str) -> String {
    open_code_runtime_error_detail(&json!({ "message": message }))
}

/// The `ChildProcess.make` options this service sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildProcessCommand {
    pub command: String,
    pub args: Vec<String>,
    pub detached: bool,
    pub shell: bool,
    pub cwd: Option<String>,
    pub env: Option<ProcessEnv>,
    pub extend_env: bool,
}

/// `ChildProcessSpawner`.
pub trait ChildProcessSpawner: Send + Sync {
    fn spawn(
        &self,
        command: ChildProcessCommand,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>>;
}

/// `ChildProcessHandle`. `stdout` and `stderr` are each read once.
pub trait ChildProcessHandle: Send + Sync {
    fn pid(&self) -> i64;
    fn stdout(&self) -> BoxStream<'static, Vec<u8>>;
    fn stderr(&self) -> BoxStream<'static, Vec<u8>>;
    fn exit_code(&self) -> BoxFuture<'static, Result<i64, String>>;
    fn is_running(&self) -> BoxFuture<'static, Result<bool, String>>;
    /// Signals the child's group and waits for it, force-killing after `force_kill_after`.
    fn kill(
        &self,
        kill_signal: ProcessSignal,
        force_kill_after: Option<Duration>,
    ) -> BoxFuture<'static, Result<(), String>>;
}

/// `resolveSpawnCommand(command, args, { env, bypassNpmShim: true })`.
pub type ResolveSpawnCommandFn = Arc<
    dyn Fn(String, Vec<String>, Option<ProcessEnv>) -> BoxFuture<'static, ResolvedSpawnCommand>
        + Send
        + Sync,
>;

/// This host's `resolveSpawnCommand`.
pub fn host_resolve_spawn_command() -> ResolveSpawnCommandFn {
    Arc::new(|command, args, environment| {
        let resolved = resolve_spawn_command(
            &command,
            &args,
            &SpawnCommandOptions {
                env: environment.map(|environment| defined_variables(environment).collect()),
                extend_env: None,
                bypass_npm_shim: Some(true),
            },
        );
        Box::pin(async move { resolved })
    })
}

fn defined_variables(environment: ProcessEnv) -> impl Iterator<Item = (String, String)> {
    environment
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
}

/// The host's `ChildProcessSpawner`. Every child leads its own group, `detached` or not.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostChildProcessSpawner;

impl ChildProcessSpawner for HostChildProcessSpawner {
    fn spawn(
        &self,
        command: ChildProcessCommand,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>> {
        Box::pin(async move {
            let input = ChildCommand {
                command: command.command,
                args: command.args,
                shell: command.shell,
                cwd: command.cwd,
                env: command
                    .env
                    .map(|environment| defined_variables(environment).collect()),
                extend_env: command.extend_env,
                force_kill_after: None,
            };
            let child =
                spawn_child(&input).map_err(|error| spawn_error_message(&input.command, &error))?;
            Ok(Arc::new(HostChild {
                stdout: Mutex::new(Some(chunks(child.stdout))),
                stderr: Mutex::new(Some(chunks(child.stderr))),
                scope: Arc::new(child.scope),
            }) as Arc<dyn ChildProcessHandle>)
        })
    }
}

type Output = Mutex<Option<BoxStream<'static, Vec<u8>>>>;

struct HostChild {
    stdout: Output,
    stderr: Output,
    scope: Arc<ChildScope>,
}

fn take_output(output: &Output) -> BoxStream<'static, Vec<u8>> {
    lock(output)
        .take()
        .unwrap_or_else(|| futures::stream::empty().boxed())
}

impl ChildProcessHandle for HostChild {
    fn pid(&self) -> i64 {
        self.scope.pid().map_or(0, i64::from)
    }

    fn stdout(&self) -> BoxStream<'static, Vec<u8>> {
        take_output(&self.stdout)
    }

    fn stderr(&self) -> BoxStream<'static, Vec<u8>> {
        take_output(&self.stderr)
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i64, String>> {
        let exit = self.scope.exit_code();
        Box::pin(async move { exit.await.map(i64::from) })
    }

    fn is_running(&self) -> BoxFuture<'static, Result<bool, String>> {
        let running = self.scope.is_running();
        Box::pin(async move { Ok(running) })
    }

    fn kill(
        &self,
        kill_signal: ProcessSignal,
        force_kill_after: Option<Duration>,
    ) -> BoxFuture<'static, Result<(), String>> {
        let scope = Arc::clone(&self.scope);
        Box::pin(async move {
            match kill_signal {
                ProcessSignal::Kill => scope.force_kill().await,
                ProcessSignal::Term => scope.kill(force_kill_after).await,
            }
            Ok(())
        })
    }
}

/// The `createOpencodeClient` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpencodeClientConfig {
    pub base_url: String,
    pub directory: String,
    pub headers: Vec<(String, String)>,
    pub throw_on_error: bool,
}

/// `createOpencodeClient`. The client's calls resolve to the SDK's `{ data }` envelope.
pub type CreateOpencodeClientFn = Arc<dyn Fn(OpencodeClientConfig) -> SdkCallFn + Send + Sync>;

/// `SecureRandom.randomBytes`.
pub type RandomBytesFn = Arc<dyn Fn(usize) -> Vec<u8> + Send + Sync>;

/// `input.verify` of `startOpenCodeServerProcess`.
pub type VerifyFn =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<String, OpenCodeRuntimeError>> + Send + Sync>;

/// The input of `startOpenCodeServerProcess`.
#[derive(Clone, Default)]
pub struct StartOpenCodeServerProcessInput {
    pub binary_path: String,
    pub directory: String,
    pub server_password: Option<String>,
    pub environment: Option<ProcessEnv>,
    pub port: Option<u16>,
    pub hostname: Option<String>,
    pub timeout_ms: Option<u64>,
    pub verify: Option<VerifyFn>,
}

/// The input of `runOpenCodeCommand`.
#[derive(Debug, Clone, Default)]
pub struct RunOpenCodeCommandInput {
    pub binary_path: String,
    pub args: Vec<String>,
    pub environment: Option<ProcessEnv>,
    pub cwd: Option<String>,
}

/// The input of `createOpenCodeSdkClient`.
#[derive(Debug, Clone, Default)]
pub struct CreateOpenCodeSdkClientInput {
    pub base_url: String,
    pub directory: String,
    pub server_password: Option<String>,
}

/// The scope one server start owns. Closing it stops the group, then forgets the ledger entry.
/// Dropping it unclosed does the same in the background.
struct ServerScope {
    child: Arc<dyn ChildProcessHandle>,
    ledger_entry: Option<TrackHandle>,
    fibers: Vec<AbortHandle>,
    closed: bool,
}

impl ServerScope {
    fn finalize(&mut self) -> Option<BoxFuture<'static, ()>> {
        if std::mem::replace(&mut self.closed, true) {
            return None;
        }
        for fiber in self.fibers.drain(..) {
            fiber.abort();
        }
        let child = Arc::clone(&self.child);
        let ledger_entry = self.ledger_entry.take();
        Some(Box::pin(async move {
            // Force-kills only what outlives the grace, so a group that exits promptly does not
            // hold up the close.
            let _ = child
                .kill(ProcessSignal::Term, Some(OPENCODE_SERVER_TERMINATE_GRACE))
                .await;
            if let Some(entry) = ledger_entry {
                entry.forget().await;
            }
        }))
    }
}

impl Drop for ServerScope {
    fn drop(&mut self) {
        if let Some(finalizers) = self.finalize() {
            spawn_detached(finalizers);
        }
    }
}

fn spawn_detached(task: BoxFuture<'static, ()>) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(task);
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `OpenCodeServerProcess` with its live `isRunning` and `exitCode`; it owns the server's scope.
pub struct OpenCodeServerProcess {
    pub url: String,
    pub server_password: Option<String>,
    pub version: String,
    scope: Mutex<ServerScope>,
}

impl OpenCodeServerProcess {
    pub async fn is_running(&self) -> bool {
        let running = lock(&self.scope).child.is_running();
        running.await.unwrap_or(false)
    }

    pub async fn exit_code(&self) -> i64 {
        let exit_code = lock(&self.scope).child.exit_code();
        exit_code.await.unwrap_or(0)
    }

    /// Closes the scope the server was started in.
    pub async fn close(&self) {
        let finalizers = lock(&self.scope).finalize();
        if let Some(finalizers) = finalizers {
            finalizers.await;
        }
    }
}

/// `OpenCodeRuntime`, with what `makeOpenCodeRuntime` reads from its context.
#[derive(Clone)]
pub struct OpenCodeRuntime {
    pub spawner: Arc<dyn ChildProcessSpawner>,
    pub net_service: NetService,
    pub host_platform: String,
    pub server_ledger: OpenCodeServerLedger,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub random_bytes: RandomBytesFn,
    pub resolve_command: ResolveSpawnCommandFn,
    pub create_opencode_client: CreateOpencodeClientFn,
    /// `process.env`.
    pub inherited_environment: ProcessEnv,
}

/// Stops a one-shot command's group when its scope closes, also when the run is dropped.
struct CommandGroup {
    child: Arc<dyn ChildProcessHandle>,
    windows: bool,
    terminated: AtomicBool,
}

impl CommandGroup {
    fn terminate(&self) -> Option<BoxFuture<'static, ()>> {
        if self.terminated.swap(true, Ordering::SeqCst) {
            return None;
        }
        let child = Arc::clone(&self.child);
        let windows = self.windows;
        Some(Box::pin(async move {
            if windows {
                let _ = child.kill(ProcessSignal::Kill, None).await;
            } else {
                let _ = signal_process_group(child.pid(), ProcessSignal::Kill).await;
            }
        }))
    }
}

impl Drop for CommandGroup {
    fn drop(&mut self) {
        if let Some(termination) = self.terminate() {
            spawn_detached(termination);
        }
    }
}

async fn collect_stream_as_string(mut stream: BoxStream<'static, Vec<u8>>) -> String {
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk);
    }
    decode_utf8(&bytes).text
}

/// `Stream.decodeText()`: UTF-8 split across chunks stays whole.
#[derive(Default)]
struct TextDecoder {
    pending: Vec<u8>,
}

impl TextDecoder {
    fn push(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut text = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(valid) => {
                    text.push_str(valid);
                    self.pending.clear();
                    return text;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    text.push_str(&String::from_utf8_lossy(&self.pending[..valid]));
                    match error.error_len() {
                        None => {
                            self.pending.drain(..valid);
                            return text;
                        }
                        Some(invalid) => {
                            text.push('\u{fffd}');
                            self.pending.drain(..valid + invalid);
                        }
                    }
                }
            }
        }
    }
}

/// `text.slice(-max)` in UTF-16 units; a surrogate pair cut in half is dropped.
fn slice_tail(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut units = 0;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        units += character.len_utf16();
        if units > max {
            break;
        }
        start = index;
    }
    text[start..].to_owned()
}

/// Startup output; `None` once the server is ready, when later output is discarded.
type OutputRef = Arc<Mutex<Option<String>>>;
type ReadyDeferred = Arc<Mutex<Option<oneshot::Sender<Result<String, OpenCodeRuntimeError>>>>>;

fn settle(ready: &ReadyDeferred, result: Result<String, OpenCodeRuntimeError>) {
    if let Some(sender) = lock(ready).take() {
        let _ = sender.send(result);
    }
}

fn read_output(
    mut stream: BoxStream<'static, Vec<u8>>,
    output: OutputRef,
    on_output: impl Fn(&str) + Send + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut decoder = TextDecoder::default();
        while let Some(chunk) = stream.next().await {
            let text = decoder.push(&chunk);
            let mut output = lock(&output);
            if let Some(previous) = output.take() {
                let next = previous + &text;
                on_output(&next);
                *output = Some(slice_tail(next, OPENCODE_SERVER_STARTUP_MAX_OUTPUT_CHARS));
            }
        }
    })
}

/// `Base64Url.encode`: URL-safe alphabet, no padding.
fn base64_url_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut group = [0u8; 4];
        group[1..=chunk.len()].copy_from_slice(chunk);
        let triple = u32::from_be_bytes(group);
        for position in 0..=chunk.len() {
            encoded.push(char::from(
                ALPHABET[(triple >> (18 - 6 * position)) as usize & 63],
            ));
        }
    }
    encoded
}

/// `openCodeRequestHeaders`: what every request to a 1.x server carries.
pub(crate) fn open_code_request_headers(
    directory: &str,
    server_password: Option<&str>,
) -> Vec<(String, String)> {
    // Kilo renamed the header the SDK sends; without it a session opens in the server's cwd.
    let mut headers = vec![(
        "x-kilo-directory".to_owned(),
        encode_uri_component(directory),
    )];
    headers.extend(sdk_client_headers(
        server_password.filter(|password| !password.is_empty()),
    ));
    headers
}

/// What `createOpenCodeSdkClient` passes to `createOpencodeClient`.
pub fn open_code_sdk_client_config(input: &CreateOpenCodeSdkClientInput) -> OpencodeClientConfig {
    OpencodeClientConfig {
        base_url: input.base_url.clone(),
        directory: input.directory.clone(),
        headers: open_code_request_headers(&input.directory, input.server_password.as_deref()),
        throw_on_error: true,
    }
}

impl OpenCodeRuntime {
    /// `runOpenCodeCommand`.
    pub async fn run_open_code_command(
        &self,
        input: &RunOpenCodeCommandInput,
    ) -> Result<OpenCodeCommandResult, OpenCodeRuntimeError> {
        self.run_command_scoped(input).await.map_err(|cause| {
            ensure_runtime_error(cause, |detail| {
                command_failure_error(&input.binary_path, &input.args, detail)
            })
        })
    }

    async fn run_command_scoped(
        &self,
        input: &RunOpenCodeCommandInput,
    ) -> Result<OpenCodeCommandResult, Result<OpenCodeRuntimeError, String>> {
        let windows = self.host_platform == "win32";
        let spawn_command = (self.resolve_command)(
            input.binary_path.clone(),
            input.args.clone(),
            input.environment.clone(),
        )
        .await;
        let child = self
            .spawner
            .spawn(ChildProcessCommand {
                command: spawn_command.command,
                args: spawn_command.args,
                detached: !windows,
                shell: spawn_command.shell,
                cwd: input.cwd.clone().filter(|cwd| !cwd.is_empty()),
                env: input.environment.clone(),
                extend_env: input.environment.is_none(),
            })
            .await
            .map_err(Err)?;
        let group = CommandGroup {
            child: Arc::clone(&child),
            windows,
            terminated: AtomicBool::new(false),
        };
        let output = tokio::try_join!(
            async { Ok(collect_stream_as_string(child.stdout()).await) },
            async { Ok(collect_stream_as_string(child.stderr()).await) },
            child.exit_code(),
        );
        if let Some(termination) = group.terminate() {
            termination.await;
        }
        let (stdout, stderr, code) = output.map_err(Err)?;
        if is_windows_command_not_found(&self.host_platform, code, &stderr) {
            return Err(Ok(command_not_found_error(&input.binary_path)));
        }
        Ok(OpenCodeCommandResult {
            stdout,
            stderr,
            code,
        })
    }

    /// `createOpenCodeSdkClient`.
    pub fn create_open_code_sdk_client(&self, input: &CreateOpenCodeSdkClientInput) -> SdkCallFn {
        (self.create_opencode_client)(open_code_sdk_client_config(input))
    }

    /// `verifyOpenCodeServerVersion(client, environment)`: the ported check takes `data` itself.
    pub(super) async fn verify_server_version(
        &self,
        client: SdkCallFn,
        environment: Option<&ProcessEnv>,
    ) -> Result<String, OpenCodeRuntimeError> {
        let health: SdkCallFn = Arc::new(move |operation, argument| {
            let response = client(operation, argument);
            Box::pin(async move { Ok(response.await?.get("data").cloned().unwrap_or(Value::Null)) })
        });
        let environment = environment.unwrap_or(&self.inherited_environment);
        verify_open_code_server_version(&health, Some(environment)).await
    }

    /// `startServerAttempt`: one start, failed for good or ready and verified.
    pub(super) async fn start_server_attempt(
        &self,
        input: &StartOpenCodeServerProcessInput,
    ) -> Result<OpenCodeServerProcess, OpenCodeRuntimeError> {
        let port = match input.port {
            Some(port) => port,
            None => self
                .net_service
                .find_available_port(0, None)
                .await
                .map_err(|cause| {
                    let mut error = port_failure_error(&error_detail(&cause.message));
                    error.cause = Some(cause.message);
                    error
                })?,
        };
        let environment = input.environment.as_ref();
        let timeout_ms = input.timeout_ms.unwrap_or_else(|| {
            resolve_provider_probe_timeout_ms(
                "opencode",
                DEFAULT_OPENCODE_SERVER_TIMEOUT_MS,
                Some(environment.unwrap_or(&self.inherited_environment)),
            )
        });
        // A configured password wins inside the plan; the generated one stays in memory.
        let plan = plan_server_start(
            &self.host_platform,
            input.hostname.as_deref(),
            Some(i64::from(port)),
            i64::from(port),
            Some(timeout_ms),
            environment,
            &self.inherited_environment,
            input.server_password.as_deref(),
            &base64_url_encode(&(self.random_bytes)(32)),
        );
        let launch = self
            .agent_scope
            .wrap(
                input.binary_path.clone(),
                plan.args.clone(),
                "opencode".to_owned(),
                None,
                environment.map(|environment| {
                    environment
                        .iter()
                        .filter_map(|(key, value)| Some((key.clone(), value.clone()?)))
                        .collect::<HashMap<_, _>>()
                }),
                None,
                Some(true),
            )
            .await;
        let spawn_command =
            (self.resolve_command)(launch.command, launch.args, input.environment.clone()).await;
        let child = self
            .spawner
            .spawn(ChildProcessCommand {
                command: spawn_command.command,
                args: spawn_command.args,
                detached: plan.detached,
                shell: spawn_command.shell,
                cwd: None,
                env: Some(plan.env),
                extend_env: plan.extend_env,
            })
            .await
            .map_err(|message| {
                let mut error = spawn_failure_error(&error_detail(&message));
                error.cause = Some(message);
                error
            })?;

        // Built before the ledger records the server, so a start dropped while it writes still
        // stops the group.
        let mut scope = ServerScope {
            child: Arc::clone(&child),
            ledger_entry: None,
            fibers: Vec::new(),
            closed: false,
        };
        let tracked = TrackedServer {
            pid: child.pid(),
            port: i64::from(port),
            args: plan.args,
        };
        scope.ledger_entry = Some(self.server_ledger.track(&tracked).await);
        let started = match await_server_ready(&child, &mut scope, timeout_ms).await {
            Ok(url) => {
                let version = match &input.verify {
                    Some(verify) => verify(url.clone()).await,
                    None => {
                        let client =
                            self.create_open_code_sdk_client(&CreateOpenCodeSdkClientInput {
                                base_url: url.clone(),
                                directory: input.directory.clone(),
                                server_password: Some(plan.server_password.clone()),
                            });
                        self.verify_server_version(client, environment).await
                    }
                };
                version.map(|version| (url, version))
            }
            Err(error) => Err(error),
        };
        match started {
            Ok((url, version)) => Ok(OpenCodeServerProcess {
                url,
                server_password: Some(plan.server_password),
                version,
                scope: Mutex::new(scope),
            }),
            Err(error) => {
                if let Some(finalizers) = scope.finalize() {
                    finalizers.await;
                }
                Err(error)
            }
        }
    }
}

/// The readiness half of `startServerAttempt`: the URL the server prints, its early exit, or the
/// timeout.
async fn await_server_ready(
    child: &Arc<dyn ChildProcessHandle>,
    scope: &mut ServerScope,
    timeout_ms: u64,
) -> Result<String, OpenCodeRuntimeError> {
    let stdout_ref: OutputRef = Arc::new(Mutex::new(Some(String::new())));
    let stderr_ref: OutputRef = Arc::new(Mutex::new(Some(String::new())));
    let (sender, receiver) = oneshot::channel();
    // Held here as well, so a child that never settles it times out.
    let ready: ReadyDeferred = Arc::new(Mutex::new(Some(sender)));

    let stdout_ready = Arc::clone(&ready);
    let mut stdout_fiber = read_output(child.stdout(), Arc::clone(&stdout_ref), move |stdout| {
        if let Some(url) = parse_server_url_from_output(stdout) {
            settle(&stdout_ready, Ok(url));
        }
    });
    let mut stderr_fiber = read_output(child.stderr(), Arc::clone(&stderr_ref), |_| {});
    let readers = [stdout_fiber.abort_handle(), stderr_fiber.abort_handle()];
    scope.fibers.extend(readers.iter().cloned());

    let exit_code = child.exit_code();
    let exit_ready = Arc::clone(&ready);
    let exit_refs = (Arc::clone(&stdout_ref), Arc::clone(&stderr_ref));
    let exit_fiber = tokio::spawn(async move {
        let Ok(exit_code) = exit_code.await else {
            return;
        };
        // Allow trailing diagnostics to drain, but descendants can keep pipes open.
        let drained = tokio::time::timeout(OPENCODE_SERVER_EXIT_DRAIN_TIMEOUT, async {
            let _ = tokio::join!(&mut stdout_fiber, &mut stderr_fiber);
        })
        .await;
        if drained.is_err() {
            readers.iter().for_each(AbortHandle::abort);
        }
        let stdout = lock(&exit_refs.0).clone().unwrap_or_default();
        let stderr = lock(&exit_refs.1).clone().unwrap_or_default();
        settle(
            &exit_ready,
            Err(startup_exit_error(exit_code, &stdout, &stderr)),
        );
    });
    scope.fibers.push(exit_fiber.abort_handle());

    // On failure the caller closes the scope, which stops all three fibers.
    let settled = tokio::time::timeout(Duration::from_millis(timeout_ms), receiver).await;
    drop(ready);
    let url = match settled {
        Ok(Ok(result)) => result?,
        _ => return Err(startup_timeout_error(timeout_ms)),
    };
    // Keep draining both pipes until the scope closes: OpenCode blocks when its output buffers
    // fill. Later output is discarded.
    *lock(&stdout_ref) = None;
    *lock(&stderr_ref) = None;
    Ok(url)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(in crate::provider_opencode) mod tests {
    use std::sync::atomic::AtomicUsize;

    use futures::FutureExt;
    use ortres_shared::agent_scope::AgentScope;
    use pretty_assertions::assert_eq;
    use tokio::sync::watch;

    use super::*;
    use crate::provider_opencode::server_open_code_server_ledger::layer_test;
    use crate::provider_options::{OptionValue, ProviderOptionSelection};

    /// What a fake child prints, and the code it exits with; `None` runs until it is killed.
    #[derive(Clone, Default)]
    pub struct Script {
        pub stdout: Vec<Vec<u8>>,
        pub stderr: Vec<Vec<u8>>,
        pub exit: Option<i64>,
        pub spawn_error: Option<String>,
    }

    type Kills = Arc<Mutex<Vec<(ProcessSignal, Option<Duration>)>>>;

    struct FakeChild {
        script: Script,
        exit: watch::Sender<Option<i64>>,
        kills: Kills,
    }

    impl ChildProcessHandle for FakeChild {
        /// `0` so a real group is never signalled.
        fn pid(&self) -> i64 {
            0
        }
        fn stdout(&self) -> BoxStream<'static, Vec<u8>> {
            let printed = futures::stream::iter(self.script.stdout.clone());
            if self.script.exit.is_some() {
                printed.boxed()
            } else {
                printed.chain(futures::stream::pending()).boxed()
            }
        }
        fn stderr(&self) -> BoxStream<'static, Vec<u8>> {
            futures::stream::iter(self.script.stderr.clone()).boxed()
        }
        fn exit_code(&self) -> BoxFuture<'static, Result<i64, String>> {
            let mut exit = self.exit.subscribe();
            async move {
                let code = *exit
                    .wait_for(Option::is_some)
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(code.unwrap_or_default())
            }
            .boxed()
        }
        fn is_running(&self) -> BoxFuture<'static, Result<bool, String>> {
            let running = self.exit.borrow().is_none();
            async move { Ok(running) }.boxed()
        }
        fn kill(
            &self,
            kill_signal: ProcessSignal,
            force_kill_after: Option<Duration>,
        ) -> BoxFuture<'static, Result<(), String>> {
            lock(&self.kills).push((kill_signal, force_kill_after));
            self.exit.send_replace(Some(143));
            async { Ok(()) }.boxed()
        }
    }

    /// Plays one script per spawn; the last one repeats.
    #[derive(Default)]
    pub struct FakeSpawner {
        scripts: Vec<Script>,
        pub spawned: Mutex<Vec<ChildProcessCommand>>,
        pub kills: Kills,
    }

    impl ChildProcessSpawner for FakeSpawner {
        fn spawn(
            &self,
            command: ChildProcessCommand,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>> {
            let mut spawned = lock(&self.spawned);
            let script = self.scripts[spawned.len().min(self.scripts.len() - 1)].clone();
            spawned.push(command);
            let result: Result<Arc<dyn ChildProcessHandle>, String> =
                match script.spawn_error.clone() {
                    Some(message) => Err(message),
                    None => Ok(Arc::new(FakeChild {
                        exit: watch::channel(script.exit).0,
                        script,
                        kills: Arc::clone(&self.kills),
                    })),
                };
            async move { result }.boxed()
        }
    }

    pub type Clients = Arc<Mutex<Vec<OpencodeClientConfig>>>;

    pub fn runtime(
        platform: &str,
        scripts: Vec<Script>,
    ) -> (OpenCodeRuntime, Arc<FakeSpawner>, Clients) {
        let spawner = Arc::new(FakeSpawner {
            scripts,
            ..FakeSpawner::default()
        });
        let clients = Clients::default();
        let created = Arc::clone(&clients);
        let runtime = OpenCodeRuntime {
            spawner: Arc::clone(&spawner) as Arc<dyn ChildProcessSpawner>,
            net_service: NetService::new(),
            host_platform: platform.to_owned(),
            server_ledger: layer_test(),
            agent_scope: Arc::new(AgentScope),
            random_bytes: Arc::new(|length| vec![0xff; length]),
            resolve_command: Arc::new(|command, args, _| {
                async move {
                    ResolvedSpawnCommand {
                        command,
                        args,
                        shell: false,
                    }
                }
                .boxed()
            }),
            create_opencode_client: Arc::new(move |config| {
                lock(&created).push(config);
                Arc::new(|_, _| {
                    Box::pin(async {
                        Ok(json!({ "data": { "healthy": true, "version": "1.2.3" } }))
                    })
                })
            }),
            inherited_environment: ProcessEnv::new(),
        };
        (runtime, spawner, clients)
    }

    pub fn ready_script() -> Script {
        Script {
            // The URL is split across chunks: only the finished line counts.
            stdout: vec![
                b"opencode server listening on http://127.0".to_vec(),
                b".0.1:4096\n".to_vec(),
            ],
            ..Script::default()
        }
    }

    pub fn start_input() -> StartOpenCodeServerProcessInput {
        StartOpenCodeServerProcessInput {
            binary_path: "opencode".to_owned(),
            directory: "/work dir".to_owned(),
            port: Some(4096),
            ..StartOpenCodeServerProcessInput::default()
        }
    }

    fn question(header: &str, text: &str) -> OpenCodeQuestion {
        OpenCodeQuestion {
            header: header.to_owned(),
            question: text.to_owned(),
        }
    }

    #[tokio::test]
    async fn only_a_confirmed_catalog_mismatch_drops_the_variant() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let client: SdkCallFn = Arc::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok(json!({ "data": { "all": [
                    { "id": "openai", "models": { "gpt-5": { "variants": { "high": {} } } } },
                ] } }))
            })
        });
        let model = crate::provider_opencode::server_open_code_runtime::parse_open_code_model_slug(
            Some("openai/gpt-5"),
        );
        let model = model.as_ref();
        let mut cache = OpenCodeVariantCache::new();
        let kept = resolve_open_code_variant(&client, model, Some("high"), Some(&mut cache)).await;
        assert_eq!(kept.as_deref(), Some("high"));
        let dropped =
            resolve_open_code_variant(&client, model, Some("max"), Some(&mut cache)).await;
        assert_eq!(dropped, None);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let no_model = resolve_open_code_variant(&client, None, Some("max"), None).await;
        assert_eq!(no_model.as_deref(), Some("max"));
        let no_variant = resolve_open_code_variant(&client, model, None, None).await;
        assert_eq!(no_variant, None);
        let failing: SdkCallFn = Arc::new(|operation, _| {
            Box::pin(async move { Err(OpenCodeRuntimeError::new(operation, "down")) })
        });
        let unread = resolve_open_code_variant(&failing, model, Some("max"), None).await;
        assert_eq!(unread.as_deref(), Some("max"));
    }

    #[test]
    fn server_url_comes_from_a_finished_line() {
        assert_eq!(
            parse_server_url_from_output("İ Server Listening on  HTTP://127.0.0.1:1 ok\n"),
            Some("HTTP://127.0.0.1:1".to_owned())
        );
        assert_eq!(
            parse_server_url_from_output("server listening on http://127.0.0.1:1"),
            None
        );
        assert_eq!(
            parse_server_url_from_output("server listening onhttp://a\nserver listening on x\n"),
            None
        );
    }

    #[test]
    fn default_variant_choice_is_no_variant() {
        let selection = |value: &str| ModelSelection {
            instance_id: "opencode".to_owned(),
            model: "openai/gpt-5".to_owned(),
            options: Some(vec![ProviderOptionSelection {
                id: "variant".to_owned(),
                value: OptionValue::String(value.to_owned()),
            }]),
        };
        assert_eq!(
            open_code_variant(&selection("high"), None).as_deref(),
            Some("high")
        );
        assert_eq!(open_code_variant(&selection("high"), Some("agent")), None);
        assert_eq!(
            open_code_variant(&selection(DEFAULT_VARIANT_CHOICE_ID), None),
            None
        );
    }

    #[test]
    fn question_ids_trim_the_header_and_answers_fall_back() {
        let questions = [
            question("  Stack Trace? ", "Paste it"),
            question(" ", "Why"),
        ];
        assert_eq!(
            open_code_question_id(0, &questions[0]),
            "question-0-stack-trace-"
        );
        assert_eq!(open_code_question_id(1, &questions[1]), "question-1");
        let answers = json!({
            "question-0-stack-trace-": null,
            "Paste it": ["a", 1, "b"],
            "question-1": " ",
        });
        assert_eq!(
            to_open_code_question_answers(&questions, answers.as_object().unwrap()),
            vec![vec!["a".to_owned(), "b".to_owned()], Vec::new()]
        );
    }

    #[test]
    fn file_parts_carry_file_urls() {
        let (path, expected) = if cfg!(windows) {
            (r"C:\files\a b.png", "file:///C:/files/a%20b.png")
        } else {
            ("/files/a b.png", "file:///files/a%20b.png")
        };
        let attachments = [OpenCodeFileAttachment {
            attachment_type: "image".to_owned(),
            is_pasted_text: false,
            mime_type: "image/png".to_owned(),
            name: "a b.png".to_owned(),
            size_bytes: 10,
        }];
        let parts = to_open_code_file_parts(Some(&attachments), &|_| Some(path.to_owned()));
        assert_eq!(parts[0].url, expected);
        assert!(to_open_code_file_parts(Some(&attachments), &|_| Some(String::new())).is_empty());
    }

    #[test]
    fn output_tail_and_decoder_keep_characters_whole() {
        assert_eq!(slice_tail("abc".to_owned(), 2), "bc");
        assert_eq!(slice_tail("ab😀c".to_owned(), 2), "c");
        assert_eq!(slice_tail("éé".to_owned(), 2), "éé");
        let mut decoder = TextDecoder::default();
        let bytes = "é!".as_bytes();
        assert_eq!(decoder.push(&bytes[..1]), "");
        assert_eq!(decoder.push(&bytes[1..]), "é!");
        assert_eq!(decoder.push(&[0xff, b'a']), "\u{fffd}a");
    }

    #[tokio::test]
    async fn run_command_returns_its_output_and_stops_the_group() {
        let (runtime, spawner, _) = runtime(
            "win32",
            vec![Script {
                stdout: vec![b"1.2.3\n".to_vec()],
                stderr: vec![b"warn".to_vec()],
                exit: Some(2),
                ..Script::default()
            }],
        );
        let result = runtime
            .run_open_code_command(&RunOpenCodeCommandInput {
                binary_path: "opencode".to_owned(),
                args: vec!["--version".to_owned()],
                cwd: Some("/work".to_owned()),
                ..RunOpenCodeCommandInput::default()
            })
            .await
            .unwrap();
        assert_eq!(
            result,
            OpenCodeCommandResult {
                stdout: "1.2.3\n".to_owned(),
                stderr: "warn".to_owned(),
                code: 2,
            }
        );
        assert_eq!(*lock(&spawner.kills), vec![(ProcessSignal::Kill, None)]);
        assert_eq!(
            *lock(&spawner.spawned),
            vec![ChildProcessCommand {
                command: "opencode".to_owned(),
                args: vec!["--version".to_owned()],
                detached: false,
                shell: false,
                cwd: Some("/work".to_owned()),
                env: None,
                extend_env: true,
            }]
        );
    }

    #[tokio::test]
    async fn run_command_failures_name_the_command() {
        let input = RunOpenCodeCommandInput {
            binary_path: "opencode".to_owned(),
            args: vec!["models".to_owned()],
            ..RunOpenCodeCommandInput::default()
        };
        let not_found = Script {
            stderr: vec!["'opencode' não é reconhecido como um comando interno".into()],
            exit: Some(1),
            ..Script::default()
        };
        let (windows, _, _) = runtime("win32", vec![not_found.clone()]);
        let error = windows.run_open_code_command(&input).await.unwrap_err();
        assert_eq!(error.detail, "spawn opencode ENOENT");
        // Elsewhere the same text is ordinary output.
        let (linux, spawner, _) = runtime("linux", vec![not_found]);
        assert_eq!(linux.run_open_code_command(&input).await.unwrap().code, 1);
        assert!(lock(&spawner.spawned)[0].detached);

        let (failing, _, _) = runtime(
            "linux",
            vec![Script {
                spawn_error: Some(" boom ".to_owned()),
                ..Script::default()
            }],
        );
        let error = failing.run_open_code_command(&input).await.unwrap_err();
        assert_eq!(error.operation, "runOpenCodeCommand");
        assert_eq!(error.detail, "Failed to execute 'opencode models': boom");
    }

    #[tokio::test]
    async fn a_ready_server_is_verified_with_its_generated_password() {
        let (runtime, spawner, clients) = runtime("linux", vec![ready_script()]);
        let server = runtime.start_server_attempt(&start_input()).await.unwrap();
        // 32 bytes of 0xff in unpadded base64url.
        let password = format!("{}8", "_".repeat(42));
        assert_eq!(server.url, "http://127.0.0.1:4096");
        assert_eq!(server.version, "1.2.3");
        assert_eq!(server.server_password.as_ref(), Some(&password));
        assert!(server.is_running().await);
        let spawned = lock(&spawner.spawned)[0].clone();
        assert_eq!(
            spawned.args,
            vec!["serve", "--hostname=127.0.0.1", "--port=4096"]
        );
        assert!(spawned.detached && spawned.extend_env);
        let env = spawned.env.unwrap();
        assert_eq!(env["OPENCODE_SERVER_PASSWORD"], Some(password.clone()));
        assert_eq!(env["KILO_SERVER_PASSWORD"], Some(password));
        assert_eq!(env["KILO_SERVER_USERNAME"], Some("opencode".to_owned()));
        assert_eq!(env["OPENCODE_CONFIG_CONTENT"], Some("{}".to_owned()));
        let client = lock(&clients)[0].clone();
        assert_eq!(client.base_url, "http://127.0.0.1:4096");
        assert_eq!(
            client.headers[0],
            ("x-kilo-directory".to_owned(), "%2Fwork%20dir".to_owned())
        );
        assert_eq!(client.headers[1].0, "Authorization");
        server.close().await;
        server.close().await;
        assert_eq!(
            *lock(&spawner.kills),
            vec![(ProcessSignal::Term, Some(Duration::from_secs(1)))]
        );
        assert_eq!(server.exit_code().await, 143);
        assert!(!server.is_running().await);
    }

    #[tokio::test]
    async fn an_early_exit_reports_its_output() {
        let (runtime, spawner, _) = runtime(
            "linux",
            vec![Script {
                stdout: vec![b"booting\n".to_vec()],
                stderr: vec![b"Error: database is locked\n".to_vec()],
                exit: Some(1),
                ..Script::default()
            }],
        );
        let started = runtime.start_server_attempt(&start_input()).await;
        let error = started.err().unwrap();
        assert_eq!(error.reason.as_deref(), Some("databaseLocked"));
        assert_eq!(
            error.detail,
            "OpenCode server exited before startup completed (code: 1).\n\nstdout:\nbooting\n\nstderr:\nError: database is locked"
        );
        assert_eq!(lock(&spawner.kills).len(), 1);
    }

    #[tokio::test]
    async fn a_silent_server_times_out_and_a_failed_spawn_says_so() {
        let (silent, spawner, _) = runtime("linux", vec![Script::default()]);
        let input = StartOpenCodeServerProcessInput {
            timeout_ms: Some(5),
            ..start_input()
        };
        let error = silent.start_server_attempt(&input).await.err().unwrap();
        assert_eq!(
            error.detail,
            "Timed out waiting for OpenCode server start after 5ms."
        );
        assert_eq!(lock(&spawner.kills).len(), 1);

        let (failing, _, _) = runtime(
            "linux",
            vec![Script {
                spawn_error: Some("spawn opencode ENOENT".to_owned()),
                ..Script::default()
            }],
        );
        let started = failing.start_server_attempt(&start_input()).await;
        assert_eq!(
            started.err().unwrap().detail,
            "Failed to spawn OpenCode server process: spawn opencode ENOENT"
        );
    }
}
