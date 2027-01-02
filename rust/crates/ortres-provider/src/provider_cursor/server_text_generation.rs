#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/textGeneration.ts`.
//!
//! `@cursor/sdk` is JavaScript: the in-process path reaches it through `CursorTextGenerationSdk`,
//! and the worker path through `CursorAgentSdkRunner::text_generate`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::cursor_models::{CursorSdkModel, cursor_sdk_model_selection};
use crate::provider_core::server_provider_auth_flow::ProviderSetupError;
use crate::provider_core::server_text_generation_operations::{
    GitBranchNames, Operation, ProviderTextGeneration, Request, decode_json_reply, from_runner,
    without_investigation,
};
use crate::provider_core::server_text_generation_utils::TextGenerationError;
use crate::provider_cursor::server_auth::CursorAuth;
use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::SdkFuture;
use crate::provider_cursor::server_cursor_agent_sdk::{
    CursorAgentSdkRunner, CursorAgentSdkRunnerError, CursorAgentSdkTextGenerateInput,
    CursorSdkCall, SdkErrorShape, is_cursor_rate_limit_error, is_cursor_usage_limit_error,
};
use crate::provider_cursor::server_cursor_agent_sdk_process_runner::to_runner_error;

const CURSOR_TIMEOUT: Duration = Duration::from_millis(180_000);
/// How long cancelling a run, and disposing its agent, may each take.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

/// What text generation calls on `@cursor/sdk`. Errors are the thrown values.
pub trait CursorTextGenerationSdk: Send + Sync {
    /// `load().Agent`.
    fn load(&self) -> Result<Arc<dyn TextGenerationAgents>, Value>;
    /// `loadSqlite().SqliteLocalAgentStore.open({ workspaceRef, stateRoot })`, with
    /// `persistRunEvents` set to false on the store.
    fn open_store(
        &self,
        workspace_ref: String,
        state_root: String,
    ) -> SdkFuture<Arc<dyn TextGenerationStore>>;
}

pub trait TextGenerationStore: Send + Sync {
    fn dispose(&self) -> SdkFuture<()>;
}

/// The SDK's `Agent`.
pub trait TextGenerationAgents: Send + Sync {
    /// `Agent.create`; `store` is `options.local.store`.
    fn create(
        &self,
        options: Value,
        store: Arc<dyn TextGenerationStore>,
    ) -> SdkFuture<Arc<dyn TextGenerationAgent>>;
}

pub trait TextGenerationAgent: Send + Sync {
    fn send(&self, prompt: String) -> SdkFuture<Arc<dyn TextGenerationRun>>;
    fn close(&self);
    /// `[Symbol.asyncDispose]`.
    fn dispose(&self) -> SdkFuture<()>;
}

pub trait TextGenerationRun: Send + Sync {
    fn status(&self) -> String;
    fn wait(&self) -> SdkFuture<Value>;
    fn cancel(&self) -> SdkFuture<()>;
}

/// The step an SDK call failed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Load,
    Store,
    Create,
    Dispose,
    Send,
    Cancel,
    Wait,
}

impl Step {
    /// The `method` of a `CursorAgentSdkRunnerError`.
    fn method(self) -> &'static str {
        match self {
            Self::Load => "textGenerate.load",
            Self::Store => "textGenerate.store",
            Self::Create => "textGenerate.create",
            Self::Dispose => "textGenerate.dispose",
            Self::Send => "textGenerate.send",
            Self::Cancel => "textGenerate.cancel",
            Self::Wait => "textGenerate.wait",
        }
    }
}

type StepResult<T> = Result<T, CursorAgentSdkRunnerError>;

fn step_error(step: Step) -> impl Fn(Value) -> CursorAgentSdkRunnerError {
    move |cause| to_runner_error(step.method(), &cause)
}

/// `TEXT_GENERATION_STAGE_DETAIL` and `workerTextGenerationDetail`.
fn worker_text_generation_detail(error: &CursorAgentSdkRunnerError) -> &'static str {
    match error.method.as_str() {
        "textGenerate.load" => "Cursor SDK could not be loaded.",
        "textGenerate.store" => "Cursor SDK agent store could not be opened.",
        "textGenerate.create" => "Cursor SDK agent could not be created.",
        "textGenerate.dispose" => "Cursor SDK agent could not be disposed.",
        "textGenerate.send" => "Cursor SDK request could not be sent.",
        "textGenerate.cancel" => "Cursor SDK run could not be cancelled.",
        "textGenerate.wait" => "Cursor SDK run failed.",
        _ => "Cursor SDK text generation failed.",
    }
}

/// `cursorSdkResultDetail`.
fn cursor_sdk_result_detail(result: &Value) -> &'static str {
    match result.get("status").and_then(Value::as_str) {
        Some("cancelled") => "Cursor SDK request was cancelled.",
        Some("error") => {
            let error = result.get("error").map(SdkErrorShape::from);
            if is_cursor_usage_limit_error(None, error.as_ref()) {
                "Cursor usage limit reached. Try again later or choose another text-generation provider."
            } else if is_cursor_rate_limit_error(None, error.as_ref()) {
                "Cursor is rate-limiting requests or temporarily out of capacity. Try again shortly or choose another text-generation provider."
            } else {
                "Cursor SDK request finished with an error."
            }
        }
        _ => "Cursor SDK returned empty output.",
    }
}

/// Sandboxing fails without cursorsandbox or after a process-wide unsupported result.
fn cursor_sandbox_unsupported(error: &CursorAgentSdkRunnerError) -> bool {
    std::iter::successors(error.cause_value.as_ref(), |cause| cause.get("cause")).any(|cause| {
        cause
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("sandboxing is not supported"))
    })
}

/// Waits for an SDK call. Interrupted, it leaves the call running, and `late` gets what the call
/// still resolves to.
async fn or_late<T: Send + 'static>(
    call: SdkFuture<T>,
    late: impl FnOnce(T) -> BoxFuture<'static, ()> + Send + 'static,
) -> Result<T, Value> {
    let (deliver, delivered) = oneshot::channel();
    tokio::spawn(async move {
        if let Err(Ok(value)) = deliver.send(call.await) {
            late(value).await;
        }
    });
    delivered.await.unwrap_or_else(|_| {
        Err(json!({ "name": "Error", "message": "The Cursor SDK call did not finish." }))
    })
}

/// `Effect.ignore`, with a log line when `log` is set.
fn ignore(step: Step, result: Result<Result<(), Value>, tokio::time::error::Elapsed>, log: bool) {
    let error = match result {
        Ok(Ok(())) => return,
        Ok(Err(cause)) => step_error(step)(cause).to_string(),
        Err(elapsed) => elapsed.to_string(),
    };
    if log {
        eprintln!("{}: {error}", step.method());
    }
}

/// The scope of one `runPrompt`. Dropping it unclosed (the caller was interrupted) closes it in
/// the background.
struct PromptScope {
    agent: Option<Arc<dyn TextGenerationAgent>>,
    run: Option<Arc<dyn TextGenerationRun>>,
    log: bool,
}

impl PromptScope {
    fn close(&mut self) -> BoxFuture<'static, ()> {
        let (agent, run, log) = (self.agent.take(), self.run.take(), self.log);
        async move {
            if let Some(run) = run.filter(|run| run.status() == "running") {
                ignore(
                    Step::Cancel,
                    timeout(CLEANUP_TIMEOUT, run.cancel()).await,
                    log,
                );
            }
            if let Some(agent) = agent {
                ignore(
                    Step::Dispose,
                    timeout(CLEANUP_TIMEOUT, agent.dispose()).await,
                    log,
                );
            }
        }
        .boxed()
    }
}

/// What a request owns: the open prompt, then the store, then the folders the store writes to.
struct RequestScope {
    prompt: PromptScope,
    store: Option<Arc<dyn TextGenerationStore>>,
    directories: Vec<PathBuf>,
}

impl RequestScope {
    fn new(log: bool) -> Self {
        Self {
            prompt: PromptScope {
                agent: None,
                run: None,
                log,
            },
            store: None,
            directories: Vec::new(),
        }
    }

    /// `fs.makeTempDirectoryScoped`.
    async fn make_temp_directory(&mut self, prefix: &str) -> std::io::Result<String> {
        let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = tokio::fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&path).await?;
        let name = path.to_string_lossy().into_owned();
        self.directories.push(path);
        Ok(name)
    }

    /// Closes everything, in a task of its own so an interrupted caller cannot stop it halfway.
    fn close(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let store = self.store.take();
        let directories = std::mem::take(&mut self.directories);
        if self.prompt.agent.is_none() && store.is_none() && directories.is_empty() {
            return None;
        }
        let prompt = self.prompt.close();
        let log = self.prompt.log;
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        Some(runtime.spawn(async move {
            prompt.await;
            // Only store disposal releases the SDK's SQLite handles, so the folders go last.
            if let Some(store) = store
                && let Err(cause) = store.dispose().await
                && log
            {
                let error = step_error(Step::Store)(cause);
                eprintln!("Cursor SDK agent store could not be disposed. {error}");
            }
            for directory in directories.iter().rev() {
                let _ = tokio::fs::remove_dir_all(directory).await;
            }
        }))
    }

    async fn closed(mut self) {
        if let Some(closing) = self.close() {
            let _ = closing.await;
        }
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// An SDK agent factory with its open store.
#[derive(Clone)]
struct OpenSdk {
    agents: Arc<dyn TextGenerationAgents>,
    store: Arc<dyn TextGenerationStore>,
}

async fn open_sdk(
    sdk: &Arc<dyn CursorTextGenerationSdk>,
    input: &CursorAgentSdkTextGenerateInput,
    scope: &mut RequestScope,
) -> StepResult<OpenSdk> {
    let agents = sdk.load().map_err(step_error(Step::Load))?;
    let opening = sdk.open_store(input.cwd.clone(), input.state_root.clone());
    let store = or_late(opening, |store: Arc<dyn TextGenerationStore>| {
        async move {
            let _ = store.dispose().await;
        }
        .boxed()
    })
    .await
    .map_err(step_error(Step::Store))?;
    scope.store = Some(Arc::clone(&store));
    Ok(OpenSdk { agents, store })
}

/// `runPrompt`.
async fn run_prompt(
    sdk: &OpenSdk,
    input: &CursorAgentSdkTextGenerateInput,
    sandbox_enabled: bool,
    scope: &mut PromptScope,
) -> StepResult<Value> {
    let options = json!({
        "apiKey": input.api_key,
        "mode": "plan",
        "model": input.model,
        "local": {
            "cwd": input.cwd,
            "autoReview": false,
            "sandboxOptions": { "enabled": sandbox_enabled },
            "settingSources": [],
            "enableAgentRetries": true,
        },
    });
    let creating = sdk.agents.create(options, Arc::clone(&sdk.store));
    let agent = or_late(creating, |agent: Arc<dyn TextGenerationAgent>| {
        async move { agent.close() }.boxed()
    })
    .await
    .map_err(step_error(Step::Create))?;
    scope.agent = Some(Arc::clone(&agent));
    let sending = agent.send(input.prompt.clone());
    let run = or_late(sending, |run: Arc<dyn TextGenerationRun>| {
        async move {
            let _ = run.cancel().await;
        }
        .boxed()
    })
    .await
    .map_err(step_error(Step::Send))?;
    scope.run = Some(Arc::clone(&run));
    run.wait().await.map_err(step_error(Step::Wait))
}

/// `runCursorTextGenerationWithStore`.
async fn run_with_store(
    sdk: &OpenSdk,
    input: &CursorAgentSdkTextGenerateInput,
    scope: &mut RequestScope,
) -> StepResult<Value> {
    let sandboxed = run_prompt(sdk, input, true, &mut scope.prompt).await;
    close_prompt(scope).await;
    match sandboxed {
        // The SDK may reject sandboxing in create or lazily in send. Empty cwd and setting
        // sources isolate the unsandboxed retry from user projects.
        Err(error) if cursor_sandbox_unsupported(&error) => {
            let unsandboxed = run_prompt(sdk, input, false, &mut scope.prompt).await;
            close_prompt(scope).await;
            unsandboxed
        }
        result => result,
    }
}

async fn close_prompt(scope: &mut RequestScope) {
    let _ = tokio::spawn(scope.prompt.close()).await;
}

/// `runCursorTextGenerationInProcess`.
pub async fn run_cursor_text_generation_in_process(
    sdk: &Arc<dyn CursorTextGenerationSdk>,
    input: &CursorAgentSdkTextGenerateInput,
) -> Result<Value, CursorAgentSdkRunnerError> {
    let mut scope = RequestScope::new(false);
    let result = match open_sdk(sdk, input, &mut scope).await {
        Ok(open) => run_with_store(&open, input, &mut scope).await,
        Err(error) => Err(error),
    };
    scope.closed().await;
    result
}

pub type ResolveApiKeyFn =
    Arc<dyn Fn() -> BoxFuture<'static, Result<String, ProviderSetupError>> + Send + Sync>;
type ListFn<T> = Arc<dyn Fn() -> Vec<T> + Send + Sync>;
/// Resolves when a request is out of time.
type DeadlineFn = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The arguments of `makeCursorTextGeneration`, and the services it reads.
#[derive(Clone)]
pub struct CursorTextGenerationOptions {
    /// `cursorSettings.enabled`.
    pub enabled: bool,
    /// `None` reads the process environment.
    pub environment: Option<HashMap<String, String>>,
    pub resolve_api_key: Option<ResolveApiKeyFn>,
    /// `withAccess` of this account.
    pub auth: Option<CursorAuth>,
    /// `getModels`: `ServerProviderModel`s.
    pub get_models: Option<ListFn<Value>>,
    pub get_sdk_models: Option<ListFn<CursorSdkModel>>,
    pub sdk_runner: Option<Arc<dyn CursorAgentSdkRunner>>,
    /// Used when `sdk_runner` has no `text_generate`.
    pub sdk: Arc<dyn CursorTextGenerationSdk>,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: PathBuf,
}

struct CursorTextGeneration {
    options: CursorTextGenerationOptions,
    deadline: DeadlineFn,
}

/// How a request runs its prompt.
enum Execute {
    Worker(Arc<dyn CursorAgentSdkRunner>),
    InProcess(OpenSdk),
}

/// Why one attempt failed.
enum AttemptError {
    /// The reply did not decode, which a second attempt may fix.
    InvalidReply(TextGenerationError),
    Failed(TextGenerationError),
}

impl From<AttemptError> for TextGenerationError {
    fn from(error: AttemptError) -> Self {
        match error {
            AttemptError::InvalidReply(error) | AttemptError::Failed(error) => error,
        }
    }
}

fn failure(operation: Operation, detail: &str, cause: Option<String>) -> TextGenerationError {
    TextGenerationError {
        operation: operation.as_str().to_owned(),
        detail: detail.to_owned(),
        cause,
    }
}

fn js_trim(value: &str) -> &str {
    // JS trims U+FEFF, and does not trim U+0085.
    value.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

impl CursorTextGeneration {
    /// `resolveCursorApiKey`.
    async fn resolve_cursor_api_key(
        &self,
        operation: Operation,
    ) -> Result<String, TextGenerationError> {
        if !self.options.enabled {
            return Err(failure(
                operation,
                "Cursor is disabled in Ortres settings.",
                None,
            ));
        }
        let api_key = match (&self.options.resolve_api_key, &self.options.environment) {
            (Some(resolve), _) => resolve()
                .await
                .map_err(|error| Self::unexpected(operation, &error))?,
            (None, Some(environment)) => environment
                .get("CURSOR_API_KEY")
                .map(|key| js_trim(key).to_owned())
                .unwrap_or_default(),
            (None, None) => std::env::var("CURSOR_API_KEY")
                .map(|key| js_trim(&key).to_owned())
                .unwrap_or_default(),
        };
        if api_key.is_empty() {
            return Err(failure(
                operation,
                "Sign in with Cursor or add CURSOR_API_KEY in provider settings.",
                None,
            ));
        }
        Ok(api_key)
    }

    /// The error for anything that is not a `TextGenerationError` already.
    fn unexpected(operation: Operation, cause: &dyn std::error::Error) -> TextGenerationError {
        let detail = "Cursor SDK text generation failed.";
        failure(operation, detail, Some(cause.to_string()))
    }

    fn sdk_failure(
        operation: Operation,
    ) -> impl Fn(CursorAgentSdkRunnerError) -> TextGenerationError {
        move |error| {
            let detail = worker_text_generation_detail(&error);
            failure(operation, detail, Some(error.cause))
        }
    }

    /// `runCursorJson` inside its scope.
    async fn run_in_scope(
        &self,
        request: &Request,
        scope: &mut RequestScope,
    ) -> Result<Value, TextGenerationError> {
        let operation = request.operation;
        let api_key = self.resolve_cursor_api_key(operation).await?;
        let unexpected = |error: std::io::Error| Self::unexpected(operation, &error);
        // sandbox.json expands writable paths independently of settingSources; the public API
        // cannot override it.
        let policy = self.options.home_directory.join(".cursor/sandbox.json");
        if tokio::fs::try_exists(policy).await.map_err(unexpected)? {
            return Err(failure(
                operation,
                "Cursor text generation cannot enforce workspace isolation with a custom ~/.cursor/sandbox.json. Use another text-generation provider.",
                None,
            ));
        }
        let cwd = scope.make_temp_directory("t3-cursor-text-").await;
        // The store's state stays outside the empty workspace.
        let state_root = scope.make_temp_directory("t3-cursor-text-state-").await;
        let selection = serde_json::to_value(&request.model_selection)
            .map_err(|error| Self::unexpected(operation, &error))?;
        let models = self.options.get_models.as_ref().map(|get| get());
        let sdk_models = self.options.get_sdk_models.as_ref().map(|get| get());
        let input = CursorAgentSdkTextGenerateInput {
            prompt: request.prompt.clone(),
            api_key,
            model: cursor_sdk_model_selection(
                &selection,
                &models.unwrap_or_default(),
                &sdk_models.unwrap_or_default(),
            ),
            cwd: cwd.map_err(unexpected)?,
            state_root: state_root.map_err(unexpected)?,
        };

        let runner = self.options.sdk_runner.as_ref();
        let first = runner.and_then(|runner| runner.text_generate(input.clone()));
        let execute = match (runner, &first) {
            (Some(runner), Some(_)) => Execute::Worker(Arc::clone(runner)),
            _ => Execute::InProcess(
                open_sdk(&self.options.sdk, &input, scope)
                    .await
                    .map_err(Self::sdk_failure(operation))?,
            ),
        };
        tokio::select! {
            result = Self::request(request, &input, &execute, first, scope) => result,
            () = (self.deadline)() => Err(failure(operation, "Cursor SDK request timed out.", None)),
        }
    }

    /// `request`: one attempt, and a second one when the reply does not decode.
    async fn request(
        request: &Request,
        input: &CursorAgentSdkTextGenerateInput,
        execute: &Execute,
        first: Option<CursorSdkCall<Value>>,
        scope: &mut RequestScope,
    ) -> Result<Value, TextGenerationError> {
        match Self::attempt(request, input, execute, first, scope).await {
            Err(AttemptError::InvalidReply(_)) => {
                let again = Self::attempt(request, input, execute, None, scope).await;
                again.map_err(TextGenerationError::from)
            }
            result => result.map_err(TextGenerationError::from),
        }
    }

    async fn attempt(
        request: &Request,
        input: &CursorAgentSdkTextGenerateInput,
        execute: &Execute,
        started: Option<CursorSdkCall<Value>>,
        scope: &mut RequestScope,
    ) -> Result<Value, AttemptError> {
        let operation = request.operation;
        let result = match execute {
            Execute::Worker(runner) => {
                match started.or_else(|| runner.text_generate(input.clone())) {
                    Some(call) => call.await,
                    None => Err(CursorAgentSdkRunnerError::new(
                        "textGenerate",
                        "The Cursor SDK runner has no text generation.",
                    )),
                }
            }
            Execute::InProcess(sdk) => run_with_store(sdk, input, scope).await,
        }
        .map_err(|error| AttemptError::Failed(Self::sdk_failure(operation)(error)))?;

        let reply = result.get("result").and_then(Value::as_str);
        let reply = js_trim(reply.unwrap_or_default());
        if result.get("status").and_then(Value::as_str) != Some("finished") || reply.is_empty() {
            let cause =
                result
                    .get("error")
                    .filter(|error| !error.is_null())
                    .map(|error| match error.get("message").and_then(Value::as_str) {
                        Some(message) => message.to_owned(),
                        None => error.to_string(),
                    });
            let detail = cursor_sdk_result_detail(&result);
            return Err(AttemptError::Failed(failure(operation, detail, cause)));
        }
        decode_json_reply(operation, &request.output_schema, "Cursor SDK", reply)
            .map_err(AttemptError::InvalidReply)
    }

    /// `runCursorJson`.
    async fn run_cursor_json(
        self: Arc<Self>,
        request: Request,
    ) -> Result<Value, TextGenerationError> {
        let operation = request.operation;
        let generation = Arc::clone(&self);
        let scoped = async move {
            let mut scope = RequestScope::new(true);
            let result = generation.run_in_scope(&request, &mut scope).await;
            scope.closed().await;
            result
        };
        let Some(auth) = &self.options.auth else {
            return scoped.await;
        };
        let (session, result) = auth
            .with_access(move |session| async move { scoped.await.map(|result| (session, result)) })
            .await
            .map_err(|error| match error.downcast::<TextGenerationError>() {
                Ok(error) => *error,
                Err(error) => Self::unexpected(operation, error.as_ref()),
            })?;
        // Not inside `with_access`, which reads a closed session as a sign-out.
        session.close().await;
        Ok(result)
    }
}

/// `makeCursorTextGeneration`.
pub fn make_cursor_text_generation(options: CursorTextGenerationOptions) -> ProviderTextGeneration {
    let deadline = Arc::new(|| tokio::time::sleep(CURSOR_TIMEOUT).boxed());
    make_with_deadline(options, deadline)
}

fn make_with_deadline(
    options: CursorTextGenerationOptions,
    deadline: DeadlineFn,
) -> ProviderTextGeneration {
    let generation = Arc::new(CursorTextGeneration { options, deadline });
    let run = Arc::new(move |request: Request| {
        Arc::clone(&generation).run_cursor_json(request).boxed() as _
    });
    from_runner(
        without_investigation("Cursor", run),
        Arc::new(GitBranchNames),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use tokio::sync::Notify;

    use super::*;
    use crate::provider_core::server_text_generation_operations::CommitMessageGenerationResult;
    use crate::provider_core::server_text_generation_prompts::CommitMessagePromptInput;
    use crate::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
    use crate::provider_cursor::server_cursor_agent_sdk::{
        CursorAgentSdkOpenInput, CursorAgentSdkSession,
    };
    use crate::provider_options::ModelSelection;

    const REPLY: &str = r#"{"subject":"Add generated commit message","body":"- verify cursor sdk text generation"}"#;
    const NO_SANDBOX: &str = "Local SDK sandboxing was requested, but sandboxing is not supported in this environment. Disable local.sandboxOptions.enabled or remove ~/.cursor/sandbox.json to run without sandboxing.";

    /// The result of a run, or a future for it.
    type Prompt = BoxFuture<'static, Value>;

    /// `cursorSdkMock`: hands out the queued prompts, then `REPLY`.
    #[derive(Default)]
    struct Calls {
        creates: Mutex<Vec<Value>>,
        prompts: Mutex<VecDeque<Prompt>>,
        /// Closes seen when each prompt started.
        prompted: Mutex<Vec<usize>>,
        reject_next_send: Mutex<bool>,
        store_opens: AtomicUsize,
        closes: AtomicUsize,
        cancels: AtomicUsize,
        store_disposals: AtomicUsize,
    }

    #[derive(Clone, Default)]
    struct Sdk(Arc<Calls>);

    struct Store(Arc<Calls>);

    struct Agent {
        calls: Arc<Calls>,
        rejects: bool,
    }

    struct Run {
        calls: Arc<Calls>,
        status: Arc<Mutex<String>>,
    }

    impl CursorTextGenerationSdk for Sdk {
        fn load(&self) -> Result<Arc<dyn TextGenerationAgents>, Value> {
            Ok(Arc::new(self.clone()))
        }

        fn open_store(&self, _: String, _: String) -> SdkFuture<Arc<dyn TextGenerationStore>> {
            self.0.store_opens.fetch_add(1, Ordering::SeqCst);
            let store: Arc<dyn TextGenerationStore> = Arc::new(Store(Arc::clone(&self.0)));
            async { Ok(store) }.boxed()
        }
    }

    impl TextGenerationStore for Store {
        fn dispose(&self) -> SdkFuture<()> {
            self.0.store_disposals.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }.boxed()
        }
    }

    impl TextGenerationAgents for Sdk {
        fn create(
            &self,
            options: Value,
            _store: Arc<dyn TextGenerationStore>,
        ) -> SdkFuture<Arc<dyn TextGenerationAgent>> {
            self.0.creates.lock().unwrap().push(options);
            let agent: Arc<dyn TextGenerationAgent> = Arc::new(Agent {
                rejects: std::mem::take(&mut *self.0.reject_next_send.lock().unwrap()),
                calls: Arc::clone(&self.0),
            });
            async { Ok(agent) }.boxed()
        }
    }

    impl TextGenerationAgent for Agent {
        fn send(&self, _prompt: String) -> SdkFuture<Arc<dyn TextGenerationRun>> {
            if self.rejects {
                return async { Err(json!({ "name": "Error", "message": NO_SANDBOX })) }.boxed();
            }
            let run: Arc<dyn TextGenerationRun> = Arc::new(Run {
                calls: Arc::clone(&self.calls),
                status: Arc::new(Mutex::new("running".to_owned())),
            });
            async { Ok(run) }.boxed()
        }

        fn close(&self) {
            self.calls.closes.fetch_add(1, Ordering::SeqCst);
        }

        fn dispose(&self) -> SdkFuture<()> {
            self.close();
            async { Ok(()) }.boxed()
        }
    }

    impl TextGenerationRun for Run {
        fn status(&self) -> String {
            self.status.lock().unwrap().clone()
        }

        fn wait(&self) -> SdkFuture<Value> {
            let closes = self.calls.closes.load(Ordering::SeqCst);
            self.calls.prompted.lock().unwrap().push(closes);
            let prompt = self.calls.prompts.lock().unwrap().pop_front();
            let status = Arc::clone(&self.status);
            async move {
                let result = match prompt {
                    Some(prompt) => prompt.await,
                    None => finished(REPLY),
                };
                *status.lock().unwrap() = result["status"].as_str().unwrap().to_owned();
                Ok(result)
            }
            .boxed()
        }

        fn cancel(&self) -> SdkFuture<()> {
            self.calls.cancels.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }.boxed()
        }
    }

    fn finished(result: &str) -> Value {
        json!({ "id": "run-cursor-text-generation-test", "status": "finished", "result": result })
    }

    impl Sdk {
        fn answer(self, result: Value) -> Self {
            self.then(async { result }.boxed())
        }

        fn then(self, prompt: Prompt) -> Self {
            self.0.prompts.lock().unwrap().push_back(prompt);
            self
        }

        fn count(&self, counter: impl Fn(&Calls) -> &AtomicUsize) -> usize {
            counter(&self.0).load(Ordering::SeqCst)
        }

        fn creates(&self) -> Vec<Value> {
            self.0.creates.lock().unwrap().clone()
        }

        fn prompts(&self) -> usize {
            self.0.prompted.lock().unwrap().len()
        }
    }

    struct Home(TempDir);

    fn home() -> Home {
        Home(tempfile::tempdir().unwrap())
    }

    fn options(sdk: &Sdk, home: &Home) -> CursorTextGenerationOptions {
        let key = ("CURSOR_API_KEY".to_owned(), "test-cursor-key".to_owned());
        CursorTextGenerationOptions {
            enabled: true,
            environment: Some(HashMap::from([key])),
            resolve_api_key: None,
            auth: None,
            get_models: None,
            get_sdk_models: None,
            sdk_runner: None,
            sdk: Arc::new(sdk.clone()),
            home_directory: home.0.path().to_owned(),
        }
    }

    fn model(name: &str) -> ModelSelection {
        ModelSelection {
            instance_id: "cursor".to_owned(),
            model: name.to_owned(),
            options: None,
        }
    }

    async fn commit(
        generation: &ProviderTextGeneration,
    ) -> Result<CommitMessageGenerationResult, TextGenerationError> {
        let input = CommitMessagePromptInput {
            branch: Some("feature/cursor".to_owned()),
            staged_summary: "M file.ts".to_owned(),
            staged_patch: "diff".to_owned(),
            include_branch: None,
            policy: None,
        };
        generation
            .generate_commit_message("/workspace", &model("auto"), input)
            .await
    }

    async fn title(generation: &ProviderTextGeneration) -> Result<String, TextGenerationError> {
        let input = ThreadTitlePromptInput {
            linked_context: None,
            message: "Fix the reconnect spinner after a resumed session.".to_owned(),
            project_title: None,
            previous_title: None,
            fork_source: None,
            attachments: None,
            instructions: None,
        };
        generation
            .generate_thread_title("/workspace", &model("composer-2"), input)
            .await
            .map(|generated| generated.title)
    }

    // textGeneration.test.ts:91
    #[tokio::test]
    async fn resolves_the_browser_credential_for_every_request_after_an_account_change() {
        let (sdk, home) = (Sdk::default(), home());
        let api_key = Arc::new(Mutex::new("first-browser-key".to_owned()));
        let current = Arc::clone(&api_key);
        let generation = make_cursor_text_generation(CursorTextGenerationOptions {
            environment: Some(HashMap::new()),
            resolve_api_key: Some(Arc::new(move || {
                let key = current.lock().unwrap().clone();
                async { Ok(key) }.boxed()
            })),
            ..options(&sdk, &home)
        });
        commit(&generation).await.unwrap();
        assert_eq!(sdk.creates()[0]["apiKey"], "first-browser-key");
        *api_key.lock().unwrap() = "second-browser-key".to_owned();
        commit(&generation).await.unwrap();
        assert_eq!(sdk.creates()[1]["apiKey"], "second-browser-key");
    }

    // textGeneration.test.ts:118
    #[tokio::test]
    async fn recovers_invalid_output_after_the_sdk_cannot_sandbox() {
        let (sdk, home) = (Sdk::default().answer(finished("Not JSON")), home());
        // The SDK checks sandbox support lazily, so create succeeds and send rejects.
        *sdk.0.reject_next_send.lock().unwrap() = true;
        let generation = make_cursor_text_generation(options(&sdk, &home));
        let generated = commit(&generation).await.unwrap();
        assert_eq!(generated.subject, "Add generated commit message");
        assert_eq!(sdk.prompts(), 2);
        assert_eq!(sdk.count(|calls| &calls.closes), 3);
        let creates = sdk.creates();
        assert_eq!(creates.len(), 3);
        assert_eq!(
            creates[0]["local"]["sandboxOptions"],
            json!({ "enabled": true })
        );
        let local = &creates[1]["local"];
        let cwd = local["cwd"].as_str().unwrap();
        assert_eq!(
            *local,
            json!({
                "cwd": cwd,
                "autoReview": false,
                "sandboxOptions": { "enabled": false },
                "settingSources": [],
                "enableAgentRetries": true,
            })
        );
        let name = Path::new(cwd).file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("t3-cursor-text-"), "{name}");
        assert!(!Path::new(cwd).exists());
    }

    // textGeneration.test.ts:169
    #[tokio::test]
    async fn accepts_json_objects_with_extra_assistant_text_around_them() {
        let noisy = "Sure, here is the JSON:\n```json\n{\n  \"subject\": \"Update README dummy comment with attribution and date\",\n  \"body\": \"\"\n}\n```\nDone.";
        let (sdk, home) = (Sdk::default().answer(finished(noisy)), home());
        let generation = make_cursor_text_generation(options(&sdk, &home));
        let generated = commit(&generation).await.unwrap();
        assert_eq!(
            generated.subject,
            "Update README dummy comment with attribution and date"
        );
        assert_eq!(generated.body, "");
        assert_eq!(sdk.prompts(), 1);
    }

    // textGeneration.test.ts:202 (both cases)
    #[tokio::test]
    async fn retries_an_invalid_reply_with_a_fresh_agent_before_returning_a_commit_message() {
        for invalid in [
            "Add a generated commit message",
            r#"{"subject":"Add generated commit message","body":[]}"#,
        ] {
            let valid = finished(r#"{"subject":"Add generated commit message","body":""}"#);
            let sdk = Sdk::default().answer(finished(invalid)).answer(valid);
            let home = home();
            let generation = make_cursor_text_generation(options(&sdk, &home));
            assert_eq!(
                commit(&generation).await.unwrap(),
                CommitMessageGenerationResult {
                    subject: "Add generated commit message".to_owned(),
                    body: String::new(),
                    branch: None,
                }
            );
            // The first agent is closed before the second prompt starts.
            assert_eq!(*sdk.0.prompted.lock().unwrap(), [0, 1]);
            assert_eq!(sdk.creates().len(), 2);
            assert_eq!(sdk.count(|calls| &calls.closes), 2);
            assert_eq!(sdk.count(|calls| &calls.store_disposals), 1);
        }
    }

    // textGeneration.test.ts:237
    #[tokio::test]
    async fn stops_after_a_second_invalid_reply_and_preserves_the_validation_error() {
        let invalid = finished(r#"{"subject":"Add generated commit message","body":null}"#);
        let sdk = Sdk::default().answer(invalid.clone()).answer(invalid);
        let home = home();
        let failure = commit(&make_cursor_text_generation(options(&sdk, &home)))
            .await
            .unwrap_err();
        assert_eq!(
            failure,
            TextGenerationError {
                operation: "generateCommitMessage".to_owned(),
                detail: "Cursor SDK returned invalid structured output.".to_owned(),
                cause: Some("the reply does not match the output schema".to_owned()),
            }
        );
        assert_eq!(sdk.prompts(), 2);
    }

    // textGeneration.test.ts:264. The deadline is a signal here: one for both attempts.
    #[tokio::test]
    async fn keeps_both_attempts_inside_the_original_deadline_and_cancels_the_pending_retry() {
        assert_eq!(CURSOR_TIMEOUT, Duration::from_secs(180));
        let retry_started = Arc::new(Notify::new());
        let retrying = Arc::clone(&retry_started);
        let sdk = Sdk::default().answer(finished("Not JSON")).then(
            async move {
                retrying.notify_one();
                futures::future::pending().await
            }
            .boxed(),
        );
        let home = home();
        let deadlines = Arc::new(AtomicUsize::new(0));
        let started = Arc::clone(&deadlines);
        let generation = make_with_deadline(
            options(&sdk, &home),
            Arc::new(move || {
                started.fetch_add(1, Ordering::SeqCst);
                let retry_started = Arc::clone(&retry_started);
                async move { retry_started.notified().await }.boxed()
            }),
        );
        let failure = title(&generation).await.unwrap_err();
        assert_eq!(failure.detail, "Cursor SDK request timed out.");
        assert_eq!(deadlines.load(Ordering::SeqCst), 1);
        assert_eq!(sdk.prompts(), 2);
        assert_eq!(sdk.count(|calls| &calls.cancels), 1);
        assert_eq!(sdk.count(|calls| &calls.closes), 2);
        assert_eq!(sdk.count(|calls| &calls.store_disposals), 1);
    }

    // textGeneration.test.ts:303
    #[tokio::test]
    async fn generates_thread_titles_through_cursor_sdk_text_generation() {
        let reply = finished(r#"{"title":"\"Trim reconnect spinner status after resume.\""}"#);
        let (sdk, home) = (Sdk::default().answer(reply), home());
        let generation = make_cursor_text_generation(options(&sdk, &home));
        assert_eq!(
            title(&generation).await.unwrap(),
            "Trim reconnect spinner status after resume."
        );
    }

    // textGeneration.test.ts:330 (all four cases)
    #[tokio::test]
    async fn does_not_retry_an_unsuccessful_or_empty_cursor_sdk_run() {
        let cases = [
            (
                "error",
                Some(("Raw Cursor usage text", "PRO_USER_USAGE_LIMIT")),
                "Cursor usage limit reached. Try again later or choose another text-generation provider.",
            ),
            (
                "error",
                Some(("Raw Cursor backend text", "internal")),
                "Cursor SDK request finished with an error.",
            ),
            ("cancelled", None, "Cursor SDK request was cancelled."),
            ("finished", None, "Cursor SDK returned empty output."),
        ];
        for (status, error, detail) in cases {
            let mut result = finished(if status == "finished" {
                "   "
            } else {
                r#"{"title":"Partial title from a failed run."}"#
            });
            result["status"] = json!(status);
            if let Some((message, code)) = error {
                result["error"] = json!({ "message": message, "code": code });
            }
            let (sdk, home) = (Sdk::default().answer(result), home());
            let failure = title(&make_cursor_text_generation(options(&sdk, &home)))
                .await
                .unwrap_err();
            assert_eq!(failure.operation, "generateThreadTitle");
            assert_eq!(failure.detail, detail);
            assert!(!failure.message().contains("Raw Cursor"));
            assert_eq!(failure.cause.as_deref(), error.map(|(message, _)| message));
            assert_eq!(sdk.count(|calls| &calls.closes), 1);
            assert_eq!(sdk.prompts(), 1);
        }
    }

    // textGeneration.test.ts:375
    #[tokio::test]
    async fn fails_closed_when_ambient_sandbox_policy_can_expand_write_access() {
        let (sdk, home) = (Sdk::default(), home());
        std::fs::create_dir(home.0.path().join(".cursor")).unwrap();
        std::fs::write(home.0.path().join(".cursor/sandbox.json"), "{}").unwrap();
        let failure = title(&make_cursor_text_generation(options(&sdk, &home)))
            .await
            .unwrap_err();
        assert!(failure.detail.contains("custom ~/.cursor/sandbox.json"));
        assert_eq!(sdk.prompts(), 0);
    }

    // textGeneration.test.ts:391
    #[tokio::test]
    async fn requires_cursor_api_key_before_calling_the_sdk() {
        let (sdk, home) = (Sdk::default(), home());
        let generation = make_cursor_text_generation(CursorTextGenerationOptions {
            environment: Some(HashMap::new()),
            ..options(&sdk, &home)
        });
        assert_eq!(
            commit(&generation).await.unwrap_err().detail,
            "Sign in with Cursor or add CURSOR_API_KEY in provider settings."
        );
        assert_eq!(sdk.prompts(), 0);
    }

    #[derive(Default)]
    struct WorkerRunner(AtomicUsize);

    impl CursorAgentSdkRunner for WorkerRunner {
        fn open(
            &self,
            _input: CursorAgentSdkOpenInput,
        ) -> CursorSdkCall<Arc<dyn CursorAgentSdkSession>> {
            panic!("unused")
        }

        fn assert_complete(&self) -> CursorSdkCall<()> {
            async { Ok(()) }.boxed()
        }

        fn text_generate(
            &self,
            _input: CursorAgentSdkTextGenerateInput,
        ) -> Option<CursorSdkCall<Value>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(async { Ok(finished(r#"{"title":"Worker title"}"#)) }.boxed())
        }
    }

    // textGeneration.test.ts:413
    #[tokio::test]
    async fn delegates_to_the_runner_without_loading_the_in_process_sdk() {
        let (sdk, home) = (Sdk::default(), home());
        let runner = Arc::new(WorkerRunner::default());
        let generation = make_cursor_text_generation(CursorTextGenerationOptions {
            sdk_runner: Some(Arc::clone(&runner) as _),
            ..options(&sdk, &home)
        });
        assert_eq!(title(&generation).await.unwrap(), "Worker title");
        assert_eq!(runner.0.load(Ordering::SeqCst), 1);
        assert!(sdk.creates().is_empty());
        assert_eq!(sdk.count(|calls| &calls.store_opens), 0);
    }

    #[tokio::test]
    async fn runs_in_process_for_the_worker_with_its_own_error_methods() {
        let sdk = Sdk::default();
        let input = CursorAgentSdkTextGenerateInput {
            prompt: "title".to_owned(),
            api_key: "key".to_owned(),
            model: json!({ "id": "default" }),
            cwd: "/workspace".to_owned(),
            state_root: "/state".to_owned(),
        };
        let shared: Arc<dyn CursorTextGenerationSdk> = Arc::new(sdk.clone());
        let result = run_cursor_text_generation_in_process(&shared, &input).await;
        assert_eq!(result, Ok(finished(REPLY)));
        assert_eq!(sdk.count(|calls| &calls.store_disposals), 1);
        let error = to_runner_error(Step::Send.method(), &json!({ "message": "no" }));
        assert_eq!(
            worker_text_generation_detail(&error),
            "Cursor SDK request could not be sent."
        );
    }
}
