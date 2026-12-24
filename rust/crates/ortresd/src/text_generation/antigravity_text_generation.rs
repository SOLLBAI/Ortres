#![allow(dead_code)]

//! Port of `apps/server/src/textGeneration/AntigravityTextGeneration.ts`: one hidden ACP session
//! per request, in an empty workspace whose native session files are removed afterwards.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::acp_session_config::collect_session_config_option_values;
use ortres_provider::provider_acp::server_adapter::acp_runtime::AcpSessionRuntimeEvent;
use ortres_provider::provider_core::server_snapshot_probe::{Sleep, timeout_option};
use ortres_provider::provider_core::server_text_generation_operations::{
    BranchNames, ProviderTextGeneration, Request, Runner, decode_json_reply, from_runner,
    without_investigation,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_provider::provider_options::OptionValue;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::antigravity_auth_support::{
    ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE, AcpErrorSurface, AcpRequestError,
    is_antigravity_sign_in_required_error,
};
use crate::antigravity_callback::ProviderSetupError;
use crate::antigravity_session_files::{
    ReadMetadataRowsFn, RemoveSessionFilesInput, is_native_session_id,
    remove_antigravity_session_files,
};
use crate::provider::antigravity_provider::{
    AntigravityModelRuntime, antigravity_thinking_config, apply_antigravity_acp_model_selection,
};

const ANTIGRAVITY_TIMEOUT_MS: u64 = 180_000;
const CANCEL_TIMEOUT_MS: u64 = 2_000;
const MAX_OUTPUT_CHARS: usize = 128_000;
const MAX_CONFIGURATION_BYTES: u64 = 64_000;

/// The agent requests a helper answers, one per `handle*` member it registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AntigravityHelperRequest {
    Permission,
    Elicitation,
    ReadTextFile,
    WriteTextFile,
    CreateTerminal,
    TerminalOutput,
    TerminalWaitForExit,
    TerminalKill,
    TerminalRelease,
    UnknownExtension,
}

pub type AntigravityRequestHandler =
    Arc<dyn Fn(AntigravityHelperRequest) -> Result<Value, AcpRequestError> + Send + Sync>;
pub type AntigravitySessionUpdateHandler = Arc<dyn Fn(Value) + Send + Sync>;

/// `AntigravityTextRuntime`. Dropping it closes the scope `makeRuntime` ran in.
pub trait AntigravityTextRuntime: AntigravityModelRuntime {
    /// Resolves to the session id.
    fn start(&self) -> BoxFuture<'_, Result<String, AcpErrorSurface>>;
    fn set_mode<'a>(&'a self, mode_id: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>>;
    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent>;
    /// `payload` is a `PromptRequest` without `sessionId`; resolves to the `PromptResponse`.
    fn prompt(&self, payload: Value) -> BoxFuture<'_, Result<Value, AcpErrorSurface>>;
    fn cancel(&self) -> BoxFuture<'_, Result<(), AcpErrorSurface>>;
    fn handle_session_update(&self, handler: AntigravitySessionUpdateHandler) -> BoxFuture<'_, ()>;
    fn handle_requests(&self, handler: AntigravityRequestHandler) -> BoxFuture<'_, ()>;
}

/// `AcpError | ProviderSetupError` of `makeRuntime`.
#[derive(Debug, Clone, PartialEq)]
pub enum AntigravityRuntimeError {
    Acp(AcpErrorSurface),
    Setup(ProviderSetupError),
}

pub type MakeRuntime = Arc<
    dyn Fn(
            String,
        )
            -> BoxFuture<'static, Result<Box<dyn AntigravityTextRuntime>, AntigravityRuntimeError>>
        + Send
        + Sync,
>;

/// The `stop` handed to `withProcess`: interrupts the helper and waits until it has closed.
pub type StopHelper = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;
pub type HelperTask = BoxFuture<'static, Result<Value, TextGenerationError>>;
/// `withProcess`. It refuses by returning without polling `task`, so nothing launches.
pub type WithProcess = Arc<
    dyn Fn(
            StopHelper,
            HelperTask,
        )
            -> BoxFuture<'static, Result<Result<Value, TextGenerationError>, ProviderSetupError>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct AntigravityTextGenerationOptions {
    pub profile_directory: String,
    pub default_model: Option<Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>>,
    pub make_runtime: MakeRuntime,
    pub with_process: WithProcess,
    /// Reads the workspace rows of a session database, for CLIs that write no sidecar.
    pub read_rows: ReadMetadataRowsFn,
    pub sleep: Sleep,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failure(request: &Request, detail: &str) -> TextGenerationError {
    TextGenerationError {
        operation: request.operation.as_str().to_owned(),
        detail: detail.to_owned(),
        cause: None,
    }
}

fn acp_failure(request: &Request, error: &AcpErrorSurface) -> TextGenerationError {
    let detail = if is_antigravity_sign_in_required_error(error) {
        ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE
    } else {
        "Antigravity text generation failed."
    };
    TextGenerationError {
        cause: Some(format!("{error:?}")),
        ..failure(request, detail)
    }
}

fn other_failure(request: &Request, cause: String) -> TextGenerationError {
    TextGenerationError {
        cause: Some(cause),
        ..failure(request, "Antigravity text generation failed.")
    }
}

/// Whether the file holds no hook or server; any failure reads as "it does".
fn is_empty_configuration(path: &Path, key: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    // CLI 1.5.8 writes a 0-byte mcp_config.json before any server exists.
    if js_trim(&text).is_empty() {
        return true;
    }
    let Ok(Value::Object(configuration)) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    match configuration.get(key).filter(|value| !value.is_null()) {
        Some(Value::Object(entries)) => entries.is_empty(),
        Some(_) => false,
        None => configuration.is_empty(),
    }
}

/// `isAntigravityTextGenerationAvailable`. Global hooks and MCP servers can run before a helper
/// can deny a tool request.
pub fn is_antigravity_text_generation_available(profile_directory: &str) -> std::io::Result<bool> {
    for (name, key) in [("hooks.json", "hooks"), ("mcp_config.json", "mcpServers")] {
        let path = Path::new(profile_directory).join("config").join(name);
        if !path.try_exists()? {
            continue;
        }
        let info = std::fs::metadata(&path)?;
        if !info.is_file()
            || info.len() > MAX_CONFIGURATION_BYTES
            || !is_empty_configuration(&path, key)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn has_only_runtime_directories(cwd: &Path) -> std::io::Result<bool> {
    let root = std::fs::canonicalize(cwd)?;
    // ACP creates these empty skill directories before the first prompt.
    let allowed: HashSet<PathBuf> = [".agents", ".gemini"]
        .into_iter()
        .flat_map(|name| [root.join(name), root.join(name).join("skills")])
        .collect();
    let mut directories = vec![root];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let entry = directory.join(entry?.file_name());
            if !allowed.contains(&entry)
                || std::fs::canonicalize(&entry)? != entry
                || !std::fs::metadata(&entry)?.is_dir()
            {
                return Ok(false);
            }
            directories.push(entry);
        }
    }
    Ok(true)
}

/// The reply so far and the first thing that rejected the turn.
#[derive(Clone)]
struct Turn {
    request: Arc<Request>,
    session_id: Arc<Mutex<Option<String>>>,
    output: Arc<Mutex<String>>,
    rejected: Arc<watch::Sender<Option<&'static str>>>,
}

impl Turn {
    fn reject(&self, detail: &'static str) {
        self.rejected.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(detail);
            }
            first
        });
    }

    fn rejection(&self) -> Option<TextGenerationError> {
        let detail = *self.rejected.borrow();
        detail.map(|detail| failure(&self.request, detail))
    }

    async fn rejected(&self) -> TextGenerationError {
        let mut receiver = self.rejected.subscribe();
        // `self` holds the sender, so this only ends on a rejection.
        let _ = receiver.wait_for(Option::is_some).await;
        match self.rejection() {
            Some(error) => error,
            None => std::future::pending().await,
        }
    }

    fn on_request(&self, request: AntigravityHelperRequest) -> Result<Value, AcpRequestError> {
        match request {
            AntigravityHelperRequest::Permission => {
                self.reject(
                    "Antigravity text generation requested a tool permission or user input.",
                );
                Ok(json!({ "outcome": { "outcome": "cancelled" } }))
            }
            AntigravityHelperRequest::Elicitation => {
                self.reject("Antigravity text generation requested user input.");
                Ok(json!({ "action": "decline" }))
            }
            _ => {
                self.reject("Antigravity text generation requested a tool or user input.");
                Err(AcpRequestError {
                    code: -32601,
                    error_message: "Tools and user input are disabled for text generation."
                        .to_owned(),
                })
            }
        }
    }

    fn on_session_update(&self, notification: &Value) {
        let Some(update) = notification.get("update") else {
            return;
        };
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        if matches!(kind, Some("tool_call" | "tool_call_update")) {
            self.reject("Antigravity attempted tool work during text generation.");
            return;
        }
        let session_id = notification.get("sessionId").and_then(Value::as_str);
        if session_id.is_none()
            || session_id != lock(&self.session_id).as_deref()
            || kind != Some("agent_message_chunk")
        {
            return;
        }
        let Some(content) = update
            .get("content")
            .filter(|content| content.get("type").and_then(Value::as_str) == Some("text"))
        else {
            return;
        };
        let text = content
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let exceeded = {
            let mut output = lock(&self.output);
            let exceeded =
                output.encode_utf16().count() + text.encode_utf16().count() > MAX_OUTPUT_CHARS;
            if !exceeded {
                output.push_str(text);
            }
            exceeded
        };
        if exceeded {
            self.reject("Antigravity text generation exceeded the output limit.");
        }
    }
}

async fn select_model(
    options: &AntigravityTextGenerationOptions,
    request: &Request,
    runtime: &dyn AntigravityTextRuntime,
) -> Result<(), TextGenerationError> {
    let default_model = match &options.default_model {
        Some(default_model) => default_model().await,
        None => None,
    };
    apply_antigravity_acp_model_selection(
        &ModelRuntime(runtime),
        Some(&request.model_selection.model),
        default_model.as_deref(),
        |cause| TextGenerationError {
            cause: Some(format!("{cause:?}")),
            ..failure(
                request,
                "Could not select the Antigravity model for text generation.",
            )
        },
    )
    .await?;
    let Some(saved) = request
        .model_selection
        .options
        .as_ref()
        .filter(|saved| !saved.is_empty())
    else {
        return Ok(());
    };
    let config_options = runtime.get_config_options().await;
    let Some(thinking) = antigravity_thinking_config(Some(&config_options)) else {
        return Ok(());
    };
    let Some(id) = thinking.get("id").and_then(Value::as_str) else {
        return Ok(());
    };
    let selected = saved.iter().find(|option| option.id == id);
    let Some(OptionValue::String(selected)) = selected.map(|option| &option.value) else {
        return Ok(());
    };
    if thinking.get("currentValue").and_then(Value::as_str) == Some(selected.as_str())
        || !collect_session_config_option_values(thinking).contains(selected)
    {
        return Ok(());
    }
    match runtime.set_config_option(id, selected, false).await {
        Ok(()) => Ok(()),
        Err(AcpErrorSurface::Request(error)) if error.code == -32602 => {
            tracing::debug!(
                option_id = id,
                value = %selected,
                "Antigravity rejected the saved thinking level"
            );
            Ok(())
        }
        Err(error) => Err(acp_failure(request, &error)),
    }
}

/// Lets a `dyn AntigravityTextRuntime` select its model.
struct ModelRuntime<'r>(&'r dyn AntigravityTextRuntime);

impl AntigravityModelRuntime for ModelRuntime<'_> {
    fn get_config_options(&self) -> BoxFuture<'_, Vec<Value>> {
        self.0.get_config_options()
    }

    fn set_model<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        self.0.set_model(model)
    }

    fn set_config_option<'a>(
        &'a self,
        config_id: &'a str,
        value: &'a str,
        allow_unlisted_value: bool,
    ) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        self.0
            .set_config_option(config_id, value, allow_unlisted_value)
    }
}

async fn run_turn(
    options: &AntigravityTextGenerationOptions,
    turn: &Turn,
    runtime: &dyn AntigravityTextRuntime,
) -> Result<String, TextGenerationError> {
    let request = turn.request.as_ref();
    let acp = |error: AcpErrorSurface| acp_failure(request, &error);
    let session_id = runtime.start().await.map_err(acp)?;
    *lock(&turn.session_id) = Some(session_id.clone());
    if !is_native_session_id(&session_id) {
        return Err(failure(
            request,
            "Antigravity returned an invalid text helper session ID.",
        ));
    }
    runtime.set_mode("default").await.map_err(acp)?;
    select_model(options, request, runtime).await?;
    let text = [
        "Use only the input below. Do not use tools, read or write files, run commands, or ask questions.",
        "Return only the requested JSON object.",
        "",
        &request.prompt,
    ]
    .join("\n");
    let result = runtime
        .prompt(json!({ "prompt": [{ "type": "text", "text": text }] }))
        .await
        .map_err(acp)?;
    if let Some(error) = turn.rejection() {
        return Err(error);
    }
    if result.get("stopReason").and_then(Value::as_str) == Some("cancelled") {
        return Err(failure(
            request,
            "Antigravity text generation was cancelled.",
        ));
    }
    Ok(js_trim(&lock(&turn.output)).to_owned())
}

/// Aborts the event reader with the scope it belongs to.
struct EventReader(tokio::task::JoinHandle<()>);

impl Drop for EventReader {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One runtime scope: the runtime is closed when this returns.
async fn run_runtime(
    options: &AntigravityTextGenerationOptions,
    turn: &Turn,
    cwd: String,
    interrupted: impl Future<Output = TextGenerationError>,
) -> Result<String, TextGenerationError> {
    let request = turn.request.as_ref();
    tokio::pin!(interrupted);
    let runtime = tokio::select! {
        biased;
        error = &mut interrupted => return Err(error),
        runtime = (options.make_runtime)(cwd) => runtime,
    }
    .map_err(|error| match error {
        AntigravityRuntimeError::Acp(error) => acp_failure(request, &error),
        AntigravityRuntimeError::Setup(error) => TextGenerationError {
            cause: Some(error.detail.clone()),
            ..failure(request, &error.detail)
        },
    })?;
    let mut events = runtime.get_events();
    let _reader = EventReader(tokio::spawn(async move {
        while let Some(event) = events.next().await {
            if let AcpSessionRuntimeEvent::EventStreamBarrier { acknowledge } = event {
                acknowledge.succeed(());
            }
        }
    }));
    runtime
        .handle_requests({
            let turn = turn.clone();
            Arc::new(move |request| turn.on_request(request))
        })
        .await;
    runtime
        .handle_session_update({
            let turn = turn.clone();
            Arc::new(move |notification| turn.on_session_update(&notification))
        })
        .await;
    // A rejection or an interrupt abandons the turn, which then has to be cancelled.
    let abandoned = tokio::select! {
        biased;
        error = turn.rejected() => error,
        error = &mut interrupted => error,
        result = run_turn(options, turn, runtime.as_ref()) => return result,
    };
    let _ = timeout_option(&options.sleep, CANCEL_TIMEOUT_MS, runtime.cancel()).await;
    Err(abandoned)
}

async fn run_helper(
    options: AntigravityTextGenerationOptions,
    request: Arc<Request>,
    mut stopped: watch::Receiver<bool>,
) -> Result<Value, TextGenerationError> {
    let io = |error: std::io::Error| other_failure(&request, error.to_string());
    if !is_antigravity_text_generation_available(&options.profile_directory).map_err(io)? {
        return Err(failure(
            &request,
            "Antigravity text generation is unavailable for profiles with global hooks or MCP configuration. Select another system model.",
        ));
    }
    let directory = tempfile::Builder::new()
        .prefix("t3-antigravity-text-")
        .tempdir()
        .map_err(io)?;
    let cwd = directory.path().to_string_lossy().into_owned();
    let turn = Turn {
        request: Arc::clone(&request),
        session_id: Arc::default(),
        output: Arc::default(),
        rejected: Arc::new(watch::Sender::new(None)),
    };
    let timeout = (options.sleep)(std::time::Duration::from_millis(ANTIGRAVITY_TIMEOUT_MS));
    let interrupted = {
        let request = Arc::clone(&request);
        async move {
            tokio::select! {
                _ = stopped.wait_for(|stopped| *stopped) => {
                    failure(&request, "Antigravity text generation was cancelled.")
                }
                () = timeout => failure(&request, "Antigravity text generation timed out."),
            }
        }
    };
    let raw = run_runtime(&options, &turn, cwd.clone(), interrupted).await;
    let checked = raw.and_then(|raw| {
        if !has_only_runtime_directories(directory.path()).map_err(io)? {
            return Err(failure(
                &request,
                "Antigravity wrote files during text generation.",
            ));
        }
        if raw.is_empty() {
            return Err(failure(
                &request,
                "Antigravity returned empty text generation output.",
            ));
        }
        decode_json_reply(
            request.operation,
            &request.output_schema,
            "Antigravity",
            &raw,
        )
    });
    let session_id = lock(&turn.session_id).clone();
    remove_antigravity_session_files(
        &RemoveSessionFilesInput {
            profile_directory: &options.profile_directory,
            session_id: session_id.as_deref(),
            cwd: &cwd,
        },
        &options.read_rows,
    )
    .await;
    drop(directory);
    checked
}

/// Interrupts the helper when its caller goes away.
struct StopOnDrop(Arc<watch::Sender<bool>>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

async fn run_antigravity_json(
    options: AntigravityTextGenerationOptions,
    request: Request,
) -> Result<Value, TextGenerationError> {
    let request = Arc::new(request);
    let stop = Arc::new(watch::Sender::new(false));
    // Held by the helper until it has cleaned up.
    let done = watch::Sender::new(());
    let stop_helper: StopHelper = {
        let stop = Arc::clone(&stop);
        let done = done.subscribe();
        Arc::new(move || {
            let mut done = done.clone();
            stop.send_replace(true);
            Box::pin(async move { while done.changed().await.is_ok() {} })
        })
    };
    // Runs on its own task so an abandoned caller still gets a full cleanup.
    let task: HelperTask = {
        let options = options.clone();
        let request = Arc::clone(&request);
        let stopped = stop.subscribe();
        let guard = StopOnDrop(Arc::clone(&stop));
        Box::pin(async move {
            let _guard = guard;
            let failed = Arc::clone(&request);
            let helper = tokio::spawn(async move {
                let _done = done;
                run_helper(options, request, stopped).await
            });
            helper
                .await
                .unwrap_or_else(|error| Err(other_failure(&failed, error.to_string())))
        })
    };
    match (options.with_process)(stop_helper, task).await {
        Ok(result) => result,
        Err(error) => Err(TextGenerationError {
            cause: Some(error.detail.clone()),
            ..failure(&request, &error.detail)
        }),
    }
}

/// `makeAntigravityTextGeneration`.
pub fn make_antigravity_text_generation(
    options: AntigravityTextGenerationOptions,
    branch_names: Arc<dyn BranchNames>,
) -> ProviderTextGeneration {
    let run: Runner = Arc::new(move |request| {
        let options = options.clone();
        Box::pin(run_antigravity_json(options, request))
    });
    from_runner(without_investigation("Antigravity", run), branch_names)
}

#[cfg(test)]
#[path = "antigravity_text_generation_tests.rs"]
mod antigravity_text_generation_tests;
