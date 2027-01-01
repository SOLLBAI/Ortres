//! One Codex app-server and the threads it runs.

mod chores;
mod failures;
mod goals;
mod mcp;
mod requests;
pub(super) mod runtime;
mod stop;
pub(super) mod threads;

pub(super) use mcp::is_thread_not_found;

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::FutureExt as _;
use futures::StreamExt as _;
use jiff::tz::TimeZone;
use ortres_orchestration::attachment_claims::{ChatAttachment, resolve_attachment_path};
use ortres_provider::claude_model_catalog::ServerProviderModel;
use ortres_provider::codex_app_server::client::CodexAppServerClient;
use ortres_provider::codex_app_server::errors::{CodexAppServerError, CodexAppServerRequestError};
use ortres_provider::codex_app_server::protocol::OnResult;
use ortres_provider::codex_developer_instructions::T3CodeToolAvailability;
use ortres_provider::codex_tool_output::codex_skill_mention_text;
use ortres_provider::provider_adapter_error::{
    ProviderAdapterFailureReason, ProviderAdapterV2Error,
};
use ortres_provider::provider_adapter_input::{
    PromptSuggestionsFlag, ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2OpenSessionInput,
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2RuntimePolicy, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage, resume_turn_input,
};
use ortres_provider::provider_core::server_id_allocator::is_delegated_task_thread;
use ortres_provider::provider_core::server_library_assets::{
    LibraryMcpSelection, read_library_mcp_selection,
};
use ortres_provider::provider_core::server_mcp_scope::MarketplaceMcpSessionScope;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ApplyModelSelectionInput, ProviderAdapterV2ApplyThreadTitleInput,
    ProviderAdapterV2EventStream, ProviderAdapterV2InjectHistoryInput,
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2UnloadThreadInput,
};
use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthScope;
use ortres_provider::provider_core::server_snapshot::ProviderUsageLimitsReport;
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::server_adapter_prompt_resolution::base64_encode;
use ortres_provider::server_attachment_prompt::{
    is_provider_native_image_attachment, provider_message_text_with_attachment_paths,
};
use ortres_provider::server_handoff_budget::history_response_items;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use tokio::sync::{RwLock, mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout};

use super::params::{
    self, CodexThreadRuntimeInput, CodexTurnStartInput, build_codex_turn_start_params,
    codex_client_capabilities, codex_cyber_access, codex_reasoning_effort,
    codex_stdio_mcp_server_names, codex_thread_runtime_params, native_ref, native_thread_id_of,
    provider_thread_from_codex_thread,
};
use super::state::{EventResult, State};
use super::{CODEX_PROVIDER, CodexAdapterV2Options, CodexFailure, codex_timestamp, now_iso};
use crate::codex_model_options::get_codex_service_tier_option_value;
use crate::preview::port_scanner::discovery::{AgentCommandStopWatcher, CommandStop, Registration};
use crate::provider::codex_app_server_client_factory::CodexAppServerSession;
use crate::provider::codex_provider::{build_codex_initialize_params, user_agent_version};
use crate::provider::document_text::resolve_extracted_text_path;
use crate::provider::provider_compatibility::broken_runtime_error;
use goals::ResumedRoot;

/// `CODEX_INITIALIZE_TIMEOUT`.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
/// `CODEX_APP_SERVER_REQUEST_DEADLINE`.
const REQUEST_DEADLINE: Duration = Duration::from_secs(2 * 60);
const RENAME_TIMEOUT: Duration = Duration::from_secs(10);
const THREAD_CLOSING_TIMEOUT: Duration = Duration::from_secs(10);
/// How often `awaitRegisteredTurn` lets other tasks run before it gives up.
const REGISTERED_TURN_ATTEMPTS: usize = 1_000;
/// `CODEX_COMMAND_ITEM_ENV`: names the native item in the environment of its command.
const COMMAND_ITEM_VARIABLE: &str = "CODEX_TOOL_CALL_ID";
/// `CODEX_THREAD_IN_USE_MESSAGE`.
const THREAD_IN_USE_MESSAGE: &str = "This conversation is open in another Codex client, such as the Codex app, the Codex CLI, or an IDE extension. Codex lets one client write to a conversation at a time. Quit that client, then send your message again.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn request_error(failure: &CodexFailure) -> Option<&CodexAppServerRequestError> {
    match failure {
        CodexFailure::AppServer(CodexAppServerError::Request(error)) => Some(error),
        _ => None,
    }
}

fn has_code(error: &CodexAppServerRequestError, code: i64) -> bool {
    error.code.as_i64() == Some(code)
}

/// `isCodexActiveWriterError`.
fn is_active_writer_error(failure: &CodexFailure) -> bool {
    request_error(failure).is_some_and(|error| {
        has_code(error, -32600) && error.error_message.contains("already has an active writer")
    })
}

fn protocol_error(detail: String) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: CODEX_PROVIDER.to_owned(),
        detail,
        reason: None,
        payload: None,
        cause: None,
    }
}

fn protocol_error_with_cause(detail: String, failure: CodexFailure) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: CODEX_PROVIDER.to_owned(),
        detail,
        reason: None,
        payload: None,
        cause: Some(failure.into_cause()),
    }
}

/// `String(providerThread.id)`.
fn provider_thread_id(provider_thread: &Value) -> String {
    provider_thread["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// `getNativeThreadId`.
fn require_native_thread_id(provider_thread: &Value) -> Result<&str, ProviderAdapterV2Error> {
    native_thread_id_of(provider_thread).ok_or_else(|| {
        protocol_error(format!(
            "Provider thread {} is missing a native Codex thread id.",
            provider_thread_id(provider_thread)
        ))
    })
}

fn turn_start_error(
    input: &ProviderAdapterV2TurnInput,
    failure: CodexFailure,
) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::TurnStart {
        driver: CODEX_PROVIDER.to_owned(),
        thread_id: input.thread_id.clone(),
        provider_thread_id: provider_thread_id(&input.provider_thread),
        run_id: input.run_id.clone(),
        cause: Some(failure.into_cause()),
        refused_before_prompt: None,
    }
}

/// Learns of the commands the user stops without stopping their turn.
fn command_stop_watcher(session: &Weak<CodexSession>) -> AgentCommandStopWatcher {
    let session = Weak::clone(session);
    AgentCommandStopWatcher {
        variable: COMMAND_ITEM_VARIABLE.to_owned(),
        on_event: Arc::new(move |event, item_id| {
            if let Some(session) = session.upgrade() {
                let abandoned = event == CommandStop::Abandoned;
                session.state().user_stops_command(&item_id, abandoned);
            }
            futures::future::ready(()).boxed()
        }),
    }
}

/// Completes when the session closes or goes.
async fn closed(mut closed: watch::Receiver<bool>) {
    let _ = closed.wait_for(|closed| *closed).await;
}

/// The runtime that `openSession` returns.
pub struct CodexSession {
    this: Weak<CodexSession>,
    options: Arc<CodexAdapterV2Options>,
    prompt_suggestions: Option<PromptSuggestionsFlag>,
    provider_session_id: String,
    /// Empty once the session is closed.
    app_server: Arc<RwLock<Option<CodexAppServerSession>>>,
    /// Stops the calls in flight, which hold `app_server`.
    closed: watch::Sender<bool>,
    /// Holds what `resolveRuntime` acquired.
    scope: ProviderAuthScope,
    /// Codex rejects a second initialize on the shared app-server.
    initialize_permit: tokio::sync::Mutex<()>,
    events: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<EventResult>>>,
    started: Instant,
    state: Mutex<State>,
    /// Whether a task waits for the next flush of streamed text.
    flush_scheduled: Mutex<bool>,
    /// `watchCommandStops`, for as long as the session lives.
    command_stops: Option<Registration>,
}

impl Drop for CodexSession {
    fn drop(&mut self) {
        if let Ok(runtime) = Handle::try_current() {
            let scope = self.scope.clone();
            runtime.spawn(async move { scope.close().await });
        }
    }
}

/// A turn that `turn/start` was sent for; dropping it forgets the turn, so that a late
/// `turn/started` is not adopted after a failed or abandoned start.
struct PendingTurn<'a> {
    session: &'a CodexSession,
    native_thread_id: &'a str,
    input: &'a Arc<ProviderAdapterV2TurnInput>,
}

impl Drop for PendingTurn<'_> {
    fn drop(&mut self) {
        self.session
            .state()
            .take_pending_root_turn(self.native_thread_id, self.input);
    }
}

/// `reportingResume`: the phase ends however the resume does.
struct ReportedResume<'a> {
    session: &'a CodexSession,
    app_thread_id: &'a str,
}

impl<'a> ReportedResume<'a> {
    fn start(session: &'a CodexSession, app_thread_id: &'a str) -> Self {
        session.state().resume_started(app_thread_id);
        Self {
            session,
            app_thread_id,
        }
    }
}

impl Drop for ReportedResume<'_> {
    fn drop(&mut self) {
        self.session.state().resume_ended(self.app_thread_id);
    }
}

impl CodexSession {
    pub(super) fn start(
        options: Arc<CodexAdapterV2Options>,
        app_server: CodexAppServerSession,
        scope: ProviderAuthScope,
        time_zone: TimeZone,
        capabilities: &Value,
        input: &ProviderAdapterV2OpenSessionInput,
    ) -> Arc<Self> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (chores, received_chores) = mpsc::unbounded_channel();
        let record = params::provider_session(
            &input.provider_session_id,
            &options.instance_id,
            capabilities,
            input.runtime_policy.cwd.as_deref(),
            &input.model_selection.model,
            &now_iso(),
        );
        let session = Arc::new_cyclic(|session| {
            handle_notifications(&app_server.client, session);
            requests::handle_requests(&app_server.client, session);
            let command_stops = options
                .watch_command_stops
                .as_ref()
                .map(|watch| watch(command_stop_watcher(session)));
            let state = State::new(sender, chores, &options, time_zone, record);
            Self {
                this: Weak::clone(session),
                prompt_suggestions: input.prompt_suggestions.clone(),
                options,
                provider_session_id: input.provider_session_id.clone(),
                app_server: Arc::new(RwLock::new(Some(app_server))),
                closed: watch::Sender::new(false),
                scope,
                initialize_permit: tokio::sync::Mutex::new(()),
                events: Arc::new(tokio::sync::Mutex::new(receiver)),
                started: Instant::now(),
                state: Mutex::new(state),
                flush_scheduled: Mutex::new(false),
                command_stops,
            }
        });
        tokio::spawn(retire_at_termination(
            Arc::downgrade(&session),
            Arc::clone(&session.app_server),
            session.closed.subscribe(),
        ));
        tokio::spawn(chores::run_chores(
            Arc::downgrade(&session),
            received_chores,
            session.closed.subscribe(),
        ));
        session
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub fn instance_id(&self) -> &str {
        &self.options.instance_id
    }

    pub fn provider_session_id(&self) -> &str {
        &self.provider_session_id
    }

    /// `providerSession`: turn start republishes this record, so it carries the startup phase.
    pub fn provider_session(&self) -> Value {
        self.state().provider_session()
    }

    /// `events`. Every stream takes from the same queue, as in Node.
    pub fn events(&self) -> ProviderAdapterV2EventStream {
        futures::stream::unfold(Arc::clone(&self.events), |events| async move {
            let event = events.lock().await.recv().await?;
            Some((event, events))
        })
        .boxed()
    }

    pub fn can_reuse_context_usage(
        &self,
        previous: &ModelSelection,
        next: &ModelSelection,
    ) -> bool {
        params::can_reuse_codex_context_usage(previous, next)
    }

    pub fn normalize_thread_load_model_selection(
        &self,
        selection: ModelSelection,
    ) -> ModelSelection {
        params::normalize_codex_thread_load_model_selection(selection)
    }

    /// Closing the session's scope: the calls in flight stop, the app-server ends, then what the
    /// managed runtime acquired is released.
    pub async fn close(&self) {
        self.closed.send_replace(true);
        self.state().close();
        let app_server = self.app_server.write().await.take();
        if let Some(app_server) = app_server {
            app_server.close().await;
        }
        self.scope.close().await;
    }

    async fn request(&self, method: &str, params: &Value) -> Result<Value, CodexFailure> {
        self.request_then(method, params, Box::new(|_| {})).await
    }

    /// [`Self::request`], with something to do on the result before Codex's next notification is
    /// handled.
    async fn request_then(
        &self,
        method: &str,
        params: &Value,
        on_result: OnResult,
    ) -> Result<Value, CodexFailure> {
        let app_server = self.app_server.read().await;
        let Some(app_server) = app_server.as_ref() else {
            return Err(CodexAppServerError::InputStreamEnded.into());
        };
        let client = &app_server.client;
        tokio::select! {
            answer = client.request_then(method, Some(params), on_result) => Ok(answer?.unwrap_or_default()),
            () = closed(self.closed.subscribe()) => Err(CodexAppServerError::InputStreamEnded.into()),
        }
    }

    async fn notify(&self, method: &str) -> Result<(), CodexFailure> {
        match self.app_server.read().await.as_ref() {
            Some(app_server) => Ok(app_server.client.notify(method, None).await?),
            None => Err(CodexAppServerError::InputStreamEnded.into()),
        }
    }

    fn event_stream_error(&self, cause: Box<Value>) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::EventStream {
            driver: CODEX_PROVIDER.to_owned(),
            provider_session_id: self.provider_session_id.clone(),
            detached_thread_id: None,
            raised_by_t3: None,
            cause: Some(cause),
        }
    }

    /// `retireAppServer`: failing the event stream makes the session manager release this
    /// app-server; it takes no work while the buffered events drain.
    fn retire(&self, cause: Box<Value>) {
        let error = self.event_stream_error(cause);
        let mut state = self.state();
        state.retired = true;
        state.fail_events(error);
    }

    /// `rejectIfRetired`.
    fn reject_if_retired(&self) -> Result<(), CodexFailure> {
        if self.state().retired {
            return Err(CodexFailure::Retired);
        }
        Ok(())
    }

    /// `withAppServerDeadline`. The outcome of an unanswered request is unknown, so it fails
    /// rather than retries.
    async fn with_deadline<T>(
        &self,
        method: &'static str,
        work: impl Future<Output = Result<T, CodexFailure>>,
    ) -> Result<T, CodexFailure> {
        match timeout(REQUEST_DEADLINE, work).await {
            Ok(result) => result,
            Err(_) => {
                let failure = CodexFailure::Unresponsive(method);
                self.retire(failure.clone().into_cause());
                Err(failure)
            }
        }
    }

    /// `ensureInitialized`. A caller can be dropped at any wait; the next one then asks again.
    pub(super) async fn ensure_initialized(&self) -> Result<(), CodexFailure> {
        let _permit = self.initialize_permit.lock().await;
        {
            let state = self.state();
            if state.initialized {
                return Ok(());
            }
            if let Some(timed_out) = &state.initialize_timeout {
                return Err(timed_out.clone().into());
            }
        }
        let params = json!({
            "clientInfo": build_codex_initialize_params()["clientInfo"],
            "capabilities": codex_client_capabilities(),
        });
        let answer = match timeout(INITIALIZE_TIMEOUT, self.request("initialize", &params)).await {
            Ok(Ok(answer)) => answer,
            // Interruption can leave Codex initialized before the local flag is set.
            Ok(Err(failure))
                if request_error(&failure).is_some_and(|error| {
                    has_code(error, -32600) && error.error_message == "Already initialized"
                }) =>
            {
                Value::Null
            }
            Ok(Err(failure)) => return Err(failure),
            // A hung app-server never answers, and every thread on this shared session waits
            // behind the permit. Failing the event stream retires the session, so the next turn
            // spawns a fresh app-server.
            Err(_) => {
                let error = self.event_stream_error(Box::new(json!(
                    "Codex app-server did not answer initialize within 30 seconds."
                )));
                let mut state = self.state();
                state.initialize_timeout = Some(error.clone());
                state.fail_events(error.clone());
                return Err(error.into());
            }
        };
        if let Some(version) = answer["userAgent"].as_str().and_then(user_agent_version) {
            let advisory = match &self.options.compatibility {
                None => None,
                Some(check) => check(version.clone()).await.map_err(CodexFailure::Setup)?,
            };
            if let Some(refused) = broken_runtime_error(
                &self.options.instance_id,
                "Codex",
                &version,
                advisory.as_ref(),
                None,
            ) {
                return Err(CodexFailure::Setup(refused));
            }
        }
        self.notify("initialized").await?;
        self.state().initialized = true;
        Ok(())
    }

    /// `readStdioMcpServers`, per thread: a workspace's project config can add its own servers.
    async fn read_stdio_mcp_servers(&self, cwd: Option<&str>) -> Result<Vec<String>, CodexFailure> {
        let mut params = Map::new();
        if let Some(cwd) = cwd {
            params.insert("cwd".to_owned(), json!(cwd));
        }
        params.insert("includeLayers".to_owned(), json!(false));
        let params = Value::Object(params);
        self.with_deadline("config/read", async {
            let read = async {
                self.ensure_initialized().await?;
                self.request("config/read", &params).await
            };
            Ok(match read.await {
                Ok(answer) => codex_stdio_mcp_server_names(&answer["config"]["mcp_servers"]),
                Err(_) => {
                    tracing::debug!("Codex config read failed.");
                    Vec::new()
                }
            })
        })
        .await
    }

    async fn models(&self) -> Vec<ServerProviderModel> {
        match &self.options.models {
            Some(models) => models().await,
            None => Vec::new(),
        }
    }

    /// `codexThreadRuntimeParams` with what is read per thread: the MCP session, the user's stdio
    /// servers, and the MCP library filtered to the thread's project and agent.
    async fn thread_runtime_params(
        &self,
        app_thread_id: Option<&str>,
        model_selection: Option<&ModelSelection>,
        runtime_policy: Option<&ProviderAdapterV2RuntimePolicy>,
    ) -> Result<Map<String, Value>, CodexFailure> {
        let mcp_session = app_thread_id.and_then(|id| self.options.mcp_sessions.read(id));
        let cwd = runtime_policy.and_then(|policy| policy.cwd.as_deref());
        let stdio_mcp_servers = self.read_stdio_mcp_servers(cwd).await?;
        let scope = mcp_session
            .as_ref()
            .map(|session| MarketplaceMcpSessionScope {
                project_id: session.project_id.clone(),
                provider_instance_id: Some(session.provider_instance_id.clone()),
                agent_profile_id: session.agent_profile_id.clone(),
            });
        let library: LibraryMcpSelection =
            read_library_mcp_selection(&self.options.base_dir, scope.as_ref()).await;
        let reasoning_effort = match model_selection {
            Some(selection) => codex_reasoning_effort(&self.models().await, selection),
            None => None,
        };
        Ok(codex_thread_runtime_params(&CodexThreadRuntimeInput {
            thread_id: app_thread_id,
            mcp_session: mcp_session.as_ref(),
            stdio_mcp_servers: &stdio_mcp_servers,
            library: &library,
            model_selection,
            reasoning_effort: reasoning_effort.as_deref(),
            runtime_policy,
        }))
    }

    /// `ensureThread`.
    pub async fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> Result<Value, ProviderAdapterV2Error> {
        self.with_deadline("thread/start", async {
            self.reject_if_retired()?;
            self.ensure_initialized().await?;
            let mut params = self
                .thread_runtime_params(
                    Some(&input.thread_id),
                    Some(&input.model_selection),
                    Some(&input.runtime_policy),
                )
                .await?;
            // Codex tags the child's MCP calls with thread_source "subagent".
            if is_delegated_task_thread(&input.thread_id) {
                params.insert("threadSource".to_owned(), json!("subagent"));
            }
            let answer = self.request("thread/start", &Value::Object(params)).await?;
            let provider_thread = provider_thread_from_codex_thread(
                &input.thread_id,
                &self.provider_session_id,
                &self.options.instance_id,
                &answer["thread"],
            )
            .ok_or(CodexFailure::InvalidResponse("thread/start"))?;
            if let Some(native_thread_id) = native_thread_id_of(&provider_thread) {
                self.state()
                    .thread_started(native_thread_id, &input.thread_id);
            }
            Ok(provider_thread)
        })
        .await
        .map_err(|failure| ProviderAdapterV2Error::EnsureThread {
            driver: CODEX_PROVIDER.to_owned(),
            thread_id: input.thread_id.clone(),
            cause: Some(failure.into_cause()),
        })
    }

    /// `resumeNativeThread`. Codex refuses to resume a session archived elsewhere until it is
    /// unarchived, and one it is still unloading after `thread/unsubscribe` until it emits
    /// `thread/closed`.
    async fn resume_native_thread(
        &self,
        native_thread_id: &str,
        params: &Value,
    ) -> Result<Value, CodexFailure> {
        let failure = match self.request("thread/resume", params).await {
            Ok(answer) => return Ok(answer),
            Err(failure) => failure,
        };
        let Some(error) = request_error(&failure) else {
            return Err(failure);
        };
        if params::is_archived_message(&error.error_message) {
            self.request("thread/unarchive", &json!({ "threadId": native_thread_id }))
                .await?;
        } else if params::is_closing_message(&error.error_message) {
            let closing = self.state().thread_closing(native_thread_id);
            if let Some(closing) = closing {
                let _ = timeout(THREAD_CLOSING_TIMEOUT, closed(closing)).await;
            }
        } else {
            return Err(failure);
        }
        self.request("thread/resume", params).await
    }

    /// `resumeThread`.
    pub async fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> Result<Value, ProviderAdapterV2Error> {
        self.resume_thread_unmapped(&input)
            .await
            .map_err(|failure| {
                let provider_thread_id = provider_thread_id(&input.provider_thread);
                if is_active_writer_error(&failure) {
                    return ProviderAdapterV2Error::ThreadInUse {
                        driver: CODEX_PROVIDER.to_owned(),
                        provider_thread_id,
                        detail: THREAD_IN_USE_MESSAGE.to_owned(),
                        cause: failure.into_cause(),
                    };
                }
                ProviderAdapterV2Error::ResumeThread {
                    driver: CODEX_PROVIDER.to_owned(),
                    provider_session_id: self.provider_session_id.clone(),
                    provider_thread_id,
                    cause: Some(failure.into_cause()),
                }
            })
    }

    async fn resume_thread_unmapped(
        &self,
        input: &ProviderAdapterV2ResumeThreadInput,
    ) -> Result<Value, CodexFailure> {
        self.reject_if_retired()?;
        let native_thread_id = require_native_thread_id(&input.provider_thread)?;
        let app_thread_id = input
            .thread_id
            .as_deref()
            .or_else(|| input.provider_thread["appThreadId"].as_str());
        if let Some(app_thread_id) = app_thread_id {
            self.state().set_app_thread(native_thread_id, app_thread_id);
        }
        let mut params = Map::new();
        params.insert("threadId".to_owned(), json!(native_thread_id));
        params.insert("excludeTurns".to_owned(), json!(true));
        params.extend(
            self.thread_runtime_params(
                app_thread_id,
                input.model_selection.as_ref(),
                input.runtime_policy.as_ref(),
            )
            .await?,
        );
        let params = Value::Object(params);
        let root = ResumedRoot::expect(self, native_thread_id, &input.provider_thread);
        let answer = self
            .with_deadline("thread/resume", async {
                self.ensure_initialized().await?;
                let _reported = app_thread_id.map(|id| ReportedResume::start(self, id));
                self.resume_native_thread(native_thread_id, &params).await
            })
            .await?;
        let thread = &answer["thread"];
        let (Some(resumed_id), true) = (thread["id"].as_str(), thread["updatedAt"].is_number())
        else {
            return Err(CodexFailure::InvalidResponse("thread/resume"));
        };
        let mut resumed = input.provider_thread.clone();
        resumed["providerSessionId"] = json!(self.provider_session_id);
        resumed["providerInstanceId"] = json!(self.options.instance_id);
        resumed["status"] = json!("idle");
        resumed["nativeThreadRef"] = native_ref(resumed_id);
        resumed["updatedAt"] = json!(codex_timestamp(&thread["updatedAt"]));
        Ok(root.resumed(resumed))
    }

    /// `injectHistory`: false when this Codex has no way to take history.
    pub async fn inject_history(
        &self,
        input: ProviderAdapterV2InjectHistoryInput,
    ) -> Result<bool, ProviderAdapterV2Error> {
        let injected = async {
            let params = json!({
                "threadId": require_native_thread_id(&input.provider_thread)?,
                "items": history_response_items(&input.messages, &input.context),
            });
            self.request("thread/inject_items", &params).await
        };
        match injected.await {
            Ok(_) => Ok(true),
            // Only unknown-method errors precede the history mutation. Transport or payload
            // errors leave delivery ambiguous.
            Err(failure)
                if request_error(&failure).is_some_and(|error| has_code(error, -32601)) =>
            {
                Ok(false)
            }
            Err(failure) => Err(protocol_error_with_cause(
                "Failed to inject historical context".to_owned(),
                failure,
            )),
        }
    }

    /// `applyThreadName`. `codex resume` and the Codex app list the native name. A failed rename,
    /// including on a Codex without thread/name/set, is forgotten so the next turn sends it again.
    async fn apply_thread_name(&self, native_thread_id: &str, name: &str) {
        let applied = self
            .state()
            .applied_thread_names
            .get(native_thread_id)
            .is_some_and(|applied| applied == name);
        if applied {
            return;
        }
        let params = json!({ "threadId": native_thread_id, "name": name });
        let renamed = timeout(RENAME_TIMEOUT, self.request("thread/name/set", &params)).await;
        let mut state = self.state();
        if matches!(renamed, Ok(Ok(_))) {
            state
                .applied_thread_names
                .insert(native_thread_id.to_owned(), name.to_owned());
        } else {
            state.applied_thread_names.remove(native_thread_id);
        }
    }

    /// `applyThreadTitle`.
    pub async fn apply_thread_title(&self, input: ProviderAdapterV2ApplyThreadTitleInput) {
        if let Some(native_thread_id) = native_thread_id_of(&input.provider_thread) {
            self.apply_thread_name(native_thread_id, &input.title).await;
        }
    }

    /// `applyServiceTier`: `turn/steer` carries no settings, and the turns Codex starts by itself
    /// reuse the thread's.
    async fn apply_service_tier(
        &self,
        native_thread_id: &str,
        model_selection: Option<&ModelSelection>,
    ) {
        if self.options.resolve_runtime.is_some() {
            return;
        }
        let selection = model_selection.and_then(|selection| serde_json::to_value(selection).ok());
        let Some(service_tier) = get_codex_service_tier_option_value(selection.as_ref()) else {
            return;
        };
        let params = json!({ "threadId": native_thread_id, "serviceTier": service_tier });
        match self.request("thread/settings/update", &params).await {
            Ok(_) => self
                .state()
                .service_tier_applied(native_thread_id, &service_tier),
            Err(failure) => {
                tracing::warn!(cause = %failure.into_cause(), "Codex did not take a new service tier.");
            }
        }
    }

    /// `applyModelSelection`.
    pub async fn apply_model_selection(&self, input: ProviderAdapterV2ApplyModelSelectionInput) {
        if let Some(native_thread_id) = native_thread_id_of(&input.provider_thread) {
            self.apply_service_tier(native_thread_id, Some(&input.model_selection))
                .await;
        }
    }

    /// `steerTurn`.
    pub async fn steer_turn(
        &self,
        input: ProviderAdapterV2SteerInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        self.steer_turn_unmapped(&input)
            .await
            .map_err(|failure| ProviderAdapterV2Error::SteerRun {
                driver: CODEX_PROVIDER.to_owned(),
                provider_thread_id: provider_thread_id(&input.provider_thread),
                provider_turn_id: input.provider_turn_id.clone(),
                cause: Some(failure.into_cause()),
            })
    }

    async fn steer_turn_unmapped(
        &self,
        input: &ProviderAdapterV2SteerInput,
    ) -> Result<(), CodexFailure> {
        let native_thread_id = require_native_thread_id(&input.provider_thread)?;
        let (latest_turn_id, held) = {
            let state = self.state();
            let latest = state.latest_run_turn_id(&input.provider_turn_id);
            let held = state.held_run(native_thread_id, &latest);
            (latest, held)
        };
        // Between two turns of a goal there is nothing to steer until the next one starts.
        let continued = match held {
            Some(mut next) => next
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|next| next.clone()),
            None => None,
        };
        let not_active = || {
            protocol_error(format!(
                "Provider turn {} is not active and cannot be steered.",
                input.provider_turn_id
            ))
        };
        let mut provider_turn_id = continued.unwrap_or(latest_turn_id);
        loop {
            let next = self
                .state()
                .next_attempt(native_thread_id, &provider_turn_id);
            let Some(next) = next else {
                break;
            };
            provider_turn_id = next.wait().await.ok_or_else(not_active)?;
        }
        let native_turn_id = self
            .state()
            .native_turn_of(&provider_turn_id)
            .ok_or_else(not_active)?;
        self.apply_service_tier(native_thread_id, input.model_selection.as_ref())
            .await;
        let codex_input = self.to_codex_input(&input.message).await?;
        // `turn/steer` takes no additional context, so notes the thread has not been sent go as
        // quoted user input.
        let notes = input.app_context.as_deref().unwrap_or_default();
        let unsent = self.state().unsent_notes(native_thread_id, notes);
        let mut items: Vec<Value> = unsent
            .iter()
            .map(|note| {
                let text = format!("<external_{0}>{1}</external_{0}>", note.key, note.text);
                json!({ "type": "text", "text": text })
            })
            .collect();
        items.extend(codex_input);
        let params = json!({
            "expectedTurnId": native_turn_id,
            "input": items,
            "threadId": native_thread_id,
        });
        self.request("turn/steer", &params).await?;
        self.state().notes_sent(native_thread_id, &unsent);
        Ok(())
    }

    /// `compactThread`.
    pub async fn compact_thread(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let input = Arc::new(input);
        let compact = async {
            let native_thread_id = require_native_thread_id(&input.provider_thread)?;
            let pending = PendingTurn {
                session: self,
                native_thread_id,
                input: &input,
            };
            self.state()
                .set_pending_root_turn(native_thread_id, Arc::clone(&input));
            let params = json!({ "threadId": native_thread_id });
            self.request("thread/compact/start", &params).await?;
            // Codex names the turn only in `turn/started`, which may still come.
            std::mem::forget(pending);
            Ok::<(), CodexFailure>(())
        };
        compact
            .await
            .map_err(|failure| turn_start_error(&input, failure))
    }

    /// `startTurn`.
    pub async fn start_turn(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let input = Arc::new(input);
        self.start_turn_unmapped(&input)
            .await
            .map_err(|failure| turn_start_error(&input, failure))
    }

    /// `resumeTurn`.
    pub async fn resume_turn(
        &self,
        input: ProviderAdapterV2ResumeTurnInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        self.start_turn(resume_turn_input(input)).await
    }

    async fn start_turn_unmapped(
        &self,
        input: &Arc<ProviderAdapterV2TurnInput>,
    ) -> Result<(), CodexFailure> {
        let continuation =
            input.restart_continuation_of_run_id.is_some() || input.resume == Some(true);
        if !continuation && self.start_goal_turn(input).await? {
            return Ok(());
        }
        self.reject_if_retired()?;
        if let (Some(native_thread_id), Some(title)) = (
            native_thread_id_of(&input.provider_thread),
            input.app_thread["title"].as_str(),
        ) {
            self.apply_thread_name(native_thread_id, title).await;
        }
        let codex_input = if continuation {
            Vec::new()
        } else {
            self.to_codex_input(&input.message).await?
        };
        self.start_native_turn(input, &codex_input).await
    }

    /// `toCodexInput`.
    async fn to_codex_input(
        &self,
        message: &ProviderAdapterV2TurnMessage,
    ) -> Result<Vec<Value>, ProviderAdapterV2Error> {
        let attachment_path = |attachment: &Value| {
            let attachment: ChatAttachment = serde_json::from_value(attachment.clone()).ok()?;
            resolve_attachment_path(&self.options.attachments_dir, &attachment)
        };
        let mut items = Vec::new();
        let text = provider_message_text_with_attachment_paths(
            &codex_skill_mention_text(&message.text),
            &message.attachments,
            &attachment_path,
            // The resolver only reads file metadata, so it finishes on its first poll.
            Some(&|path| resolve_extracted_text_path(path).now_or_never().flatten()),
        );
        if !text.is_empty() {
            items.push(json!({ "type": "text", "text": text }));
        }
        for attachment in message
            .attachments
            .iter()
            .filter(|attachment| is_provider_native_image_attachment(attachment))
        {
            let id = attachment["id"].as_str().unwrap_or_default();
            let path = attachment_path(attachment)
                .ok_or_else(|| protocol_error(format!("Invalid attachment id '{id}'")))?;
            let bytes =
                tokio::fs::read(&path)
                    .await
                    .map_err(|error| ProviderAdapterV2Error::Protocol {
                        driver: CODEX_PROVIDER.to_owned(),
                        detail: format!("Failed to read attachment '{id}'."),
                        reason: Some(ProviderAdapterFailureReason::AttachmentUnreadable),
                        payload: Some(Box::new(json!({ "message": error.to_string() }))),
                        cause: None,
                    })?;
            let mime_type = attachment["mimeType"].as_str().unwrap_or_default();
            items.push(json!({
                "type": "image",
                "url": format!("data:{mime_type};base64,{}", base64_encode(&bytes)),
            }));
        }
        if items.is_empty() {
            return Err(protocol_error(
                "Turn requires non-empty text or attachments.".to_owned(),
            ));
        }
        Ok(items)
    }

    /// `startNativeTurn`.
    async fn start_native_turn(
        &self,
        input: &Arc<ProviderAdapterV2TurnInput>,
        codex_input: &[Value],
    ) -> Result<(), CodexFailure> {
        let native_thread_id = require_native_thread_id(&input.provider_thread)?;
        self.state()
            .ensure_app_thread(native_thread_id, &input.thread_id);
        let t3_mcp = self
            .options
            .mcp_sessions
            .read(&input.thread_id)
            .map(|session| T3CodeToolAvailability {
                browser: session.browser_tools_available,
                device: session
                    .capabilities
                    .is_some_and(|capabilities| capabilities.contains("device")),
            });
        let models = self.models().await;
        let config_params = json!({ "cwd": input.runtime_policy.cwd, "includeLayers": false });
        let configured_reasoning_summary = self
            .with_deadline("config/read", async {
                Ok(match self.request("config/read", &config_params).await {
                    Ok(answer) => params::configured_reasoning_summary(&answer),
                    Err(_) => {
                        tracing::debug!("Codex config read failed.");
                        None
                    }
                })
            })
            .await?;
        let cyber_access = codex_cyber_access(&models, &input.model_selection.model);
        let params = build_codex_turn_start_params(&CodexTurnStartInput {
            native_thread_id,
            codex_input,
            runtime_policy: &input.runtime_policy,
            model_selection: &input.model_selection,
            models: &models,
            t3_mcp,
            omit_service_tier: self.options.resolve_runtime.is_some(),
            app_context: input.app_context.as_deref().unwrap_or_default(),
            cyber_access: cyber_access.as_ref(),
            configured_reasoning_summary: configured_reasoning_summary.as_ref(),
        })?;

        let pending = PendingTurn {
            session: self,
            native_thread_id,
            input,
        };
        // Completion can remove the old context while turn/start is in flight.
        let previous_attempts = {
            let mut state = self.state();
            state.set_pending_root_turn(native_thread_id, Arc::clone(input));
            state.set_additional_context(native_thread_id, params.get("additionalContext"));
            state.attempts()
        };
        let answer = self
            .with_deadline("turn/start", self.request("turn/start", &params))
            .await?;
        let turn = &answer["turn"];
        let native_turn_id = turn["id"]
            .as_str()
            .ok_or(CodexFailure::InvalidResponse("turn/start"))?;
        {
            let mut state = self.state();
            let attempt = previous_attempts
                .get(native_turn_id)
                .cloned()
                .or_else(|| state.attempts().remove(native_turn_id));
            if attempt.is_some_and(|attempt| attempt != input.attempt_id) {
                return Err(protocol_error(
                    "Codex returned a turn belonging to an earlier run. Stop the existing turn before retrying this message.".to_owned(),
                )
                .into());
            }
            // A turn/started notification may have registered and completed this turn already.
            if state.take_pending_root_turn(native_thread_id, input) {
                state.register_root_turn(
                    Arc::clone(input),
                    native_turn_id,
                    codex_timestamp(&turn["startedAt"]),
                    turn.get("startedAt").is_some_and(Value::is_null),
                );
            }
        }
        drop(pending);
        Ok(())
    }

    /// `unloadThread`. Dropping this connection's subscription lets the shared app-server shut the
    /// native thread and its MCP servers down once it is idle.
    pub async fn unload_thread(
        &self,
        input: ProviderAdapterV2UnloadThreadInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let native_thread_id = require_native_thread_id(&input.provider_thread)?;
        self.state().forget_session_approvals(native_thread_id);
        // Archive also unloads, inline and without thread/closed; the next resume unarchives it.
        let method = if input.archive == Some(true) {
            "thread/archive"
        } else {
            self.state().expect_thread_closed(native_thread_id);
            "thread/unsubscribe"
        };
        self.request(method, &json!({ "threadId": native_thread_id }))
            .await
            .map_err(|failure| {
                protocol_error_with_cause(
                    format!(
                        "Failed to unload Codex thread for provider thread {}",
                        provider_thread_id(&input.provider_thread)
                    ),
                    failure,
                )
            })?;
        self.state()
            .thread_unloaded(&provider_thread_id(&input.provider_thread));
        Ok(())
    }

    /// `awaitActiveTurn`. Native events can arrive before their turn registers, so lookups retry
    /// briefly.
    async fn await_active_turn(&self, native_turn_id: &str) -> bool {
        self.await_registered(|state| state.is_active(native_turn_id).then_some(()))
            .await
            .is_some()
    }

    /// `awaitRegisteredTurn`.
    async fn await_registered<T>(&self, find: impl Fn(&State) -> Option<T>) -> Option<T> {
        for _ in 0..REGISTERED_TURN_ATTEMPTS {
            let found = find(&self.state());
            if found.is_some() {
                return found;
            }
            tokio::task::yield_now().await;
        }
        find(&self.state())
    }

    /// Waits until the turn that `payload` names is registered; a settled turn is too.
    async fn await_turn_of(&self, payload: &Value) {
        if let Some(turn_id) = payload["turnId"].as_str() {
            self.await_registered(|state| state.knows_turn(turn_id).then_some(()))
                .await;
        }
    }

    /// `hasPendingBackgroundWork`.
    pub fn has_pending_background_work(&self) -> bool {
        self.state().has_pending_background_work()
    }

    /// `hasPendingBackgroundWorkForThread`.
    pub fn has_pending_background_work_for_thread(&self, provider_thread: &Value) -> bool {
        self.state()
            .has_pending_background_work_for(&provider_thread["id"])
    }

    /// Flushes streamed text when it is due.
    fn schedule_flush(self: &Arc<Self>) {
        let mut scheduled = lock(&self.flush_scheduled);
        if *scheduled {
            return;
        }
        let Some(due_ms) = self.state().next_flush_ms() else {
            return;
        };
        *scheduled = true;
        let mut due = self.started + Duration::from_millis(due_ms);
        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                sleep_until(due).await;
                let Some(session) = session.upgrade() else {
                    return;
                };
                let mut scheduled = lock(&session.flush_scheduled);
                let mut state = session.state();
                state.flush_text(session.now_ms());
                let Some(due_ms) = state.next_flush_ms() else {
                    *scheduled = false;
                    return;
                };
                due = session.started + Duration::from_millis(due_ms);
            }
        });
    }
}

/// `client.awaitTermination.pipe(Effect.catch(retireAppServer))`.
async fn retire_at_termination(
    session: Weak<CodexSession>,
    app_server: Arc<RwLock<Option<CodexAppServerSession>>>,
    is_closed: watch::Receiver<bool>,
) {
    let termination = async {
        match app_server.read().await.as_ref() {
            Some(app_server) => Some(app_server.client.await_termination().await),
            None => None,
        }
    };
    let error = tokio::select! {
        error = termination => error,
        () = closed(is_closed) => None,
    };
    if let (Some(error), Some(session)) = (error, session.upgrade()) {
        session.retire(CodexFailure::from(error).into_cause());
    }
}

/// Runs `apply` for every `method` notification. The client owns its handlers, so they hold the
/// session weakly. They block the routing of responses, so none of them may ask Codex anything.
fn on<F, Work>(client: &CodexAppServerClient, session: &Weak<CodexSession>, method: &str, apply: F)
where
    F: Fn(Arc<CodexSession>, Value) -> Work + Send + Sync + 'static,
    Work: Future<Output = ()> + Send + 'static,
{
    let session = Weak::clone(session);
    client.handle_server_notification(
        method,
        Arc::new(move |payload| {
            let work = session
                .upgrade()
                .map(|session| apply(session, payload.unwrap_or_default()));
            async move {
                if let Some(work) = work {
                    work.await;
                }
                Ok(())
            }
            .boxed()
        }),
    );
}

/// [`on`] for a notification about the turn its `turnId` names, once that turn is registered.
fn on_turn(
    client: &CodexAppServerClient,
    session: &Weak<CodexSession>,
    method: &str,
    apply: fn(&mut State, u64, &Value),
) {
    on(
        client,
        session,
        method,
        move |session, payload| async move {
            session.await_turn_of(&payload).await;
            let now_ms = session.now_ms();
            apply(&mut session.state(), now_ms, &payload);
            session.schedule_flush();
        },
    );
}

fn handle_notifications(client: &CodexAppServerClient, session: &Weak<CodexSession>) {
    let simple: [(&str, fn(&mut State, &Value)); 10] = [
        ("thread/settings/updated", State::thread_settings),
        ("model/rerouted", State::model_rerouted),
        ("mcpServer/startupStatus/updated", State::mcp_startup_status),
        (
            "mcpServer/oauthLogin/completed",
            State::mcp_sign_in_completed,
        ),
        ("turn/started", State::turn_started),
        ("thread/closed", State::thread_closed),
        ("thread/goal/updated", State::goal_updated),
        ("thread/goal/cleared", State::goal_cleared),
        ("hook/completed", State::hook_completed),
        (
            "item/commandExecution/outputDelta",
            State::command_output_delta,
        ),
    ];
    for (method, apply) in simple {
        on(
            client,
            session,
            method,
            move |session, payload| async move {
                apply(&mut session.state(), &payload);
            },
        );
    }
    // The answer to `turn/start` wakes the task that registers the turn, so a turn that ends at once
    // can complete before that task has run.
    on(
        client,
        session,
        "turn/completed",
        |session, payload| async move {
            let starting = payload["threadId"]
                .as_str()
                .is_some_and(|thread_id| session.state().has_pending_root_turn(thread_id));
            let turn_id = payload["turn"]["id"].as_str().unwrap_or_default();
            if starting {
                session.await_active_turn(turn_id).await;
            }
            // Asked before the run is held, so that no continuation can adopt it first.
            let waits_for_wake = payload["turn"]["status"] == "completed"
                && session.goal_waits_for_wake(turn_id).await;
            session.state().turn_completed(&payload, waits_for_wake);
        },
    );
    on(
        client,
        session,
        "account/rateLimits/updated",
        |session, payload| async move {
            let update = session.state().rate_limits_updated(&payload["rateLimits"]);
            if let (Some(update), Some(report)) = (update, &session.options.on_usage_limits) {
                report(ProviderUsageLimitsReport {
                    windows: update.windows,
                    checked_at: now_iso(),
                    auth_label: None,
                    complete: None,
                })
                .await;
            }
        },
    );
    // Text can come before its turn registers; the flush looks the turn up.
    on(
        client,
        session,
        "item/agentMessage/delta",
        |session, payload| async move {
            let now_ms = session.now_ms();
            session.state().agent_message_delta(now_ms, &payload);
            session.schedule_flush();
        },
    );
    on_turn(
        client,
        session,
        "item/reasoning/summaryTextDelta",
        |state, now_ms, payload| state.reasoning_delta(now_ms, payload, "summary"),
    );
    on_turn(
        client,
        session,
        "item/reasoning/textDelta",
        |state, now_ms, payload| state.reasoning_delta(now_ms, payload, "content"),
    );
    on_turn(client, session, "item/started", |state, _, payload| {
        state.item_started(payload);
    });
    on(
        client,
        session,
        "item/completed",
        |session, payload| async move {
            // What happens to a child outlives the turn that started it.
            if session.state().child_lifecycle(&payload) {
                return;
            }
            session.await_turn_of(&payload).await;
            session.item_completed(&payload);
            session.schedule_flush();
        },
    );
    on_turn(client, session, "error", |state, _, payload| {
        state.error_noticed(payload);
    });
    on_turn(client, session, "item/plan/delta", State::plan_delta);
    on_turn(client, session, "turn/plan/updated", |state, _, payload| {
        state.turn_plan_updated(payload);
    });
    on(
        client,
        session,
        "thread/tokenUsage/updated",
        |session, payload| async move {
            session.state().accumulate_token_usage(&payload);
            if let Some(turn_id) = payload["turnId"].as_str() {
                session.await_active_turn(turn_id).await;
                session
                    .state()
                    .token_usage_updated(turn_id, &payload["tokenUsage"]);
            }
        },
    );
}
