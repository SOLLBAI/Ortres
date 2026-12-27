#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/adapter.ts` lines 1812–2298 (part 5): the session's
//! scope, starting the Muse host, attaching a native session, and starting turns.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ortres_shared::agent_scope::AgentScopeShape;
use serde_json::{Map, Value, json};
use tokio::sync::{OnceCell, watch};

use super::muse_schema::{MUSE_COMPACT_RESULT, MUSE_SESSION_RESULT, MUSE_TURN_START_RESULT};
use super::sync_background::MuseTurnStatus;
use super::tools_with_native_rows::{
    MuseFailure, MuseFinalizer, MuseInbox, MuseSession, decode, id_allocator, id_of, native_id_of,
    non_empty_field, now_iso, protocol_error, spread, str_field,
};
use super::{
    ActiveTurn, MUSE_PROVIDER, MuseHost, MuseMcpServerMode, MuseProcessExit, MuseSessionMcpServer,
    OnMuseProcessExit, native_ref,
};
use crate::adapter_event::ThreadDisposition;
use crate::muse::{muse_model_capabilities, resolve_muse_reasoning_effort};
use crate::provider_adapter_error::{ProviderAdapterFailureReason, ProviderAdapterV2Error};
use crate::provider_adapter_input::{
    OrchestrationV2Actor, OrchestrationV2CreationSource, ProviderAdapterV2EnsureThreadInput,
    ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage, ProviderInteractionMode, RuntimeMode,
};
use crate::provider_core::server_app_context::{AppContextEntry, trusted_app_context_instructions};
use crate::provider_core::server_library_assets::read_library_mcp_selection;
use crate::provider_core::server_mcp_scope::MarketplaceMcpSessionScope;
use crate::provider_options::{ModelSelection, get_model_selection_string_option_value};
use crate::runtime_instructions::{
    RuntimeInstructionsInput, RuntimePolicyFolders, build_runtime_instructions,
};
use crate::server_attachment_prompt::{
    is_provider_native_image_attachment, provider_message_text_with_attachment_paths,
};
use crate::server_mcp_session::with_agent_device_environment;
use crate::server_sdk::{MuseSdkHostOptions, muse_approval_mode, muse_permission_profile};

/// `stopScope`: reaps an agent scope once, however many callers wait for it.
pub struct MuseScopeUnit {
    unit: String,
    agent_scope: Arc<dyn AgentScopeShape>,
    stopped: OnceCell<()>,
}

impl MuseScopeUnit {
    pub async fn stop(&self) {
        self.stopped
            .get_or_init(|| self.agent_scope.stop(self.unit.clone()))
            .await;
    }
}

pub fn runtime_mode_name(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "approval-required",
        RuntimeMode::AutoAcceptEdits => "auto-accept-edits",
        RuntimeMode::Auto => "auto",
        RuntimeMode::FullAccess => "full-access",
    }
}

fn exit_label(exit: &MuseProcessExit) -> String {
    match (&exit.code, &exit.signal) {
        (Some(code), _) => code.to_string(),
        (None, Some(signal)) => signal.clone(),
        (None, None) => "null".to_owned(),
    }
}

/// `Buffer.toString("base64")`.
pub fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        for position in 0..4 {
            if position <= chunk.len() {
                let index = (word >> (18 - 6 * position)) & 63;
                encoded.push(char::from(ALPHABET[index as usize]));
            } else {
                encoded.push('=');
            }
        }
    }
    encoded
}

/// The detail a failed command shows.
fn error_detail(error: &ProviderAdapterV2Error) -> String {
    match error {
        ProviderAdapterV2Error::Protocol { detail, .. } => detail.clone(),
        other => other.to_string(),
    }
}

/// A `register` failure; a missing native session leaves the host usable.
struct AttachError {
    error: Box<ProviderAdapterV2Error>,
    missing_native_session: bool,
}

impl From<ProviderAdapterV2Error> for AttachError {
    fn from(error: ProviderAdapterV2Error) -> Self {
        Self {
            error: Box::new(error),
            missing_native_session: false,
        }
    }
}

/// `error.payload instanceof MspError` of a missing-session kind.
fn is_missing_session(error: &ProviderAdapterV2Error) -> bool {
    match error {
        ProviderAdapterV2Error::Protocol {
            payload: Some(payload),
            ..
        } => matches!(
            str_field(payload, "kind"),
            Some("sessionNotFound" | "notFound")
        ),
        _ => false,
    }
}

impl MuseSession {
    /// `Scope.addFinalizer`; one added after the scope closed runs at once.
    pub async fn add_finalizer(self: &Arc<Self>, finalizer: MuseFinalizer) {
        let late = {
            let mut scope = self.scope();
            if scope.closed {
                Some(finalizer)
            } else {
                scope.finalizers.push(finalizer);
                None
            }
        };
        if let Some(finalizer) = late {
            self.run_finalizer(finalizer).await;
        }
    }

    /// Closes the session's scope. Every caller waits for the one close.
    pub async fn close(self: &Arc<Self>) {
        self.closing
            .get_or_init(|| async {
                let session = Arc::clone(self);
                // Its own task, so a caller that stops waiting does not cut the close short.
                let _ = tokio::spawn(async move { session.run_finalizers().await }).await;
            })
            .await;
    }

    async fn run_finalizers(self: &Arc<Self>) {
        self.scope().closed = true;
        loop {
            let next = self.scope().finalizers.pop();
            let Some(finalizer) = next else {
                break;
            };
            self.run_finalizer(finalizer).await;
        }
        for task in std::mem::take(&mut self.scope().tasks) {
            task.abort();
        }
    }

    async fn run_finalizer(self: &Arc<Self>, finalizer: MuseFinalizer) {
        match finalizer {
            MuseFinalizer::Settle => {
                let _permit = self.event_permit.lock().await;
                let mut state = self.state();
                state.closed = true;
                state.host_epoch += 1;
                if let Some(turn) = state.active {
                    self.finish(
                        &mut state,
                        turn,
                        MuseTurnStatus::Cancelled,
                        Some("Muse session closed"),
                        ThreadDisposition::Broken,
                        None,
                    );
                }
                self.settle_observed_children(&mut state, MuseTurnStatus::Cancelled);
                self.events.end();
            }
            MuseFinalizer::ReleaseHost { host, scoped } => {
                {
                    let mut state = self.state();
                    if state
                        .host
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &host))
                    {
                        state.closed = true;
                        state.host_epoch += 1;
                    }
                }
                let closing = tokio::spawn(async move { host.close().await });
                // SDK shutdown sends SIGKILL after 10s + 2s, but inherited pipes can keep its close
                // pending. Let the scope reap those holders.
                if scoped {
                    let _ = tokio::time::timeout(self.services.sdk_close_timeout, closing).await;
                } else {
                    let _ = closing.await;
                }
            }
            MuseFinalizer::StopScope(unit) => unit.stop().await,
        }
    }

    /// Queues a host failure unless the host was already replaced or closed.
    fn report_host_failure(&self, epoch: u64, cause: String) {
        let current = {
            let state = self.state();
            !state.closed && epoch == state.host_epoch
        };
        if current {
            let _ = self.inbox.send(MuseInbox::Failure { cause, epoch });
        }
    }

    fn report_exit(&self, host: &Arc<dyn MuseHost>, epoch: u64, exit: &MuseProcessExit) {
        let reason = host
            .stderr_tail()
            .iter()
            .rev()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .map(|line| format!(": {line}"))
            .unwrap_or_default();
        self.report_host_failure(
            epoch,
            format!("Muse exited unexpectedly ({}){reason}", exit_label(exit)),
        );
    }

    /// `launchHost`.
    pub async fn launch_host(self: &Arc<Self>) -> Result<(), ProviderAdapterV2Error> {
        let epoch = {
            let mut state = self.state();
            state.host_epoch += 1;
            state.host_epoch
        };
        let mcp_session = self.services.mcp_sessions.read(&self.input.thread_id);
        let environment =
            with_agent_device_environment(self.options.environment.clone(), mcp_session.as_ref());
        let binary_path = match self.options.settings.binary_path.as_str() {
            "" => "muse",
            path => path,
        };
        let launch = self
            .services
            .agent_scope
            .wrap(
                binary_path.to_owned(),
                Vec::new(),
                "muse".to_owned(),
                Some(self.input.thread_id.clone()),
                Some(environment.clone()),
                None,
                None,
            )
            .await;
        // Finalizers run in reverse order: reap detached work after closing the host.
        let unit = launch.unit.map(|unit| {
            Arc::new(MuseScopeUnit {
                unit,
                agent_scope: Arc::clone(&self.services.agent_scope),
                stopped: OnceCell::new(),
            })
        });
        let scoped = unit.is_some();
        let (exit_sender, exited) = watch::channel::<Option<MuseProcessExit>>(None);
        if let Some(unit) = unit {
            self.add_finalizer(MuseFinalizer::StopScope(Arc::clone(&unit)))
                .await;
            // Observe raw exit before acquisition: inherited stdout can also block startup cleanup.
            let mut exited = exited.clone();
            self.spawn(async move {
                if exited.wait_for(Option::is_some).await.is_ok() {
                    unit.stop().await;
                }
            });
        }
        let on_process_exit: OnMuseProcessExit = Arc::new(move |exit| {
            exit_sender.send_if_modified(|current| {
                let first = current.is_none();
                if first {
                    *current = Some(exit);
                }
                first
            });
        });
        let options = MuseSdkHostOptions {
            binary_path: launch.command,
            launch_args: Some(launch.args),
            cwd: Some(self.cwd.clone()),
            environment: Some(environment),
            runtime_mode: Some(
                runtime_mode_name(self.input.runtime_policy.runtime_mode).to_owned(),
            ),
            ..MuseSdkHostOptions::default()
        };
        let created = (self.options.create_host)(options, on_process_exit)
            .await
            .map_err(|_| ProviderAdapterV2Error::OpenSession {
                driver: MUSE_PROVIDER.to_owned(),
                provider_session_id: self.input.provider_session_id.clone(),
                requires_sign_in: None,
                cause: None,
            })?;
        self.state().host = Some(Arc::clone(&created));
        self.add_finalizer(MuseFinalizer::ReleaseHost {
            host: Arc::clone(&created),
            scoped,
        })
        .await;
        let inbox = self.inbox.clone();
        created.on_notification(Box::new(move |method, params| {
            let _ = inbox.send(MuseInbox::Notification {
                method,
                params,
                epoch,
            });
        }));
        let inbox = self.inbox.clone();
        created.on_protocol_error(Box::new(move |cause| {
            let _ = inbox.send(MuseInbox::Failure { cause, epoch });
        }));
        created.on_server_request(Box::new(|method| match method {
            "approval/request" | "userInput/request" => Ok(json!({})),
            _ => Err(format!("Unsupported Muse server request: {method}")),
        }));
        let closed = created.closed();
        let session = Arc::clone(self);
        self.spawn(async move {
            closed.await;
            session.report_host_failure(epoch, "Muse connection closed unexpectedly".to_owned());
        });
        let host_exited = created.exited();
        let session = Arc::clone(self);
        let host = Arc::clone(&created);
        self.spawn(async move {
            let exit = host_exited.await;
            session.report_exit(&host, epoch, &exit);
        });
        let session = Arc::clone(self);
        let mut exited = exited;
        self.spawn(async move {
            let exit = match exited.wait_for(Option::is_some).await {
                Ok(exit) => exit.clone(),
                Err(_) => None,
            };
            if let Some(exit) = exit {
                session.report_exit(&created, epoch, &exit);
            }
        });
        Ok(())
    }

    /// `register`. The caller holds `commands`.
    pub async fn register(
        self: &Arc<Self>,
        args: ProviderAdapterV2EnsureThreadInput,
    ) -> Result<Value, ProviderAdapterV2Error> {
        let broken = {
            let state = self.state();
            if state.closed || (state.broken && !state.relaunchable) {
                return Err(protocol_error(
                    "Muse host is unavailable; reopen the session",
                    None,
                ));
            }
            state.broken
        };
        if broken {
            eprintln!("Relaunching the Muse host after a failure");
            self.launch_host().await?;
            let mut state = self.state();
            state.broken = false;
            state.relaunchable = false;
            state.thread = None;
            state.native_session_id = None;
            self.update_session(&mut state, "ready", None);
        }
        let existing = args.existing_provider_thread.as_ref();
        let requested_id = {
            let state = self.state();
            if state.active.is_some() {
                return Err(protocol_error(
                    "Cannot change Muse sessions during an active turn",
                    None,
                ));
            }
            if existing.is_some_and(|existing| !self.owns_thread(existing)) {
                return Err(protocol_error(
                    "Muse thread belongs to another provider instance",
                    None,
                ));
            }
            let requested_id = match existing {
                Some(existing) => native_id_of(existing, "nativeThreadRef"),
                None => self.input.initial_native_thread_id.as_deref(),
            }
            .filter(|id| !id.is_empty());
            if let Some(thread) = &state.thread {
                if (requested_id.is_none() || requested_id == state.native_session_id.as_deref())
                    && str_field(thread, "appThreadId") == Some(args.thread_id.as_str())
                {
                    return Ok(thread.clone());
                }
                return Err(protocol_error(
                    "Open a new host to attach another Muse session",
                    None,
                ));
            }
            requested_id.map(str::to_owned)
        };
        match self.attach(&args, requested_id.as_deref()).await {
            Ok(thread) => Ok(thread),
            Err(failure) => {
                if !failure.missing_native_session {
                    let _permit = self.event_permit.lock().await;
                    self.fail_host(
                        &mut self.state(),
                        &MuseFailure::Adapter((*failure.error).clone()),
                    );
                }
                Err(*failure.error)
            }
        }
    }

    fn owns_thread(&self, thread: &Value) -> bool {
        str_field(thread, "driver") == Some(MUSE_PROVIDER)
            && str_field(thread, "providerInstanceId") == Some(self.options.instance_id.as_str())
    }

    /// The `mcpServers` config of a session, if it has any.
    async fn session_config(
        &self,
        host: &Arc<dyn MuseHost>,
        thread_id: &str,
    ) -> Result<Option<Value>, ProviderAdapterV2Error> {
        let mcp_session = self.services.mcp_sessions.read(thread_id);
        let scope = mcp_session
            .as_ref()
            .map(|session| MarketplaceMcpSessionScope {
                project_id: session.project_id.clone(),
                provider_instance_id: Some(session.provider_instance_id.clone()),
                agent_profile_id: session.agent_profile_id.clone(),
            });
        let library =
            read_library_mcp_selection(&self.services.provider_host.base_dir, scope.as_ref()).await;
        let can_use_session_mcp = host
            .granted_capabilities()
            .iter()
            .any(|capability| capability == "sessionMcp");
        if !can_use_session_mcp {
            return if mcp_session.is_some() {
                Err(protocol_error(
                    "Update Muse Code to a version that supports session MCP servers",
                    None,
                ))
            } else {
                Ok(None)
            };
        }
        let mut servers = Map::new();
        if let Some(session) = mcp_session {
            // Muse's required default fails runs if T3 tools are unreachable; make them optional.
            servers.insert(
                "t3-code".to_owned(),
                json!(MuseSessionMcpServer::StreamableHttp {
                    mode: MuseMcpServerMode::Optional,
                    url: session.endpoint,
                    headers: Some(
                        [("Authorization".to_owned(), session.authorization_header)].into()
                    ),
                }),
            );
        }
        for server in library.servers {
            if server.name == "t3-code" {
                continue;
            }
            let config = if server.transport == "stdio" {
                MuseSessionMcpServer::Stdio {
                    mode: MuseMcpServerMode::Optional,
                    command: server.command.unwrap_or_default(),
                    args: server.args,
                    env: server.env,
                }
            } else {
                MuseSessionMcpServer::StreamableHttp {
                    mode: MuseMcpServerMode::Optional,
                    url: server.url.unwrap_or_default(),
                    headers: server.headers,
                }
            };
            servers.insert(server.name, json!(config));
        }
        Ok((!servers.is_empty()).then(|| json!({ "mcpServers": servers })))
    }

    async fn attach(
        self: &Arc<Self>,
        args: &ProviderAdapterV2EnsureThreadInput,
        requested_id: Option<&str>,
    ) -> Result<Value, AttachError> {
        let host =
            self.state().host.clone().ok_or_else(|| {
                protocol_error("Muse host is unavailable; reopen the session", None)
            })?;
        let native_session_id = requested_id
            .map(str::to_owned)
            .unwrap_or_else(|| host.mint_command_id());
        self.state().native_session_id = Some(native_session_id.clone());
        let config = self.session_config(&host, &args.thread_id).await?;
        let start_model = self.resolve_model(&args.model_selection).await;
        let runtime_mode = runtime_mode_name(args.runtime_policy.runtime_mode);
        let permission_profile = muse_permission_profile(runtime_mode);
        let mut params = Map::new();
        if requested_id.is_some() {
            self.report_startup_phase(&mut self.state(), Some("resume"));
            params.insert("excludeItems".to_owned(), json!(true));
        } else {
            params.insert("workspaceRoot".to_owned(), json!(self.cwd));
        }
        if let Some(config) = config {
            params.insert("config".to_owned(), config);
        }
        if requested_id.is_none() {
            if let Some(model) = start_model.filter(|model| !model.is_empty()) {
                params.insert("modelId".to_owned(), json!(model));
            }
            params.insert("providerId".to_owned(), json!("meta"));
            params.insert(
                "approvalMode".to_owned(),
                json!(muse_approval_mode(runtime_mode)),
            );
        }
        params.insert("permissionProfile".to_owned(), json!(permission_profile));
        let method = if requested_id.is_some() {
            "session/resume"
        } else {
            "session/start"
        };
        let answer = match self.command(method, Value::Object(params), None).await {
            Ok(value) => decode(&MUSE_SESSION_RESULT, &value).map_err(AttachError::from),
            Err(error) => Err(AttachError {
                missing_native_session: requested_id.is_some() && is_missing_session(&error),
                error: Box::new(error),
            }),
        };
        self.report_startup_phase(&mut self.state(), None);
        let result = answer?;
        let attached = &result["session"];
        if str_field(attached, "sessionId") != Some(native_session_id.as_str()) {
            return Err(protocol_error("Muse returned a different session identity", None).into());
        }
        if result
            .pointer("/history/noneReason")
            .and_then(Value::as_str)
            == Some("projectionUnavailable")
        {
            return Err(protocol_error(
                "Muse cannot stream this session because its live view is unavailable",
                None,
            )
            .into());
        }
        if requested_id.is_some() {
            self.command(
                "session/setApprovalMode",
                json!({ "mode": muse_approval_mode(runtime_mode) }),
                None,
            )
            .await?;
        }
        let created_at = now_iso();
        let thread = match &args.existing_provider_thread {
            Some(existing) => spread(
                existing,
                json!({
                    "providerSessionId": self.input.provider_session_id,
                    "nativeThreadRef": native_ref(&native_session_id),
                    "status": "idle",
                    "updatedAt": created_at,
                }),
            ),
            None => json!({
                "id": id_allocator::provider_thread(
                    &self.options.instance_id,
                    &native_session_id,
                ),
                "driver": MUSE_PROVIDER,
                "providerInstanceId": self.options.instance_id,
                "providerSessionId": self.input.provider_session_id,
                "appThreadId": args.thread_id,
                "ownerNodeId": null,
                "nativeThreadRef": native_ref(&native_session_id),
                "nativeConversationHeadRef": null,
                "status": "idle",
                "firstRunOrdinal": null,
                "lastRunOrdinal": null,
                "handoffIds": [],
                "forkedFrom": null,
                "createdAt": created_at,
                "updatedAt": created_at,
            }),
        };
        let mut state = self.state();
        state.thread = Some(thread.clone());
        state.session["model"] =
            json!(str_field(attached, "modelId").unwrap_or(&args.model_selection.model));
        self.events.thread(thread.clone());
        Ok(thread)
    }

    /// `prompt`.
    pub async fn prompt(
        &self,
        message: &ProviderAdapterV2TurnMessage,
    ) -> Result<Vec<Value>, ProviderAdapterV2Error> {
        let host = &self.services.provider_host;
        let mut parts = Vec::new();
        let text = {
            let resolve_attachment =
                |attachment: &Value| (host.resolve_attachment_path)(attachment);
            let resolve_text = host
                .resolve_extracted_text_path
                .as_ref()
                .map(|resolve| move |id: &str| resolve(id));
            provider_message_text_with_attachment_paths(
                &message.text,
                &message.attachments,
                &resolve_attachment,
                resolve_text
                    .as_ref()
                    .map(|resolve| resolve as &dyn Fn(&str) -> Option<String>),
            )
        };
        if !text.is_empty() {
            parts.push(json!({ "type": "text", "text": text }));
        }
        for attachment in &message.attachments {
            if !is_provider_native_image_attachment(attachment) {
                continue;
            }
            let path = (host.resolve_attachment_path)(attachment)
                .filter(|path| !path.is_empty())
                .ok_or_else(|| protocol_error("Muse image attachment is missing", None))?;
            let bytes = tokio::fs::read(path).await.map_err(|cause| {
                protocol_error("Cannot read Muse image", Some(json!(cause.to_string())))
            })?;
            parts.push(json!({
                "type": "image",
                "base64Data": encode_base64(&bytes),
                "mediaType": attachment.get("mimeType"),
            }));
        }
        if parts.is_empty() {
            return Err(protocol_error("Muse needs text or an image", None));
        }
        Ok(parts)
    }

    /// `validateThread`.
    pub fn validate_thread(&self, candidate: &Value) -> bool {
        let state = self.state();
        state.thread.as_ref().is_some_and(|thread| {
            self.owns_thread(candidate)
                && str_field(candidate, "appThreadId") == str_field(thread, "appThreadId")
                && native_id_of(candidate, "nativeThreadRef") == state.native_session_id.as_deref()
        })
    }

    /// `selectionEffort`.
    async fn selection_effort(
        &self,
        selection: &ModelSelection,
    ) -> Result<Option<String>, ProviderAdapterV2Error> {
        if selection.instance_id != self.options.instance_id {
            return Err(protocol_error(
                "Model selection belongs to another Muse instance",
                None,
            ));
        }
        let catalog = self.model_catalog().await;
        let model = self.resolve_model(selection).await;
        let capabilities = catalog
            .iter()
            .find(|entry| str_field(entry, "slug") == model.as_deref())
            .and_then(|entry| entry.get("capabilities"))
            .filter(|capabilities| !capabilities.is_null())
            .cloned()
            .unwrap_or_else(|| muse_model_capabilities(None));
        let selected = get_model_selection_string_option_value(Some(selection), "reasoningEffort");
        Ok(resolve_muse_reasoning_effort(
            Some(&capabilities),
            selected.as_deref(),
        ))
    }

    /// `start`. The caller holds `commands`.
    pub async fn start(
        self: &Arc<Self>,
        turn_input: ProviderAdapterV2TurnInput,
        compact: bool,
    ) -> Result<(), ProviderAdapterV2Error> {
        let attached = self.validate_thread(&turn_input.provider_thread);
        let continuation = turn_input.message.created_by == OrchestrationV2Actor::Agent
            && turn_input.message.creation_source == OrchestrationV2CreationSource::Provider;
        let adopted = {
            let state = self.state();
            if !attached || state.broken || state.closed {
                return Err(protocol_error(
                    "Muse thread is not attached to this host",
                    None,
                ));
            }
            if state.active.is_some() {
                return Err(ProviderAdapterV2Error::Protocol {
                    driver: MUSE_PROVIDER.to_owned(),
                    detail: "Muse already has an active turn; queue through the orchestrator"
                        .to_owned(),
                    reason: Some(ProviderAdapterFailureReason::PreviousTurnActive),
                    payload: None,
                    cause: None,
                });
            }
            state.wake.as_ref().map(|wake| wake.native_id.clone())
        }
        .filter(|_| continuation);
        if turn_input.runtime_policy.interaction_mode == ProviderInteractionMode::Plan {
            return Err(protocol_error(
                "Muse does not support dedicated Plan mode",
                None,
            ));
        }
        if turn_input.runtime_policy.runtime_mode != self.input.runtime_policy.runtime_mode {
            return Err(protocol_error(
                "Runtime policy changes require a fresh Muse host",
                None,
            ));
        }
        let effort = if continuation {
            None
        } else {
            self.selection_effort(&turn_input.model_selection).await?
        };
        let parts = if compact || continuation {
            Vec::new()
        } else {
            self.prompt(&turn_input.message).await?
        };
        let target_model = if continuation {
            None
        } else {
            self.resolve_model(&turn_input.model_selection).await
        };
        if let Some(model) = target_model.filter(|model| !model.is_empty()) {
            let current = str_field(&self.state().session, "model") == Some(model.as_str());
            if !current {
                self.command(
                    "session/setModel",
                    json!({ "model": { "modelId": model, "providerId": "meta" } }),
                    None,
                )
                .await?;
                self.state().session["model"] = json!(model);
            }
        }
        let (host, native_session_id) = {
            let state = self.state();
            (state.host.clone(), state.native_session_id.clone())
        };
        let native_id = match (adopted, host) {
            (Some(native_id), _) => native_id,
            (None, Some(host)) => host.mint_command_id(),
            (None, None) => {
                return Err(protocol_error(
                    "Muse thread is not attached to this host",
                    None,
                ));
            }
        };
        let mut native_turn_ref = native_ref(&native_id);
        if compact {
            native_turn_ref["strength"] = json!("weak");
        }
        let provider_turn = json!({
            "id": id_allocator::provider_turn(&format!(
                "{}:{}:{native_id}",
                self.options.instance_id,
                native_session_id.unwrap_or_default(),
            )),
            "providerThreadId": id_of(&turn_input.provider_thread),
            "nodeId": turn_input.root_node_id,
            "runAttemptId": turn_input.attempt_id,
            "nativeTurnRef": native_turn_ref,
            "ordinal": turn_input.provider_turn_ordinal,
            "status": "running",
            "startedAt": now_iso(),
            "completedAt": null,
        });
        let turn = ActiveTurn {
            input: turn_input.clone(),
            provider_turn: provider_turn.clone(),
            native_id: native_id.clone(),
            joined: Vec::new(),
            items: Map::new(),
            ordinals: HashMap::new(),
            started: HashMap::new(),
            dirty: Vec::new(),
            settled_requests: HashSet::new(),
            retries: Vec::new(),
            done: watch::channel(false).0,
            todo_plan_id: None,
            next_ordinal: turn_input.provider_turn_ordinal * 100 + 1,
            flush_scheduled: false,
            interrupt_requested: false,
            compact,
        };
        let key = {
            let _permit = self.event_permit.lock().await;
            let (key, held) = {
                let mut state = self.state();
                let first_run_ordinal = turn_input
                    .provider_thread
                    .get("firstRunOrdinal")
                    .and_then(Value::as_u64)
                    .unwrap_or(turn_input.run_ordinal);
                state.thread = Some(turn_input.provider_thread.clone());
                let key = state.insert_turn(turn);
                state.active = Some(key);
                self.events
                    .turn(Some(&turn_input.thread_id), provider_turn.clone());
                self.update_thread(
                    &mut state,
                    json!({
                        "status": "active",
                        "firstRunOrdinal": first_run_ordinal,
                        "lastRunOrdinal": turn_input.run_ordinal,
                    }),
                );
                self.update_session(&mut state, "running", None);
                // Compaction cannot join a running wake, so the wake stays held for its continuation.
                let held = if compact { None } else { state.wake.take() };
                if continuation && held.is_none() {
                    self.finish(
                        &mut state,
                        key,
                        MuseTurnStatus::Completed,
                        None,
                        ThreadDisposition::Reusable,
                        None,
                    );
                    return Ok(());
                }
                if let Some(held) = &held
                    && !continuation
                    && let Some(turn) = state.active_turn_mut()
                {
                    turn.joined.push(held.native_id.clone());
                }
                (key, held)
            };
            for (method, params) in held.map(|held| held.events).unwrap_or_default() {
                if let Err(cause) = self.handle_notification(&method, &params).await {
                    self.fail_host(&mut self.state(), &MuseFailure::Adapter(cause));
                }
            }
            key
        };
        if continuation {
            return Ok(());
        }
        let started = if compact {
            self.start_compaction(key, &native_id).await
        } else {
            self.admit_turn(&turn_input, parts, effort, &native_id)
                .await
        };
        if let Err(error) = &started {
            let _permit = self.event_permit.lock().await;
            self.finish(
                &mut self.state(),
                key,
                MuseTurnStatus::Failed,
                Some(&error_detail(error)),
                ThreadDisposition::Reusable,
                None,
            );
        }
        started
    }

    async fn start_compaction(
        self: &Arc<Self>,
        key: u64,
        native_id: &str,
    ) -> Result<(), ProviderAdapterV2Error> {
        // The turn's terminal reports a declined compaction; only a broken host fails the command.
        let answer = self
            .command("session/compact", json!({}), Some(native_id))
            .await
            .and_then(|value| decode(&MUSE_COMPACT_RESULT, &value));
        let declined = match answer {
            Ok(result) => match str_field(&result, "status").unwrap_or_default() {
                "accepted" => None,
                "noop" => Some(
                    str_field(&result, "reason")
                        .unwrap_or("Muse has no context to compact.")
                        .to_owned(),
                ),
                status => Some(format!(
                    "Muse returned an unsupported compaction status: {status}"
                )),
            },
            Err(error) if self.state().broken => return Err(error),
            Err(error) => Some(error_detail(&error)),
        };
        if let Some(declined) = declined {
            let _permit = self.event_permit.lock().await;
            self.finish(
                &mut self.state(),
                key,
                MuseTurnStatus::Failed,
                Some(&declined),
                ThreadDisposition::Reusable,
                None,
            );
        }
        Ok(())
    }

    async fn admit_turn(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2TurnInput,
        parts: Vec<Value>,
        effort: Option<String>,
        native_id: &str,
    ) -> Result<(), ProviderAdapterV2Error> {
        let app_context: Option<Vec<AppContextEntry>> =
            turn_input.app_context.as_ref().map(|entries| {
                entries
                    .iter()
                    .map(|entry| AppContextEntry {
                        key: entry.key.clone(),
                        text: entry.text.clone(),
                        trusted: entry.trusted,
                    })
                    .collect()
            });
        let agent_instructions = trusted_app_context_instructions(app_context.as_deref());
        let workspace = turn_input.runtime_policy.workspace.as_ref();
        // Resumed sessions retain old roots; pin edits to the current checkouts.
        let mut workspace_roots = vec![self.workspace_root.clone()];
        for root in workspace
            .map(|workspace| workspace.extra_roots.as_slice())
            .unwrap_or_default()
        {
            let canonical = self.services.canonical_path(root).await;
            workspace_roots.push(self.services.workspace_root(&canonical).await);
        }
        let model = non_empty_field(&self.state().session, "model").map(str::to_owned);
        let instructions = build_runtime_instructions(&RuntimeInstructionsInput {
            harness: "Muse Code",
            model: model.as_deref(),
            reasoning_effort: effort.as_deref(),
            runtime_policy: Some(RuntimePolicyFolders {
                cwd: turn_input.runtime_policy.cwd.as_deref(),
                workspace,
            }),
            ..RuntimeInstructionsInput::default()
        });
        let mut input = vec![json!({ "type": "text", "text": instructions })];
        if !agent_instructions.is_empty() {
            input.push(json!({ "type": "text", "text": agent_instructions }));
        }
        input.extend(parts);
        let display_text = match turn_input.message.text.as_str() {
            "" => "Image attachment",
            text => text,
        };
        let mut params = json!({
            "input": input,
            "displayText": display_text,
            "workspaceRoots": workspace_roots,
            "ifBusy": "queue",
        });
        if let Some(effort) = effort.filter(|effort| !effort.is_empty()) {
            params["reasoningEffort"] = json!(effort);
        }
        let result = self.command("turn/start", params, Some(native_id)).await?;
        let result = decode(&MUSE_TURN_START_RESULT, &result)?;
        if str_field(&result, "turnId") != Some(native_id) {
            let _permit = self.event_permit.lock().await;
            self.fail_host(
                &mut self.state(),
                &MuseFailure::Message("Muse admitted an unowned turn".to_owned()),
            );
            return Err(protocol_error(
                "Muse admitted the turn under an unexpected identity",
                None,
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn base64_matches_node() {
        let encoded: Vec<String> = ["", "f", "fo", "foo", "foob"]
            .iter()
            .map(|text| encode_base64(text.as_bytes()))
            .collect();
        assert_eq!(encoded, ["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg=="]);
        assert_eq!(encode_base64(&[0xfb, 0xff, 0xfe]), "+//+");
    }
}
