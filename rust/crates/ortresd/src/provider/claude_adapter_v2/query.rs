//! The live query: the CLI process that serves a native session's turns, and when one is kept,
//! switched to another model, or replaced (`openQuery` in `ClaudeAdapterV2.ts`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use ortres_provider::claude_query_options::{
    ClaudeBypassAvailability, ClaudeInstanceSettings, ClaudeQueryOptionsInput,
    ClaudeRuntimeQueryPolicy, claude_runtime_query_policy_for_runtime_policy,
    make_claude_query_options, permission_mode_for_claude_runtime_policy, sandbox_policy_kind,
};
use ortres_provider::claude_query_runner::{OnStartupPhase, read_claude_append_system_prompt_file};
use ortres_provider::claude_query_runner_layer::ClaudeAgentSdkQueryOpenInput;
use ortres_provider::claude_query_runner_session::{
    ClaudeAgentSdkQueryRunnerError, ClaudeAgentSdkQuerySession,
};
use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use ortres_provider::claude_session::{ClaudeInbound, ClaudeToolPermissionRequest};
use ortres_provider::claude_session_runtime::{
    CLAUDE_STOP_CONFIRM_TIMEOUT_MS, ClaudeQueryExit, ClaudeToolPermissionOutcome,
    is_claude_provider_continuation_turn,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_snapshot::ProviderUsageLimitsReport;
use ortres_provider::provider_core::server_usage_limits::ServerProviderUsageWindow;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::callbacks::RESUME_DIALOG;
use super::history::{locate_transcript, missed_transcript_messages, native_conversation_head_id};
use super::mcp::{SharedLibrary, claude_effective_query_policy_key, claude_mcp_query_overrides};
use super::selection::{
    can_apply_selection_live, compile_selection, live_selection_flag_settings, options_selection,
    to_json,
};
use super::session::{Cause, Runtime, SessionInner};
use super::settings::{claude_query_environment, sdk_launch_arg_settings};
use super::{DRIVER, failure, lock, protocol};
use crate::claude_model_options::CompiledClaudeModelSelection;
use crate::provider::claude_usage_limits::{RateLimitInfo, claude_rate_limit_event_to_update};
use crate::provider::drivers::claude_executable::claude_program_was_replaced;

pub(super) const STOP_CONFIRM_TIMEOUT: Duration =
    Duration::from_millis(CLAUDE_STOP_CONFIRM_TIMEOUT_MS);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

const BACKGROUND_WORK_BLOCKS_REPLACEMENT: &str = "Claude is still running background agents or commands, and this model or setting change would end them. Wait for them to finish, or press Stop, then send the message again.";

/// What a live query learns while it runs.
struct LiveState {
    selection: CompiledClaudeModelSelection,
    /// A failed update left the process's selection unknown.
    selection_unknown: bool,
    opened_permission_mode: String,
    received_init: bool,
    /// What the process's first `init` says it can do.
    capabilities: HashSet<String>,
    /// Whether an MCP server may still turn out to need a sign-in.
    check_mcp_sign_ins: bool,
    /// The root messages the process emitted, which its transcript holds too.
    emitted_message_uuids: HashSet<String>,
    transcript: Option<PathBuf>,
    last_thread_id: Option<String>,
    exit_cause: Option<Value>,
}

/// `ClaudeLiveQueryContext`. The session runtime owns the process's permission mode and whether
/// it is being closed.
pub(super) struct LiveQuery {
    pub query: ClaudeAgentSdkQuerySession,
    pub policy: ClaudeRuntimeQueryPolicy,
    pub native_thread_id: String,
    /// The app thread whose turn opened the process.
    pub opened_for: String,
    pub settings_cwd: Option<String>,
    pub launch_arg_settings: Option<Map<String, Value>>,
    query_policy_key: String,
    program: Option<String>,
    started_with_api_model_id: String,
    /// Where the process writes the output of its tasks.
    pub task_output_root: Option<String>,
    closed: watch::Sender<bool>,
    state: Mutex<LiveState>,
}

impl LiveQuery {
    pub(super) fn selection(&self) -> CompiledClaudeModelSelection {
        lock(&self.state).selection.clone()
    }

    pub(super) fn opened_permission_mode(&self) -> String {
        lock(&self.state).opened_permission_mode.clone()
    }

    pub(super) fn exit_cause(&self) -> Option<Value> {
        lock(&self.state).exit_cause.clone()
    }

    pub(super) fn serve_thread(&self, thread_id: &str) {
        lock(&self.state).last_thread_id = Some(thread_id.to_owned());
    }

    /// The app thread the process works for.
    pub(super) fn served_thread(&self) -> String {
        lock(&self.state)
            .last_thread_id
            .clone()
            .unwrap_or_else(|| self.opened_for.clone())
    }

    pub(super) fn has_capability(&self, capability: &str) -> bool {
        lock(&self.state).capabilities.contains(capability)
    }

    pub(super) fn checks_mcp_sign_ins(&self) -> bool {
        lock(&self.state).check_mcp_sign_ins
    }

    pub(super) fn check_mcp_sign_ins(&self, check: bool) {
        lock(&self.state).check_mcp_sign_ins = check;
    }

    pub(super) fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub(super) fn mark_closed(&self) {
        self.closed.send_replace(true);
    }

    /// Whether the process ended within the time.
    pub(super) async fn wait_closed(&self, limit: Duration) -> bool {
        let mut closed = self.closed.subscribe();
        let ended = async { closed.wait_for(|closed| *closed).await.is_ok() };
        tokio::time::timeout(limit, ended).await.unwrap_or(false)
    }

    pub(super) async fn answer_permission(
        &self,
        request: ClaudeToolPermissionRequest,
        result: Value,
    ) {
        // A process that ended no longer reads the answer; its end settles the turn.
        if let Err(error) = self.query.answer_permission(request, result).await {
            tracing::warn!(%error, "orchestration-v2.claude-permission-answer-failed");
        }
    }

    pub(super) async fn answer_callback(&self, request_id: &str, returned: Result<Value, String>) {
        if let Err(error) = self.query.answer_callback(request_id, returned).await {
            tracing::warn!(%error, "orchestration-v2.claude-callback-answer-failed");
        }
    }

    /// Whether the process already runs what the selection asks for.
    pub(super) fn runs_selection(&self, selection: &CompiledClaudeModelSelection) -> bool {
        let state = lock(&self.state);
        !state.selection_unknown && state.selection.query_identity == selection.query_identity
    }

    /// `applySelectionLive`. Preserves launcher-selected models unless the model changed or a
    /// failed update left it unknown.
    pub(super) async fn apply_selection(
        &self,
        selection: &CompiledClaudeModelSelection,
    ) -> Result<(), ClaudeAgentSdkQueryRunnerError> {
        let sets_model = {
            let state = lock(&self.state);
            state.selection_unknown || state.selection.api_model_id != selection.api_model_id
        };
        let applied = async {
            if sets_model {
                self.query.set_model(&selection.api_model_id).await?;
            }
            self.query
                .apply_flag_settings(&live_selection_flag_settings(selection))
                .await
        }
        .await;
        let mut state = lock(&self.state);
        state.selection_unknown = applied.is_err();
        if applied.is_ok() {
            state.selection = selection.clone();
        }
        applied
    }

    /// The read loop's bookkeeping of one message. `true` for the process's first `init`.
    fn observe(&self, message: &Value) -> bool {
        let mut state = lock(&self.state);
        match message["type"].as_str() {
            Some("assistant" | "user") if message["parent_tool_use_id"].is_null() => {
                if let Some(uuid) = message["uuid"].as_str() {
                    state.emitted_message_uuids.insert(uuid.to_owned());
                }
                false
            }
            Some("system") if message["subtype"] == "init" && !state.received_init => {
                state.received_init = true;
                if let Some(mode) = message["permissionMode"].as_str() {
                    state.opened_permission_mode = mode.to_owned();
                }
                state.capabilities = message["capabilities"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|capability| capability.as_str().map(str::to_owned))
                    .collect();
                true
            }
            _ => false,
        }
    }
}

impl SessionInner {
    /// `queryPolicyForTurn`.
    pub(super) async fn query_policy(
        &self,
        runtime_policy: &ProviderAdapterV2RuntimePolicy,
    ) -> Result<ClaudeRuntimeQueryPolicy, Cause> {
        let policy = to_json(runtime_policy);
        let availability =
            if permission_mode_for_claude_runtime_policy(&policy) == Some("bypassPermissions") {
                self.bypass_availability(runtime_policy.cwd.as_deref())
                    .await
            } else {
                ClaudeBypassAvailability::default()
            };
        claude_runtime_query_policy_for_runtime_policy(&policy, availability).ok_or_else(|| {
            protocol("Claude has no permission mode for this runtime policy.").into()
        })
    }

    /// A policy that could not be read disables bypass and is read again at the next turn. A
    /// worktree handoff changes the project settings even within one session.
    async fn bypass_availability(&self, cwd: Option<&str>) -> ClaudeBypassAvailability {
        if let Some((cached_cwd, availability)) = lock(&self.bypass).as_ref()
            && cached_cwd.as_deref() == cwd
        {
            return *availability;
        }
        match self.state.settings.bypass_availability(cwd).await {
            Ok(availability) => {
                *lock(&self.bypass) = Some((cwd.map(str::to_owned), availability));
                availability
            }
            Err(reason) => {
                tracing::warn!(reason, "orchestration-v2.claude-bypass-settings-unreadable");
                ClaudeBypassAvailability {
                    bypass_disabled: true,
                    auto_disabled: false,
                }
            }
        }
    }

    async fn compile_routed(
        &self,
        input: &ProviderAdapterV2TurnInput,
        launch_arg_settings: Option<&Map<String, Value>>,
    ) -> Result<CompiledClaudeModelSelection, Box<ProviderAdapterV2Error>> {
        let cwd = input.runtime_policy.cwd.as_deref();
        let catalog = self.state.routed_catalog(cwd, launch_arg_settings).await?;
        Ok(compile_selection(&input.model_selection, &catalog))
    }

    async fn missed_transcript_messages(&self, live: &Arc<LiveQuery>) -> bool {
        let projects = self.state.settings.projects_directory(&self.session_cwd);
        let live = Arc::clone(live);
        let read = tokio::task::spawn_blocking(move || {
            let (known, emitted) = {
                let state = lock(&live.state);
                if state.emitted_message_uuids.is_empty() {
                    return false;
                }
                (
                    state.transcript.clone(),
                    state.emitted_message_uuids.clone(),
                )
            };
            let Some(transcript) =
                known.or_else(|| locate_transcript(&projects, &live.native_thread_id))
            else {
                return false;
            };
            let missed = missed_transcript_messages(&transcript, &emitted);
            lock(&live.state).transcript = Some(transcript);
            missed
        });
        read.await.unwrap_or(false)
    }

    /// A denied ExitPlanMode leaves Claude in plan mode. Restores only from plan: auto or default
    /// may reflect a policy restriction that forbids restoring bypass.
    async fn restore_permission_mode(
        &self,
        live: &LiveQuery,
    ) -> Result<(), ClaudeAgentSdkQueryRunnerError> {
        let opened = live.opened_permission_mode();
        let in_plan = self.with_runtime(|runtime| runtime.live_permission_mode() == Some("plan"));
        if !in_plan || opened == "plan" {
            return Ok(());
        }
        let restored = match live.query.set_permission_mode(&opened).await {
            Ok(()) => opened,
            Err(_) if opened == "bypassPermissions" => {
                live.query.set_permission_mode("default").await?;
                "default".to_owned()
            }
            Err(error) => return Err(error),
        };
        self.with_runtime(|runtime| runtime.set_live_permission_mode(&restored));
        Ok(())
    }

    /// `openQuery`: the live process if it can serve the turn, else a new one.
    pub(super) async fn open_query(
        self: &Arc<Self>,
        input: &ProviderAdapterV2TurnInput,
        native_thread_id: &str,
        policy: ClaudeRuntimeQueryPolicy,
    ) -> Result<Arc<LiveQuery>, Cause> {
        let adapter = &self.state.input;
        let cwd = input.runtime_policy.cwd.as_deref();
        let resume = input.resume == Some(true);
        let mcp_session = adapter.mcp_sessions.read(&input.thread_id);
        let runtime_policy = to_json(&input.runtime_policy);
        let library =
            SharedLibrary::read(adapter.library_directory.as_deref(), &input.app_thread).await;
        let overrides = library.join(claude_mcp_query_overrides(
            mcp_session.as_ref(),
            sandbox_policy_kind(&runtime_policy) == Some("readOnly"),
            policy.allowed_tools.as_ref().map(|tools| tools.as_slice()),
        ));
        let query_policy_key = claude_effective_query_policy_key(
            &policy,
            &overrides,
            runtime_policy.get("workspace"),
            library.skills().as_ref(),
        );
        let resume_session_at = native_conversation_head_id(&input.provider_thread)?;

        let existing = self.live();
        // The process of this session, if it is not being closed.
        let same_session = existing.clone().filter(|live| {
            live.native_thread_id == native_thread_id
                && !self.with_runtime(|runtime| runtime.is_query_stopping())
        });
        // Continuations drain existing output without prompting; retain the live process
        // regardless of selection.
        if let Some(live) = &same_session
            && is_claude_provider_continuation_turn(&to_json(input))
        {
            return Ok(Arc::clone(live));
        }
        let reusable = same_session.filter(|live| live.query_policy_key == query_policy_key);

        let mut stale = false;
        if let Some(live) = &reusable
            && !resume
            // A pinned head already decides where a fresh process resumes.
            && resume_session_at.is_none()
        {
            // Decided before the transcript read: with no pending wakeup then, none can fire
            // during it.
            let keeps_work = self.with_runtime(|runtime| {
                runtime.runs_background_work()
                    || runtime.has_scheduled_wakeup(native_thread_id)
                    || runtime.holds_buffered_wake(native_thread_id)
            });
            if self.missed_transcript_messages(live).await {
                if keeps_work {
                    tracing::warn!(
                        thread_id = input.thread_id,
                        native_thread_id,
                        "orchestration-v2.claude-stale-process-kept-for-background-work"
                    );
                } else {
                    stale = true;
                }
            }
        }
        let mut launch_arg_settings = match &reusable {
            Some(live) => live.launch_arg_settings.clone(),
            None => self.state.settings.launch_arg_settings(cwd)?,
        };
        let mut selection = self
            .compile_routed(input, launch_arg_settings.as_ref())
            .await?;
        if let Some(live) = reusable.as_ref().filter(|_| !resume) {
            // Once an update replaces the running CLI, a model other than the one it started with
            // moves to the new CLI unless background work is active.
            let starts_updated_program = live.started_with_api_model_id != selection.api_model_id
                && claude_program_was_replaced(
                    live.program.as_deref(),
                    (adapter.read_program)().as_deref(),
                )
                && !self.with_runtime(|runtime| runtime.runs_background_work());
            if !starts_updated_program && !stale {
                let running = live.selection();
                if !live.runs_selection(&selection)
                    && can_apply_selection_live(&running, &selection)
                    && (running.api_model_id == selection.api_model_id
                        || live.opened_permission_mode() == policy.permission_mode)
                {
                    live.apply_selection(&selection).await?;
                }
                if live.runs_selection(&selection) {
                    self.restore_permission_mode(live).await?;
                    return Ok(Arc::clone(live));
                }
            }
        }

        // Replacing this thread's process kills its background work, even with a new native
        // identity.
        if let Some(live) = &existing {
            let serves_thread = live.native_thread_id == native_thread_id
                || lock(&live.state).last_thread_id.as_ref() == Some(&input.thread_id);
            let blocks = serves_thread
                && self.with_runtime(|runtime| {
                    !runtime.is_query_stopping() && runtime.runs_background_work()
                });
            if blocks {
                return Err(failure(
                    "ClaudeBackgroundWorkBlocksQueryReplacementError",
                    &BACKGROUND_WORK_BLOCKS_REPLACEMENT,
                )
                .into());
            }
        }
        if reusable.is_some() {
            launch_arg_settings = self.state.settings.launch_arg_settings(cwd)?;
            selection = self
                .compile_routed(input, launch_arg_settings.as_ref())
                .await?;
        }

        // Read before closing the live process so a bad path leaves it running.
        let append_system_prompt_file_text = read_claude_append_system_prompt_file(
            Some(adapter.settings.launch_args.as_str()),
            cwd,
            &adapter.home_directory,
        )
        .map_err(|error| super::launch_arg_failure(&error))?;
        let tool_search_override = self
            .state
            .settings
            .tool_search_override(cwd, launch_arg_settings.as_ref());

        self.with_runtime(|runtime| runtime.forget_cleared_native_session(native_thread_id));
        let replaces_own_process = existing
            .as_ref()
            .is_some_and(|live| live.native_thread_id == native_thread_id);
        if let Some(live) = &existing {
            // Its end settles its subagents before the new process can report any.
            self.close_live(live).await;
            if !replaces_own_process {
                self.with_runtime(|runtime| runtime.reset_idle_thread(&live.native_thread_id));
            }
        }

        // Idle release loses `opened`; persisted turns still require resume to avoid "already in
        // use".
        let should_resume = resume_session_at.is_some()
            || lock(&self.opened).contains(native_thread_id)
            || input
                .native_thread_has_turns
                .unwrap_or(input.provider_turn_ordinal > 1);
        let lineage = &input.app_thread["lineage"];
        let is_subagent = lineage["relationshipToParent"] == "subagent";
        let is_delegated = is_subagent || !input.app_thread["delegatedFrom"].is_null();
        let prompt_suggestions = match &self.prompt_suggestions {
            // Delegated threads have no one typing, so they never ask for suggestions.
            Some(enabled) if !is_delegated => (enabled.0)().await,
            _ => false,
        };
        let subagent_ttl = if is_subagent {
            self.state.settings.subagent_prompt_cache_ttl(cwd).await
        } else {
            None
        };
        let environment = claude_query_environment(
            &adapter.environment,
            &input.app_thread,
            subagent_ttl.as_deref(),
            should_resume,
        );
        let tools = match policy.tools {
            Some(tools) => json!(tools),
            None => json!({ "type": "preset", "preset": "claude_code" }),
        };
        let options = make_claude_query_options(
            &ClaudeQueryOptionsInput {
                native_thread_id: native_thread_id.to_owned(),
                title: input.app_thread["title"].as_str().map(str::to_owned),
                resume: should_resume,
                resume_session_at,
                cwd: input.runtime_policy.cwd.clone(),
                workspace: runtime_policy
                    .get("workspace")
                    .and_then(|workspace| serde_json::from_value(workspace.clone()).ok()),
                attachments_dir: Some(adapter.attachments_dir.clone()),
                settings: Some(ClaudeInstanceSettings {
                    binary_path: adapter.settings.binary_path.clone(),
                    launch_args: adapter.settings.launch_args.clone(),
                    auto_compact_window: adapter.settings.auto_compact_window.clone(),
                }),
                prompt_suggestions,
                sdk_settings: launch_arg_settings
                    .as_ref()
                    .map(|settings| Value::Object(sdk_launch_arg_settings(settings))),
                environment: Some(Value::Object(
                    environment
                        .into_iter()
                        .map(|(name, value)| (name, Value::String(value)))
                        .collect(),
                )),
                mcp_servers: overrides.mcp_servers,
                library_plugin_directory: library.plugin_directory(),
                device_tools_available: mcp_session
                    .and_then(|session| session.capabilities)
                    .is_some_and(|capabilities| capabilities.contains("device")),
                tools: Some(tools),
                allowed_tools: overrides.allowed_tools,
                disallowed_tools: overrides.disallowed_tools,
                permission_mode: Some(policy.permission_mode.to_owned()),
                can_use_tool: true,
                on_elicitation: true,
                on_user_dialog: true,
                supported_dialog_kinds: Some(vec![RESUME_DIALOG.to_owned()]),
                on_stop: true,
                allow_dangerously_skip_permissions: policy.allow_dangerously_skip_permissions,
                append_system_prompt_file_text,
                tool_search_override: tool_search_override.map(str::to_owned),
            },
            &options_selection(&selection),
        );
        let Some(Value::Object(options)) = options else {
            return Err(protocol("Claude's launch arguments or settings cannot be used.").into());
        };
        let permission_mode = options
            .get("permissionMode")
            .and_then(Value::as_str)
            .unwrap_or(policy.permission_mode)
            .to_owned();

        let opened = self
            .open_runtime(ClaudeAgentSdkQueryOpenInput {
                resume,
                options,
                thread_id: input.thread_id.clone(),
                provider_session_id: self.provider_session_id.clone(),
                on_startup_phase: Some(self.on_startup_phase()),
            })
            .await;
        let (program, query) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                if replaces_own_process {
                    self.with_runtime(|runtime| runtime.reset_idle_thread(native_thread_id));
                }
                return Err(error.into());
            }
        };
        // Mark only successful opens; retries must not resume sessions that failed to create.
        lock(&self.opened).insert(native_thread_id.to_owned());
        let live = Arc::new(LiveQuery {
            query,
            policy,
            native_thread_id: native_thread_id.to_owned(),
            opened_for: input.thread_id.clone(),
            settings_cwd: input.runtime_policy.cwd.clone(),
            launch_arg_settings,
            query_policy_key,
            program,
            started_with_api_model_id: selection.api_model_id.clone(),
            task_output_root: self.task_output_root(cwd),
            closed: watch::Sender::new(false),
            state: Mutex::new(LiveState {
                selection,
                selection_unknown: false,
                opened_permission_mode: permission_mode.clone(),
                received_init: false,
                capabilities: HashSet::new(),
                check_mcp_sign_ins: false,
                emitted_message_uuids: HashSet::new(),
                transcript: None,
                last_thread_id: None,
                exit_cause: None,
            }),
        });
        self.with_runtime(|runtime| {
            // A new session's spawn applied this turn's title. A resume keeps the session's
            // stored title, so the last applied one stays authoritative.
            if !should_resume && let Some(title) = input.app_thread["title"].as_str() {
                runtime.set_applied_session_title(native_thread_id, title);
            }
            runtime.open_query(native_thread_id, Some(&permission_mode));
            self.install_live(Arc::clone(&live));
        });
        self.spawn(pump(Arc::downgrade(self), Arc::clone(&live)));
        Ok(live)
    }

    fn on_startup_phase(self: &Arc<Self>) -> OnStartupPhase {
        let session = Arc::downgrade(self);
        Arc::new(move |phase| {
            if let Some(session) = session.upgrade() {
                session.with_runtime(|runtime| runtime.note_startup_phase(phase));
            }
        })
    }

    /// The SDK spawns the CLI per query, so only the open waits for a provider update. The
    /// program is read right before opening, so an update during startup counts too.
    async fn open_runtime(
        &self,
        input: ClaudeAgentSdkQueryOpenInput,
    ) -> Result<(Option<String>, ClaudeAgentSdkQuerySession), ClaudeAgentSdkQueryRunnerError> {
        let adapter = &self.state.input;
        let open = async {
            let program = (adapter.read_program)();
            let opened = Arc::clone(&adapter.query_runner).open(input).await;
            Ok::<_, ClaudeAgentSdkQueryRunnerError>((program, opened?))
        };
        let refused = |detail| ClaudeAgentSdkQueryRunnerError::message("query", detail);
        let opened = match &adapter.installation_gate {
            Some(gate) => {
                let pass = gate.enter(&adapter.instance_id).await.map_err(refused)?;
                pass.run(open).await.map_err(refused).flatten()
            }
            None => open.await,
        };
        self.with_runtime(|runtime| runtime.note_startup_phase(None));
        opened
    }

    /// Ends the live process and settles what it leaves. One that does not confirm its end in
    /// time is settled without it.
    pub(super) async fn close_live(&self, live: &Arc<LiveQuery>) {
        self.with_runtime(|runtime| {
            if self.is_live(live) {
                runtime.mark_query_stopping();
            }
        });
        live.query.close().await;
        if !live.wait_closed(CLOSE_TIMEOUT).await {
            tracing::warn!(
                provider_session_id = self.provider_session_id,
                native_thread_id = live.native_thread_id,
                "orchestration-v2.claude-query-close-timeout"
            );
            self.settle_ended_query(live, ClaudeQueryExit::default())
                .await;
        }
    }

    /// `closeLiveQueryForNativeThread`.
    pub(super) async fn close_live_for(&self, native_thread_id: &str) {
        let Some(live) = self.live() else {
            return;
        };
        let holds_session = live.native_thread_id == native_thread_id
            || self.with_runtime(|runtime| {
                runtime.cleared_native_session(&live.native_thread_id) == Some(native_thread_id)
            });
        if holds_session {
            self.close_live(&live).await;
        }
    }

    pub(super) async fn settle_ended_query(&self, live: &Arc<LiveQuery>, exit: ClaudeQueryExit) {
        if self.is_live(live) {
            self.stop_output_tails(None).await;
        }
        let ended_at = self.now();
        let flush = self.ask(live, Runtime::exit_flush_wait_ms).unwrap_or(0);
        if flush > 0 {
            tokio::time::sleep(Duration::from_millis(flush)).await;
        }
        self.with_runtime(|runtime| {
            if self.remove_live(live) {
                runtime.set_frame_time((flush > 0).then_some(ended_at));
                runtime.query_exited(exit);
                runtime.set_frame_time(None);
                self.forget_mcp_sign_ins(live, runtime.take_mcp_sign_ins());
            }
        });
        live.mark_closed();
    }

    /// Waits for what `message` needs before the runtime handles it: the last output of the
    /// calls it ends, subagent details only the CLI's storage has, and transcripts still being
    /// flushed. Returns when it arrived, if that took a wait for a flush.
    async fn await_frame_needs(&self, live: &Arc<LiveQuery>, message: &Value) -> Option<i64> {
        let arrived_at = self.now();
        let (ended, lookups, context) = self.ask(live, |runtime| {
            (
                runtime.tool_calls_ended_by(message),
                runtime.subagent_lookups(std::iter::once(message)),
                runtime.lookup_context(),
            )
        })?;
        self.stop_output_tails(Some(&ended)).await;
        if !lookups.is_empty()
            && let Some((cwd, thread_id)) = context
        {
            self.look_up_subagents(&live.native_thread_id, cwd, &thread_id, lookups)
                .await;
        }
        let flush = self.ask(live, |runtime| runtime.flush_wait_ms(message))?;
        if flush == 0 {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(flush)).await;
        Some(arrived_at)
    }

    /// Hands the driver what a `rate_limit_event` says about the account's limits.
    async fn report_usage_limits(&self, message: &Value) {
        let info = &message["rate_limit_info"];
        if message["type"] != "rate_limit_event" || !info.is_object() {
            return;
        }
        let hooks = &self.state.input.hooks;
        let limit = RateLimitInfo {
            rate_limit_type: info["rateLimitType"].as_str().map(str::to_owned),
            utilization: info["utilization"].as_f64(),
            resets_at: info["resetsAt"].as_f64(),
        };
        let update = claude_rate_limit_event_to_update(&limit, &lock(&hooks.scoped_limit_names));
        let Some(update) = update else {
            return;
        };
        let windows = update
            .windows
            .into_iter()
            .map(|window| ServerProviderUsageWindow {
                id: window.id,
                kind: window.kind,
                label: window.label,
                model_ids: window.model_ids,
                provider_ids: window.provider_ids,
                used_percent: window.used_percent,
                resets_at: window.resets_at,
                window_duration_mins: window.window_duration_mins,
            })
            .collect();
        (hooks.on_usage_limits)(ProviderUsageLimitsReport {
            windows,
            checked_at: iso_from_epoch_ms(self.now()),
            auth_label: None,
            complete: None,
        })
        .await;
    }

    async fn handle_inbound(self: &Arc<Self>, live: &Arc<LiveQuery>, inbound: ClaudeInbound) {
        match inbound {
            ClaudeInbound::Message(message) => {
                let first_init = live.observe(&message);
                if first_init && let Some(cwd) = &live.settings_cwd {
                    (self.state.input.hooks.on_session_init)(cwd.clone());
                }
                self.look_up_mcp_sign_ins(live, &message).await;
                self.report_usage_limits(&message).await;
                self.capture_mcp_apps(live, &message).await;
                let arrived_at = self.await_frame_needs(live, &message).await;
                let blocked = self.with_runtime(|runtime| {
                    if !self.is_live(live) {
                        return false;
                    }
                    runtime.set_frame_time(arrived_at);
                    runtime.handle_message(&message);
                    runtime.set_frame_time(None);
                    runtime.take_blocked_by_pane()
                });
                if blocked {
                    // This loop has to read the process's end.
                    let session = Arc::downgrade(self);
                    let live = Arc::clone(live);
                    self.spawn(async move {
                        if let Some(session) = session.upgrade() {
                            session.close_live(&live).await;
                        }
                    });
                }
            }
            ClaudeInbound::ToolPermission(request) => {
                self.answer_tool_permission(live, *request).await;
            }
            ClaudeInbound::Callback(request) => self.answer_callback(live, *request).await,
            ClaudeInbound::RequestCancelled { request_id } => {
                self.with_runtime(|runtime| {
                    // The CLI no longer reads the answer.
                    let _ = runtime.withdraw_request(&request_id);
                });
            }
            ClaudeInbound::ControlResponse { .. } => {}
        }
    }

    async fn answer_tool_permission(
        &self,
        live: &Arc<LiveQuery>,
        request: ClaudeToolPermissionRequest,
    ) {
        let Some(outcome) = self.ask(live, |runtime| runtime.handle_tool_permission(&request))
        else {
            return;
        };
        let answer = match outcome {
            Ok(ClaudeToolPermissionOutcome::Answer(answer)) => answer,
            Ok(
                ClaudeToolPermissionOutcome::Pending { .. }
                | ClaudeToolPermissionOutcome::AwaitingTurn,
            ) => return,
            Err(error) => json!({ "behavior": "deny", "message": error.to_string() }),
        };
        live.answer_permission(request, answer).await;
    }

    /// Runs `ask` on the runtime, unless the process already was settled: nothing would withdraw
    /// a card it opened.
    pub(super) fn ask<R>(
        &self,
        live: &Arc<LiveQuery>,
        ask: impl FnOnce(&mut Runtime) -> R,
    ) -> Option<R> {
        self.with_runtime(|runtime| self.is_live(live).then(|| ask(runtime)))
    }
}

/// Reads the process's messages until it ends, then settles what it leaves.
async fn pump(session: Weak<SessionInner>, live: Arc<LiveQuery>) {
    let mut messages = live.query.messages();
    let mut ended_with = None;
    while let Some(message) = messages.next().await {
        let Some(session) = session.upgrade() else {
            return;
        };
        match message {
            Ok(inbound) => session.handle_inbound(&live, inbound).await,
            Err(error) => {
                ended_with = Some(error);
                break;
            }
        }
    }
    let Some(session) = session.upgrade() else {
        return;
    };
    let mut exit = ClaudeQueryExit::default();
    if let Some(error) = ended_with {
        if error.is_conversation_not_found() {
            lock(&session.missing).insert(live.native_thread_id.clone());
        }
        exit.cause = Some(error.to_cause());
        exit.process_exit = error
            .process_exit_failure()
            .map(|(message, code)| (message, code.to_owned()));
        lock(&live.state).exit_cause = exit.cause.clone();
    }
    session.settle_ended_query(&live, exit).await;
}

/// `ProviderAdapterProtocolError` of a turn whose thread has no live query.
pub(super) fn no_live_query(provider_thread: &Value) -> Cause {
    protocol(format!(
        "Claude provider thread {} has no live query.",
        provider_thread["id"].as_str().unwrap_or_default()
    ))
    .into()
}

pub(super) fn driver() -> String {
    DRIVER.to_owned()
}
