//! Port of `packages/provider-pi/src/server/adapter.ts` lines 2975–3426 (#2607): model discovery,
//! session forks, thread registration and what a turn applies before its prompt.

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use super::decode_session_line::{
    PiForkBoundary, PiSessionEntry, decode_session_line, historical_fork_candidate, pi_fork_entry,
    read_pi_session_entry,
};
use super::{
    BaselineModel, PI_INHERIT_MODEL_SLUG, PiFailure, PiSession, PiThreadState, native_thread_id,
    now_iso, patched, text_at,
};
use crate::adapter_event::{ProviderAdapterV2Event, ProviderThreadUpdated};
use crate::pi_rpc::{find_reported_pi_model, resolve_pi_model_slug};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2EnsureThreadInput;
use crate::provider_core::server_id_allocator::derive;
use crate::provider_options::{ModelSelection, get_model_selection_string_option_value};
use crate::provider_pi_mcp_extension_source::{
    PI_T3_SERVICE_TIER_COMMAND, pi_agent_instructions_command,
};
use crate::server_adapter_prompt_resolution::{PiPromptImage, PiPromptPayload, base64_encode};
use crate::server_adapter_stream::PI_THINKING_LEVELS;
use crate::server_attachment_prompt::provider_message_text_with_attachment_paths;
use crate::server_mcp_injection::{BuildPiRpcLaunchInput, build_pi_rpc_launch};
use crate::server_model_capabilities::PI_STANDARD_SERVICE_TIER;
use crate::server_rpc::{
    PiRpcConnection, PiRpcSpawnOptions, host_platform, make_pi_rpc_connection, pi_record_field,
    pi_record_string,
};
use crate::server_usage::resolve_path;

/// `registrationInProgress`, until the registration ends in any way.
struct RegistrationInProgress(Arc<PiSession>);

impl Drop for RegistrationInProgress {
    fn drop(&mut self) {
        self.0.state().registration_in_progress = false;
    }
}

/// Null when it is missing.
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    pi_record_field(value, key).unwrap_or(&Value::Null)
}

fn is_cancelled(result: &Value) -> bool {
    *field(result, "cancelled") == true
}

/// Pi before 0.99 acknowledges a handled extension command without a disposition.
fn was_handled(result: &Value) -> bool {
    pi_record_string(result, "disposition").is_none_or(|disposition| disposition == "handled")
}

impl PiSession {
    /// `discoverModels`.
    pub async fn discover_models(self: &Arc<Self>) {
        let request = json!({ "type": "get_available_models" });
        let data = self.request(request).await.unwrap_or_default();
        if let Value::Array(models) = field(&data, "models") {
            for model in models {
                self.remember_model_context_window(model);
            }
            self.state().discovered_models = Some(json!(models));
        }
    }

    /// `forkSessionIntoCwd`. CLI --fork uses Pi's own session format and sets the destination cwd.
    /// RPC switch_session/clone alone would retain the source cwd.
    pub fn fork_session_into_cwd<'a>(
        &'a self,
        source_file: &'a str,
        boundary: &'a PiForkBoundary,
        provider_thread_created_at: &'a str,
    ) -> BoxFuture<'a, Result<String, PiFailure>> {
        Box::pin(async move {
            let launch = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
                launch_args: self.resolved_launch_args.clone(),
                environment: self.options.environment.clone(),
                short_lived: true,
                disable_extensions: true,
                disable_tools: true,
                ..BuildPiRpcLaunchInput::default()
            });
            let mut args = launch.args;
            args.extend(["--fork".to_owned(), source_file.to_owned()]);
            let spawn = PiRpcSpawnOptions {
                command: self.binary(),
                args,
                cwd: Some(self.cwd.clone()),
                env: launch.env,
            };
            let resolve_spawn = &self.services.resolve_spawn;
            let connection = make_pi_rpc_connection(resolve_spawn, &spawn, host_platform()).await?;
            let drain = async {
                while let Some(Ok(_)) = connection.next_event().await {}
                std::future::pending::<Infallible>().await
            };
            let fork = self.fork_in(
                &connection,
                source_file,
                boundary,
                provider_thread_created_at,
            );
            let forked = tokio::select! {
                forked = fork => forked,
                never = drain => match never {},
            };
            connection.terminate().await;
            forked
        })
    }

    /// `options.settings.binaryPath || defaultBinary`.
    pub fn binary(&self) -> String {
        let binary_path = &self.options.settings.binary_path;
        if binary_path.is_empty() {
            let default_binary = self.options.default_binary.as_deref();
            default_binary.unwrap_or("pi").to_owned()
        } else {
            binary_path.clone()
        }
    }

    async fn fork_in(
        &self,
        connection: &PiRpcConnection,
        source_file: &str,
        boundary: &PiForkBoundary,
        provider_thread_created_at: &str,
    ) -> Result<String, PiFailure> {
        let entries = async {
            let request = json!({ "type": "get_entries" });
            let entries = connection.request(&request, None).await;
            entries.map_err(PiFailure::from)
        };
        let before_entry = pi_fork_entry(boundary, provider_thread_created_at, entries).await?;
        if let Some(entry_id) = before_entry {
            let fork = json!({ "type": "fork", "entryId": entry_id });
            if is_cancelled(&connection.request(&fork, None).await?) {
                let detail = "A Pi extension cancelled the session fork";
                return Err(self.protocol_error(detail).into());
            }
        }
        let state = connection
            .request(&json!({ "type": "get_state" }), None)
            .await?;
        match pi_record_string(&state, "sessionFile") {
            Some(file) if file != source_file => Ok(file.to_owned()),
            _ => Err(self
                .protocol_error("Pi fork did not create a distinct session file")
                .into()),
        }
    }

    /// `findHistoricalForkSession`. Old records hold entry IDs without a session file. Recover only
    /// when both timestamped user entries are on the same branch in a sibling session.
    pub async fn find_historical_fork_session(
        &self,
        current_file: &str,
        boundary: &PiForkBoundary,
    ) -> Option<String> {
        let dir = Path::new(current_file).parent()?;
        let mut files = Vec::new();
        let mut siblings = tokio::fs::read_dir(dir).await.ok()?;
        while let Some(entry) = siblings.next_entry().await.ok()? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".jsonl") && entry.file_type().await.ok()?.is_file() {
                files.push(dir.join(name).to_string_lossy().into_owned());
            }
        }
        files.sort();
        for file in files.into_iter().rev() {
            if file == current_file {
                continue;
            }
            let Ok((entries, leaf_id)) = read_session_file(&file).await else {
                continue;
            };
            if historical_fork_candidate(&entries, leaf_id.as_deref(), boundary) {
                return Some(file);
            }
        }
        None
    }

    /// `sessionFileInCwd`.
    pub async fn session_file_in_cwd(
        &self,
        session_file: &str,
        provider_thread_created_at: &str,
    ) -> Result<String, PiFailure> {
        if self.session_header_names_cwd(session_file).await {
            return Ok(session_file.to_owned());
        }
        let nothing = PiForkBoundary::Nothing;
        self.fork_session_into_cwd(session_file, &nothing, provider_thread_created_at)
            .await
    }

    /// `registerThread`.
    pub fn register_thread<'a>(
        self: &'a Arc<Self>,
        input: ProviderAdapterV2EnsureThreadInput,
        publish: bool,
    ) -> BoxFuture<'a, Result<Value, PiFailure>> {
        Box::pin(async move {
            {
                let mut state = self.state();
                if state.registration_in_progress {
                    let detail = "Cannot register a Pi thread during registration";
                    return Err(self.protocol_error(detail).into());
                }
                state.registration_in_progress = true;
            }
            let _in_progress = RegistrationInProgress(Arc::clone(self));
            self.register_thread_unlocked(input, publish).await
        })
    }

    /// The live row while a wake awaits a turn of the same thread; `None` without a wake.
    fn thread_awaiting_wake(
        &self,
        input: &ProviderAdapterV2EnsureThreadInput,
    ) -> Option<Result<Value, ProviderAdapterV2Error>> {
        let (wake, thread) = {
            let state = self.state();
            (state.pending_wake.clone()?, state.thread_state.clone())
        };
        let owned = thread
            .filter(|thread| Arc::ptr_eq(thread, &wake.state))
            .map(|thread| thread.provider_thread())
            .filter(|thread| {
                thread["appThreadId"] == *input.thread_id
                    && input
                        .existing_provider_thread
                        .as_ref()
                        .is_none_or(|row| native_thread_id(row) == native_thread_id(thread))
            });
        Some(owned.ok_or_else(|| self.wake_awaits_turn()))
    }

    fn wake_awaits_turn(&self) -> ProviderAdapterV2Error {
        self.protocol_error("Cannot switch Pi threads while native work is awaiting a turn")
    }

    async fn register_thread_unlocked(
        self: &Arc<Self>,
        input: ProviderAdapterV2EnsureThreadInput,
        publish: bool,
    ) -> Result<Value, PiFailure> {
        let is_rolling_back = self.state().rollback_barrier.is_some();
        if is_rolling_back {
            let detail = "Cannot register a Pi thread during rollback";
            return Err(self.protocol_error(detail).into());
        }
        if self.active_turn().is_some() {
            let detail = "Cannot register a Pi thread while a turn is active";
            return Err(self.protocol_error(detail).into());
        }
        if let Some(thread) = self.thread_awaiting_wake(&input) {
            return Ok(thread?);
        }
        let existing = input.existing_provider_thread.as_ref();
        let resume_id = existing.and_then(native_thread_id);
        let (needs_new_session, is_activating) = {
            let mut state = self.state();
            let needs_new_session = resume_id.is_none() && state.registration_attempted;
            state.registration_attempted = true;
            (needs_new_session, state.initial_activation_pending)
        };
        let get_state = json!({ "type": "get_state" });
        // This probe replaces switch_session as a resume's first request, so it keeps the lifecycle
        // deadline. It also recovers a failed spawn session before lifecycle_request offers to its
        // dead queue.
        let mut state_data = None;
        if resume_id.is_some() || is_activating {
            let timeout = self.services.timeouts.session;
            let answer = self.request_within(get_state.clone(), timeout).await?;
            state_data = Some(answer).filter(|answer| !answer.is_null());
        }
        // Switching replaces the session and reloads extensions, so keep an already attached file.
        let already_on_resume_file = state_data
            .as_ref()
            .and_then(|data| pi_record_string(data, "sessionFile"))
            .zip(resume_id)
            .is_some_and(|(live, resumed)| {
                let cwd = Path::new(&self.cwd);
                resolve_path(Path::new(live), cwd) == resolve_path(Path::new(resumed), cwd)
            });
        if !already_on_resume_file && (resume_id.is_some() || needs_new_session) {
            self.switch_session(existing, resume_id).await?;
            state_data = None;
        }
        let state_data = match state_data {
            Some(state_data) => state_data,
            None => self.request(get_state).await?,
        };
        let is_undiscovered = self.state().discovered_models.is_none();
        if is_undiscovered {
            self.discover_models().await;
        }
        self.capture_baselines(&state_data);
        // switch_session accepts a file path, not Pi's display session UUID.
        let Some(native_id) = pi_record_string(&state_data, "sessionFile") else {
            return Err(PiFailure::Adapter(ProviderAdapterV2Error::Protocol {
                driver: self.driver.clone(),
                detail: "get_state returned no persisted sessionFile".to_owned(),
                reason: None,
                payload: Some(Box::new(state_data)),
                cause: None,
            }));
        };
        let previous = self.state().last_native_thread_id.clone();
        if needs_new_session && previous.as_deref() == Some(native_id) {
            let detail = "Pi did not create a distinct session file";
            return Err(self.protocol_error(detail).into());
        }
        self.state().last_native_thread_id = Some(native_id.to_owned());
        let provider_thread =
            self.registered_thread(&input, existing, native_id, needs_new_session);
        self.bind_thread(&input.thread_id, resume_id, &provider_thread)?;
        let entries = self.request(json!({ "type": "get_entries" })).await.ok();
        {
            let mut state = self.state();
            state.leaf_cursor_stale = entries.is_none();
            state.last_known_leaf = entries
                .as_ref()
                .and_then(|entries| pi_record_string(entries, "leafId"))
                .map(str::to_owned);
        }
        if publish {
            self.emit(ProviderAdapterV2Event::ProviderThreadUpdated(
                ProviderThreadUpdated {
                    driver: self.driver.clone(),
                    provider_thread: provider_thread.clone(),
                    pending_background_work: None,
                    session_scoped: None,
                    retained_native_turn_ids: None,
                },
            ));
        }
        Ok(provider_thread)
    }

    async fn switch_session(
        self: &Arc<Self>,
        existing: Option<&Value>,
        resume_id: Option<&str>,
    ) -> Result<(), PiFailure> {
        let is_woken = {
            let mut state = self.state();
            let is_woken = state.pending_wake.is_some();
            if !is_woken {
                if let Some(resume_id) = resume_id {
                    state.last_native_thread_id = Some(resume_id.to_owned());
                }
                // Failed lifecycle operations can still change native sessions; invalidate bindings
                // and defaults.
                state.thread_state = None;
                state.applied_model = None;
                state.applied_thinking = None;
                state.applied_session_name = None;
                state.baseline_model = None;
                state.baseline_thinking = None;
                state.context_window = None;
            }
            is_woken
        };
        if is_woken {
            return Err(self.wake_awaits_turn().into());
        }
        let result = match existing.zip(resume_id) {
            Some((existing, resume_id)) => {
                let created_at = text_at(existing, "createdAt");
                let session_path = self.session_file_in_cwd(resume_id, &created_at).await?;
                let switch = json!({ "type": "switch_session", "sessionPath": session_path });
                self.reporting_resume(self.lifecycle_request(switch))
                    .await?
            }
            None => {
                self.lifecycle_request(json!({ "type": "new_session" }))
                    .await?
            }
        };
        if is_cancelled(&result) {
            let detail = "A Pi extension cancelled the session switch";
            return Err(self.protocol_error(detail).into());
        }
        Ok(())
    }

    /// Captures each baseline before applying selections so our own choices cannot become Pi
    /// defaults.
    fn capture_baselines(&self, state_data: &Value) {
        let model = field(state_data, "model");
        let context_window = self.remember_model_context_window(model);
        let mut state = self.state();
        state.context_window = context_window;
        if state.baseline_model.is_none()
            && state.applied_model.is_none()
            && let (Some(provider), Some(model_id)) = (
                pi_record_string(model, "provider"),
                pi_record_string(model, "id"),
            )
        {
            state.baseline_model = Some(BaselineModel {
                provider: provider.to_owned(),
                model_id: model_id.to_owned(),
            });
        }
        if state.baseline_thinking.is_none() && state.applied_thinking.is_none() {
            let thinking = pi_record_string(state_data, "thinkingLevel").map(str::to_owned);
            state.baseline_thinking.clone_from(&thinking);
            state.applied_thinking = thinking;
        }
    }

    fn registered_thread(
        &self,
        input: &ProviderAdapterV2EnsureThreadInput,
        existing: Option<&Value>,
        native_id: &str,
        needs_new_session: bool,
    ) -> Value {
        let now = now_iso();
        let native_thread_ref = self.provider_ref(native_id);
        let Some(existing) = existing else {
            return json!({
                "id": derive::provider_thread(&self.driver, None, native_id),
                "driver": self.driver,
                "providerInstanceId": self.options.instance_id,
                "providerSessionId": self.input.provider_session_id,
                "appThreadId": input.thread_id,
                "ownerNodeId": null,
                "nativeThreadRef": native_thread_ref,
                "nativeConversationHeadRef": null,
                "status": "idle",
                "firstRunOrdinal": null,
                "lastRunOrdinal": null,
                "handoffIds": [],
                "forkedFrom": null,
                "pendingBackgroundTasks": [],
                "createdAt": now,
                "updatedAt": now,
            });
        };
        let mut patch = json!({
            "providerSessionId": self.input.provider_session_id,
            "nativeThreadRef": native_thread_ref,
        });
        if needs_new_session {
            let cleared = json!({ "nativeConversationHeadRef": null, "contextUsage": null });
            patch = patched(patch, cleared);
        }
        patch = patched(patch, json!({ "status": "idle", "updatedAt": now }));
        patched(existing.clone(), patch)
    }

    fn bind_thread(
        &self,
        app_thread_id: &str,
        resume_id: Option<&str>,
        provider_thread: &Value,
    ) -> Result<(), ProviderAdapterV2Error> {
        if let Some(current) = self.thread_state() {
            let mut fields = current.fields();
            let row = &fields.provider_thread;
            if row["id"] == provider_thread["id"]
                && row["appThreadId"] == *app_thread_id
                && native_thread_id(row) == resume_id
            {
                // A wake arriving during the reads still owns this same-session binding.
                fields.provider_thread = provider_thread.clone();
                return Ok(());
            }
        }
        {
            let mut state = self.state();
            if state.pending_wake.is_none() {
                state.thread_state = Some(PiThreadState::new(provider_thread.clone()));
                return Ok(());
            }
        }
        Err(self.wake_awaits_turn())
    }

    /// `applySelection`.
    pub fn apply_selection<'a>(
        self: &'a Arc<Self>,
        selection: &'a ModelSelection,
    ) -> BoxFuture<'a, Result<(), PiFailure>> {
        Box::pin(async move {
            let thinking = get_model_selection_string_option_value(Some(selection), "thinking");
            self.apply_model(selection, thinking.as_deref()).await?;
            if let Some(thinking) = thinking {
                let is_applied = self.state().applied_thinking.as_deref() == Some(&*thinking);
                if !is_applied && PI_THINKING_LEVELS.contains(&thinking.as_str()) {
                    self.set_thinking_level(thinking).await?;
                }
            }
            self.apply_service_tier(selection).await
        })
    }

    async fn set_thinking_level(self: &Arc<Self>, level: String) -> Result<(), PiFailure> {
        self.model_request(json!({ "type": "set_thinking_level", "level": level }))
            .await?;
        self.state().applied_thinking = Some(level);
        Ok(())
    }

    /// Model and thinking changes wait on extension hooks, which can take as long as session hooks.
    /// A slow hook reports the wait so the run's starting label names it.
    async fn model_request(self: &Arc<Self>, record: Value) -> Result<Value, PiFailure> {
        let mut request = Box::pin(self.request_within(record, self.services.timeouts.session));
        if let Ok(result) = tokio::time::timeout(Duration::from_secs(10), &mut request).await {
            return result;
        }
        self.report_startup_phase(Some("hooks"));
        let result = request.as_mut().await;
        self.report_startup_phase(None);
        result
    }

    /// `set_model`. Pi resets thinking to the target model's configured default with it.
    async fn set_model(
        self: &Arc<Self>,
        provider: &str,
        model_id: &str,
        applied_model: Option<&str>,
        session_model: &str,
    ) -> Result<(), PiFailure> {
        let request = json!({ "type": "set_model", "provider": provider, "modelId": model_id });
        let model = self.model_request(request).await?;
        let context_window = self.remember_model_context_window(&model);
        {
            let mut state = self.state();
            state.applied_thinking = None;
            state.context_window = context_window;
            state.applied_model = applied_model.map(str::to_owned);
            let session = std::mem::take(&mut state.session_entity);
            let patch = json!({ "model": session_model, "updatedAt": now_iso() });
            state.session_entity = patched(session, patch);
        }
        self.emit_provider_session();
        Ok(())
    }

    async fn apply_model(
        self: &Arc<Self>,
        selection: &ModelSelection,
        thinking: Option<&str>,
    ) -> Result<(), PiFailure> {
        let model = selection.model.as_str();
        let inherits = model == PI_INHERIT_MODEL_SLUG;
        // pi.setModel and /preset can change the model without an RPC event.
        // Confirm cached selections against Pi before skipping them.
        let (model_cached, thinking_cached) = {
            let state = self.state();
            (
                !inherits && state.applied_model.as_deref() == Some(model),
                thinking.is_some() && state.applied_thinking.as_deref() == thinking,
            )
        };
        let mut model_drifted = false;
        if model_cached || thinking_cached {
            let live = self.request(json!({ "type": "get_state" })).await?;
            let live_model = field(&live, "model");
            let named = |key| pi_record_string(live_model, key).unwrap_or("undefined");
            let live_slug = format!("{}/{}", named("provider"), named("id"));
            model_drifted = model_cached && live_slug != model;
            self.state().applied_thinking =
                pi_record_string(&live, "thinkingLevel").map(str::to_owned);
        }
        if inherits {
            return self.restore_baselines(thinking).await;
        }
        if model_cached && !model_drifted {
            return Ok(());
        }
        let known = self.state().discovered_models.clone().unwrap_or_default();
        // Extensions and models.json edits can add providers after the first discovery.
        if find_reported_pi_model(model, &known).is_none() {
            self.discover_models().await;
        }
        let known = self.state().discovered_models.clone().unwrap_or_default();
        let Some((provider, model_id)) = resolve_pi_model_slug(model, &known) else {
            let detail = format!("Pi model '{model}' must use provider/model format");
            return Err(self.protocol_error(detail).into());
        };
        self.set_model(&provider, &model_id, Some(model), model)
            .await
    }

    /// The selection is Pi's default: replays what Pi had before the first selection.
    async fn restore_baselines(self: &Arc<Self>, thinking: Option<&str>) -> Result<(), PiFailure> {
        let baseline_model = {
            let state = self.state();
            let baseline = state.baseline_model.clone();
            baseline.filter(|_| state.applied_model.is_some())
        };
        if let Some(BaselineModel { provider, model_id }) = baseline_model {
            self.set_model(&provider, &model_id, None, PI_INHERIT_MODEL_SLUG)
                .await?;
        }
        let baseline_thinking = {
            let state = self.state();
            let baseline = state.baseline_thinking.clone();
            baseline.filter(|_| state.applied_thinking != state.baseline_thinking)
        };
        match baseline_thinking {
            Some(level) if thinking.is_none() => self.set_thinking_level(level).await,
            _ => Ok(()),
        }
    }

    async fn apply_service_tier(
        self: &Arc<Self>,
        selection: &ModelSelection,
    ) -> Result<(), PiFailure> {
        let tier = get_model_selection_string_option_value(Some(selection), "serviceTier")
            .filter(|tier| tier != PI_STANDARD_SERVICE_TIER);
        {
            let mut state = self.state();
            if tier.is_none() && !state.service_tier_may_be_set {
                return Ok(());
            }
            state.service_tier_may_be_set = true;
        }
        let command = format!(
            "/{PI_T3_SERVICE_TIER_COMMAND} {}",
            tier.as_deref().unwrap_or_default()
        );
        let request = json!({ "type": "prompt", "message": command.trim_end() });
        let result = self.request(request).await?;
        if !was_handled(&result) {
            let detail = "Ortres's Pi extension did not apply the service tier";
            return Err(self.protocol_error(detail).into());
        }
        self.state().service_tier_may_be_set = tier.is_some();
        Ok(())
    }

    /// `applyAgentInstructions`. Only T3's extension handles the command; without it Pi would send
    /// the text as a prompt.
    pub async fn apply_agent_instructions(
        self: &Arc<Self>,
        instructions: &str,
    ) -> Result<(), PiFailure> {
        let has_extension = {
            let mut state = self.state();
            if instructions.is_empty() && !state.agent_instructions_may_be_set {
                return Ok(());
            }
            let has_extension = state.started.t3_extension;
            if has_extension {
                state.agent_instructions_may_be_set = true;
            }
            has_extension
        };
        if !has_extension {
            if !instructions.is_empty() {
                self.log_warning(
                    "Pi runs without Ortres's extension, so the thread's agent profile is not applied.",
                    json!({}),
                );
            }
            return Ok(());
        }
        let command = pi_agent_instructions_command(instructions);
        let request = json!({ "type": "prompt", "message": command });
        let result = self.request(request).await?;
        // Any other disposition means Pi took the command, profile included, as a prompt.
        if !was_handled(&result) {
            let detail = "Ortres's Pi extension did not apply the agent profile";
            return Err(self.protocol_error(detail).into());
        }
        self.state().agent_instructions_may_be_set = !instructions.is_empty();
        Ok(())
    }

    /// `resolvePromptPayload`.
    pub async fn resolve_prompt_payload(
        &self,
        text: &str,
        attachments: &[Value],
    ) -> Result<PiPromptPayload, PiFailure> {
        let host = &self.services.host;
        let message = {
            let resolve = |attachment: &Value| (host.resolve_attachment_path)(attachment);
            let extracted = host.resolve_extracted_text_path.as_ref();
            let extracted = extracted.map(|resolve| move |path: &str| resolve(path));
            let extracted = extracted
                .as_ref()
                .map(|resolve| resolve as &dyn Fn(&str) -> Option<String>);
            provider_message_text_with_attachment_paths(text, attachments, &resolve, extracted)
        };
        let mut images = Vec::new();
        for attachment in attachments {
            let mime_type = attachment["mimeType"].as_str().unwrap_or_default();
            if !mime_type.starts_with("image/") {
                continue;
            }
            let Some(path) = (host.resolve_attachment_path)(attachment) else {
                continue;
            };
            images.push(PiPromptImage {
                data_base64: base64_encode(&tokio::fs::read(path).await?),
                mime_type: mime_type.to_owned(),
            });
        }
        Ok(PiPromptPayload { message, images })
    }
}

/// The entries of a session file and the last of them.
async fn read_session_file(
    file: &str,
) -> std::io::Result<(HashMap<String, PiSessionEntry>, Option<String>)> {
    let mut reader = BufReader::new(tokio::fs::File::open(file).await?);
    let mut entries = HashMap::new();
    let mut leaf_id = None;
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).await? > 0 {
        let entry = decode_session_line(&line).and_then(|line| read_pi_session_entry(&line));
        if let Some((id, entry)) = entry {
            entries.insert(id.clone(), entry);
            leaf_id = Some(id);
        }
        line.clear();
    }
    Ok((entries, leaf_id))
}
