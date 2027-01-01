#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 3411–4779 (part 9, #2572): the
//! event subscription, the end of the session, the prompts, the session runtime and the driver.
//!
//! Turn operations run as tasks of the session, so a caller that goes away leaves no turn half
//! started. Closing the session ends them.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{StreamExt, stream};
use ortres_shared::js_text::{js_trim, js_trim_start};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::abort_descendants::{
    NewOpenCodeTurn, OnDrop, OpenCodeFailure, OpenCodeSession, OpenCodeSessionTimeouts,
    id_allocator, id_of, lock, permission_json, permission_ruleset, set_by_id, settle, settled,
    spread, str_field,
};
use super::active_open_code_turn::{
    ActiveOpenCodeTurn, OpenCodeAdapterV2Options, OpenCodeAdmissionAction, OpenCodeAdmissionSignal,
    OpenCodeFlavor, OpenCodeLogWarning, OpenCodeMoveSessionInput, OpenCodePromptAdmission,
    OpenCodeProtocolLogEvent, OpenCodeThreadFields, OpenCodeThreadState,
    advance_open_code_prompt_admission, cancel_open_code_prompt_admission, comparable_directory,
    date_time_from_epoch, is_compaction_summary, native_thread_id, now_iso, protocol_error,
};
use super::handle_message_updated::held_prompt_ids;
use super::resolve_session_owner::{
    OpenCodeTurnTerminal, is_active_turn, prompt_admission_is_current, turn_is_live,
};
use super::sdk_response_for_raw_log::{
    open_code_boundary_after_provider_turn, sdk_response_for_raw_log,
};
use super::settle_launched_subagents::native_questions;
use super::task_session_id::{
    MakeProviderThreadInput, OpenCodeAdapterServices, OpenCodeAdapterV2, OpenCodeProviderHost,
    OpenCodeSessionContext, OpenCodeSubscribeFn, OpenedOpenCodeSession,
    is_open_code_prompt_rejected, make_open_code_adapter_v2, make_provider_thread,
};
use super::{
    OPEN_CODE_PROVIDER_CAPABILITIES_V2, OPENCODE_STOP_CONFIRM_TIMEOUT, TerminalTurnStatus,
    make_open_code_message_id,
};
use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::provider_adapter_error::{ProviderAdapterFailureReason, ProviderAdapterV2Error};
use crate::provider_adapter_input::{
    OrchestrationV2Actor, OrchestrationV2CreationSource, ProviderAdapterV2EnsureThreadInput,
    ProviderAdapterV2InterruptInput, ProviderAdapterV2ResumeTurnInput,
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage,
    resume_turn_input,
};
use crate::provider_core::server_app_context::{AppContextEntry, trusted_app_context_instructions};
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_core::server_id_allocator::IdAllocatorV2;
use crate::provider_core::server_inference_gateway::InferenceGatewayAccess;
use crate::provider_core::server_instance_environment::{
    ProviderInstanceEnvironmentVariable, merge_provider_instance_environment,
};
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderSession, OrchestrationV2ProviderThread, ProviderAdapterV2EventStream,
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2RollbackTarget,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2ThreadSnapshot,
};
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use crate::provider_core::server_runtime_instructions::build_runtime_instructions;
use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::EventNdjsonWriteFn;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_opencode::server_gateway_source::make_open_code_gateway_source;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    CreateOpenCodeSdkClientInput, OpenCodeRuntime, open_code_sdk_client_config, open_code_variant,
    to_open_code_file_parts, to_open_code_question_answers,
};
use crate::provider_opencode::server_open_code_runtime::{
    OpenCodeFileAttachment, OpenCodeRuntimeError, ParsedOpenCodeModelSlug,
    parse_open_code_model_slug, to_open_code_permission_reply,
};
use crate::provider_opencode::server_open_code_runtime_inventory::load_open_code_commands;
use crate::provider_opencode::server_open_code_sdk_client::create_open_code_subscribe;
use crate::provider_opencode::server_open_code_server_owner::OpenCodeServerOwner;
use crate::provider_opencode::settings::OpenCodeSettings;
use crate::provider_options::get_model_selection_string_option_value;
use crate::server_attachment_prompt::provider_message_text_with_attachment_paths;
use crate::server_mcp_provider_sessions::McpProviderSessions;

type EventStream = BoxStream<'static, Result<Value, OpenCodeRuntimeError>>;
type OperationResult<T> = Result<T, OpenCodeFailure>;

/// `makeProviderFailure({ cause, class: "provider_error" })`.
fn failure_of(cause: &OpenCodeFailure) -> OrchestrationV2ProviderFailure {
    make_provider_failure(&ProviderFailureInput {
        cause: Some(&cause.to_cause()),
        class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
        ..ProviderFailureInput::default()
    })
}

/// `/^\/(\S+)(?:\s+([\s\S]*))?$/` on trimmed text: the command's name and its arguments.
fn slash_command(text: &str) -> Option<(&str, &str)> {
    let command = js_trim(text).strip_prefix('/')?;
    let end = command
        .char_indices()
        .find(|(_, character)| js_trim(character.encode_utf8(&mut [0; 4])).is_empty())
        .map_or(command.len(), |(index, _)| index);
    let (name, arguments) = command.split_at(end);
    (!name.is_empty()).then(|| (name, js_trim_start(arguments)))
}

/// `toOpenCodeFileParts` over `ChatAttachment` values, as the SDK's `FilePartInput`.
fn file_parts(
    attachments: &[Value],
    resolve_attachment_path: &dyn Fn(&Value) -> Option<String>,
) -> Vec<Value> {
    let text = |attachment: &Value, key| str_field(attachment, key).unwrap_or_default().to_owned();
    attachments
        .iter()
        .flat_map(|attachment| {
            let file = OpenCodeFileAttachment {
                attachment_type: text(attachment, "type"),
                is_pasted_text: attachment["source"]["_tag"] == "pasted-text",
                mime_type: text(attachment, "mimeType"),
                name: text(attachment, "name"),
                size_bytes: attachment["sizeBytes"].as_i64().unwrap_or_default(),
            };
            to_open_code_file_parts(Some(&[file]), &|_| resolve_attachment_path(attachment))
        })
        .map(|part| {
            json!({ "type": "file", "mime": part.mime, "filename": part.filename, "url": part.url })
        })
        .collect()
}

fn policy_json(policy: &ProviderAdapterV2RuntimePolicy) -> Value {
    serde_json::to_value(policy).unwrap_or_default()
}

/// A prompt on its way to OpenCode.
struct PromptSubmission {
    state: Arc<OpenCodeThreadState>,
    turn: Arc<ActiveOpenCodeTurn>,
    session_id: String,
    message_id: String,
    model: ParsedOpenCodeModelSlug,
    parts: Vec<Value>,
    abort: watch::Sender<bool>,
    message_text: String,
}

impl OpenCodeSession {
    /// The end of the event stream or of the server: nothing can finish the open turns any more.
    async fn fail_open_turns(&self, detail: &str) {
        let terminal = self.fail_native_stream(detail);
        for state in self.threads() {
            let turn = {
                let mut fields = lock(&state.state);
                // No continuation can admit a wake this stream will never finish.
                fields.wake = None;
                fields.active_turn.clone()
            };
            if let Some(turn) = turn {
                let terminal = Some(terminal.clone());
                self.finalize_turn(&state, &turn, TerminalTurnStatus::Failed, terminal)
                    .await;
            }
            let settled = self
                .settle_launched_subagents(
                    &state.native_session_id,
                    Some(TerminalTurnStatus::Failed),
                )
                .await;
            self.log_ignored(
                "OpenCode subagent settlement failed.",
                settled.map_err(Into::into),
            );
        }
    }

    async fn read_events(self: Arc<Self>, mut events: EventStream) {
        let failure = loop {
            match events.next().await {
                None => break None,
                Some(Err(error)) => break Some(error),
                Some(Ok(event)) => {
                    if let Err(error) = self.handle_event(event).await {
                        break Some(error);
                    }
                }
            }
        };
        {
            let mut session = self.state();
            session.busy_session_ids.clear();
            session.unstarted_session_ids.clear();
            session.session_error_outcomes.clear();
            if session.closing {
                return;
            }
        }
        let detail = failure.map_or_else(
            || format!("{} event stream ended unexpectedly.", self.name()),
            |error| error.detail,
        );
        self.fail_open_turns(&detail).await;
        self.events.end();
    }

    async fn watch_exit(self: Arc<Self>, exit_code: BoxFuture<'static, i64>) {
        let code = exit_code.await;
        if !self.state().closing {
            let detail = format!("{} server exited unexpectedly ({code}).", self.name());
            self.fail_open_turns(&detail).await;
            // The event stream of a dead server can stay open. Without this the session stays in
            // use and every later turn goes to an address nobody answers.
            self.events.end();
        }
    }

    /// The setup of `openSession` from line 1312 on.
    pub async fn open(
        mut context: OpenCodeSessionContext,
        timeouts: OpenCodeSessionTimeouts,
    ) -> Result<Arc<OpenCodeSessionRuntime>, OpenCodeRuntimeError> {
        let now = now_iso();
        let provider_session = json!({
            "id": context.input.provider_session_id,
            "driver": context.flavor.text.driver,
            "providerInstanceId": context.options.instance_id,
            "status": "ready",
            "cwd": context.cwd,
            "model": context.input.model_selection.model,
            "capabilities": *OPEN_CODE_PROVIDER_CAPABILITIES_V2,
            "createdAt": now,
            "updatedAt": now,
            "lastError": null,
        });
        let subscribe = Arc::clone(&context.subscribe);
        let exit_code = context.exit_code.take().filter(|_| !context.external);
        let session = Arc::new(Self::new(context, provider_session, timeouts));
        let log = &session.context.log_protocol_event;
        log(OpenCodeProtocolLogEvent {
            direction: "outgoing",
            message_kind: "request",
            method: "event.subscribe".to_owned(),
            payload: json!({}),
        })
        .await;
        let events = subscribe().await?;
        log(OpenCodeProtocolLogEvent {
            direction: "incoming",
            message_kind: "response",
            method: "event.subscribe".to_owned(),
            payload: sdk_response_for_raw_log(&json!({ "stream": null })),
        })
        .await;
        session.spawn(Arc::clone(&session).read_events(events));
        if let Some(exit_code) = exit_code {
            session.spawn(Arc::clone(&session).watch_exit(exit_code));
        }
        Ok(Arc::new(OpenCodeSessionRuntime { session }))
    }

    /// The T3 thread a native session works for, which `gateway.attributeSessions` asks for.
    pub fn app_thread_id_of(&self, session_id: &str) -> Option<String> {
        let owner = self.state().session_owner(session_id).cloned()?;
        let fields = lock(&owner.state);
        str_field(&fields.provider_thread, "appThreadId").map(str::to_owned)
    }

    /// Ends the session's scope: its finalizers, last to first.
    pub async fn close(self: &Arc<Self>) {
        self.closing
            .get_or_init(|| async {
                let session = Arc::clone(self);
                // On its own task, so a dropped caller cannot leave the scope half closed.
                let _ = tokio::spawn(async move { session.end_scope().await }).await;
            })
            .await;
    }

    async fn end_scope(&self) {
        self.state().closing = true;
        for state in self.threads() {
            lock(&state.state).wake = None;
        }
        // A server this session does not own outlives it, so its native work must stop here.
        if self.context.external || self.context.shared {
            let roots = self.threads().into_iter();
            stream::iter(roots.filter(|state| state.parent_subagent.is_none()))
                .for_each_concurrent(
                    8,
                    |state| async move { self.abort_native_work(&state).await },
                )
                .await;
        }
        let tasks = {
            let mut session = self.state();
            session.closed = true;
            std::mem::take(&mut session.tasks)
        };
        for task in tasks {
            task.abort();
        }
        let finalizers = std::mem::take(&mut *lock(&self.finalizers));
        for finalizer in finalizers.into_iter().rev() {
            finalizer.await;
        }
    }

    async fn abort_native_work(&self, state: &OpenCodeThreadState) {
        const FAILED: &str = "OpenCode session abort failed while closing.";
        let limit = self.timeouts.close;
        let root = tokio::time::timeout(limit, self.abort_root_session(state)).await;
        self.log_ignored(FAILED, root.unwrap_or(Err(OpenCodeFailure::Timeout)));
        let descendants = self.abort_descendants(&state.native_session_id);
        let descendants = tokio::time::timeout(limit, descendants).await;
        self.log_ignored(FAILED, descendants.unwrap_or(Err(OpenCodeFailure::Timeout)));
    }

    /// `registerThread` without an app thread of its own.
    fn register_thread(
        &self,
        native_session: &Value,
        provider_thread: Value,
        app_thread: Option<Value>,
    ) -> Arc<OpenCodeThreadState> {
        let session_id = id_of(native_session);
        let permission = permission_ruleset(native_session.get("permission"));
        let mut session = self.state();
        if let Some(existing) = session.thread(session_id) {
            let mut fields = lock(&existing.state);
            fields.provider_thread = provider_thread;
            if app_thread.is_some() {
                fields.app_thread = app_thread;
            }
            if let Some(permission) = permission {
                fields.permission = permission;
            }
            return Arc::clone(existing);
        }
        let parent_subagent = session
            .subagents_by_child_session_id
            .get(session_id)
            .cloned();
        let inherited_permission = parent_subagent
            .as_ref()
            .map(|parent| lock(&parent.parent_state.state).permission.clone())
            .unwrap_or_default();
        let state = Arc::new(OpenCodeThreadState {
            native_session_id: session_id.to_owned(),
            parent_subagent,
            lifecycle_permit: tokio::sync::Mutex::new(()),
            state: Mutex::new(OpenCodeThreadFields {
                provider_thread,
                app_thread,
                active_turn: None,
                provider_turns: Vec::new(),
                runtime_requests: Vec::new(),
                message_roles: HashMap::new(),
                user_message_ids: Vec::new(),
                next_child_turn_ordinal: Some(1),
                next_admission_generation: 1,
                wake: None,
                permission: permission.unwrap_or_default(),
                inherited_permission,
            }),
        });
        session.set_thread(Arc::clone(&state));
        state
    }

    /// `applyPermissionRules`. OpenCode copies parent rules into a child only at creation, so
    /// children are updated here too.
    async fn apply_permission_rules(
        &self,
        state: &Arc<OpenCodeThreadState>,
        policy: &Value,
    ) -> Result<(), OpenCodeRuntimeError> {
        let parent_rules = self.permission_rules(policy);
        let mut pending = vec![Arc::clone(state)];
        while let Some(target) = pending.pop() {
            let is_child = target.parent_subagent.is_some();
            let (previous, inherited) = {
                let fields = lock(&target.state);
                (
                    fields.permission.clone(),
                    fields.inherited_permission.clone(),
                )
            };
            let permission = if is_child {
                self.child_permission_rules(policy, &previous, &inherited)
            } else {
                parent_rules.clone()
            };
            if permission != previous {
                self.sdk_call(
                    "session.update",
                    json!({
                        "sessionID": target.native_session_id,
                        "permission": permission_json(&permission),
                    }),
                )
                .await?;
                lock(&target.state).permission = permission;
            }
            if is_child {
                lock(&target.state).inherited_permission = parent_rules.clone();
            }
            pending.extend(self.threads().into_iter().filter(|child| {
                child
                    .parent_subagent
                    .as_ref()
                    .is_some_and(|parent| Arc::ptr_eq(&parent.parent_state, &target))
            }));
        }
        Ok(())
    }

    /// The text and file parts of a user message; `None` when it has neither.
    fn message_parts(&self, message: &ProviderAdapterV2TurnMessage) -> Option<Vec<Value>> {
        let host = &self.context.host;
        let resolve_attachment_path =
            |attachment: &Value| (host.resolve_attachment_path)(attachment);
        let extracted = host.resolve_extracted_text_path.as_ref();
        let resolve_extracted = extracted.map(|resolve| move |id: &str| resolve(id));
        let text = provider_message_text_with_attachment_paths(
            &message.text,
            &message.attachments,
            &resolve_attachment_path,
            resolve_extracted
                .as_ref()
                .map(|resolve| resolve as &dyn Fn(&str) -> Option<String>),
        );
        // Models refuse a prompt with a NUL, and the session would keep it in its history.
        let text = text.replace('\0', "");
        let text = js_trim(&text);
        let mut parts = Vec::new();
        if !text.is_empty() {
            parts.push(json!({ "type": "text", "text": text }));
        }
        parts.extend(file_parts(&message.attachments, &resolve_attachment_path));
        (!parts.is_empty()).then_some(parts)
    }

    /// `readSnapshot`.
    async fn read_snapshot(
        &self,
        provider_thread: &Value,
    ) -> OperationResult<ProviderAdapterV2ThreadSnapshot> {
        let session_id = native_thread_id(provider_thread)?;
        let parameters = json!({ "sessionID": session_id });
        let native_session = self.sdk_data("session.get", parameters.clone()).await?;
        let mut native_messages = match self.sdk_data("session.messages", parameters).await? {
            Value::Array(messages) => messages,
            _ => Vec::new(),
        };
        // Reverted records remain in messages; stop at the revert marker to avoid resurrecting
        // work.
        if let Some(reverted) = str_field(&native_session["revert"], "messageID")
            && let Some(end) = native_messages
                .iter()
                .position(|entry| id_of(&entry["info"]) == reverted)
        {
            native_messages.truncate(end);
        }
        let now = now_iso();
        let thread_id = str_field(provider_thread, "appThreadId")
            .unwrap_or(&self.context.input.thread_id)
            .to_owned();
        let messages = native_messages
            .iter()
            .filter_map(|entry| self.snapshot_message(entry, &thread_id, &now))
            .collect();
        let head = native_messages
            .iter()
            .rfind(|entry| entry["info"]["role"] == "user")
            .map(|entry| self.provider_ref(id_of(&entry["info"]), "weak"));
        let runtime_requests = self
            .thread(&session_id)
            .map(|state| lock(&state.state).runtime_requests.clone())
            .unwrap_or_default();
        Ok(ProviderAdapterV2ThreadSnapshot {
            provider_thread: spread(
                provider_thread,
                json!({
                    "providerSessionId": self.context.input.provider_session_id,
                    "nativeConversationHeadRef": head,
                    "status": "idle",
                    "updatedAt": now,
                }),
            ),
            messages,
            reasoning_message_ids: None,
            runtime_requests,
            provider_payload: Some(Value::Array(native_messages)),
        })
    }

    fn snapshot_message(&self, entry: &Value, thread_id: &str, now: &str) -> Option<Value> {
        let info = &entry["info"];
        if is_compaction_summary(info) {
            return None;
        }
        let texts: Vec<&str> = entry["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "text")
            .filter(|part| part["ignored"] != true && part["synthetic"] != true)
            .filter_map(|part| str_field(part, "text"))
            .collect();
        let text = texts.join("\n");
        if text.is_empty() {
            return None;
        }
        let created_at = date_time_from_epoch(info["time"].get("created"), now);
        let updated_at = if info["role"] == "assistant" {
            date_time_from_epoch(info["time"].get("completed"), &created_at)
        } else {
            created_at.clone()
        };
        Some(json!({
            "createdBy": if info["role"] == "user" { "user" } else { "agent" },
            "creationSource": "provider",
            "id": id_allocator::message(&self.driver, id_of(info)),
            "threadId": thread_id,
            "runId": null,
            "nodeId": null,
            "role": info["role"],
            "text": text,
            "attachments": [],
            "streaming": false,
            "createdAt": created_at,
            "updatedAt": updated_at,
        }))
    }

    /// `turnPromptOptions`. OpenCode runs each step with the agent and system prompt of the latest
    /// user message, so every prompt in a turn, steers included, repeats them.
    fn turn_prompt_options(&self, turn: &ActiveOpenCodeTurn) -> (Value, Option<String>) {
        let flavor = &self.context.flavor.text;
        let selection = &turn.model_selection;
        let agent =
            get_model_selection_string_option_value(Some(selection), flavor.agent_option_id)
                .or_else(|| {
                    (turn.runtime_policy["interactionMode"] == "plan").then(|| "plan".to_owned())
                });
        let runtime_instructions = build_runtime_instructions(
            flavor.name,
            Some(&selection.model),
            None,
            None,
            None,
            Some(&turn.runtime_policy),
        );
        let system: Vec<&str> = [
            self.context.orchestration_system_prompt.as_str(),
            &runtime_instructions,
            &turn.agent_instructions,
        ]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect();
        let mut options = json!({ "system": system.join("\n\n") });
        if let Some(agent) = agent {
            options["agent"] = json!(agent);
        }
        let variant = open_code_variant(selection, Some(flavor.variant_option_id));
        (options, variant)
    }

    /// `sdkCall` that ends when `abort` fires.
    async fn abortable_call(
        &self,
        method: &'static str,
        parameters: Value,
        abort: &watch::Sender<bool>,
    ) -> Result<Value, OpenCodeRuntimeError> {
        const ABORTED: &str = "This operation was aborted";
        tokio::select! {
            biased;
            () = settled(abort) => Err(OpenCodeRuntimeError::with_cause(method, ABORTED, ABORTED)),
            response = self.sdk_call(method, parameters) => response,
        }
    }

    /// `submitPrompt`. Native commands await generation; user-message receipts admit their
    /// background requests.
    async fn submit_prompt(self: &Arc<Self>, prompt: PromptSubmission) -> OperationResult<()> {
        let (options, variant) = self.turn_prompt_options(&prompt.turn);
        let variant = tokio::select! {
            biased;
            () = settled(&prompt.abort) => variant,
            resolved = self.resolve_variant(&prompt.model, variant.as_deref()) => resolved,
        };
        let command = match slash_command(&prompt.message_text) {
            None => None,
            Some((name, arguments)) => {
                let commands = load_open_code_commands(&self.context.client);
                let commands = tokio::time::timeout(self.timeouts.native_call, commands).await;
                let commands = commands.ok().and_then(Result::ok).unwrap_or_default();
                let is_known = commands.iter().any(|command| command.name == name);
                is_known.then(|| (name.to_owned(), arguments.to_owned()))
            }
        };
        let Some((name, arguments)) = command else {
            let mut payload = spread(
                &options,
                json!({
                    "sessionID": prompt.session_id,
                    "messageID": prompt.message_id,
                    "model": {
                        "providerID": prompt.model.provider_id,
                        "modelID": prompt.model.model_id,
                    },
                    "parts": prompt.parts,
                }),
            );
            if let Some(variant) = variant {
                payload["variant"] = json!(variant);
            }
            self.abortable_call("session.promptAsync", payload, &prompt.abort)
                .await?;
            return Ok(());
        };
        let files: Vec<&Value> = prompt
            .parts
            .iter()
            .filter(|part| part["type"] == "file")
            .collect();
        let mut payload = json!({
            "sessionID": prompt.session_id,
            "messageID": prompt.message_id,
            "command": name,
            "arguments": arguments,
            "model": format!("{}/{}", prompt.model.provider_id, prompt.model.model_id),
            "parts": files,
        });
        if let Some(agent) = str_field(&options, "agent").filter(|agent| !agent.is_empty()) {
            payload["agent"] = json!(agent);
        }
        if let Some(variant) = variant.filter(|variant| !variant.is_empty()) {
            payload["variant"] = json!(variant);
        }
        self.submit_command(prompt, payload).await
    }

    async fn submit_command(
        self: &Arc<Self>,
        prompt: PromptSubmission,
        payload: Value,
    ) -> OperationResult<()> {
        let receipt = watch::Sender::new(false);
        {
            let mut session = self.state();
            session
                .command_receipts
                .insert(prompt.message_id.clone(), receipt.clone());
            session
                .command_controllers
                .entry(prompt.session_id.clone())
                .or_default()
                .push(prompt.abort.clone());
        }
        let generation = lock(&prompt.turn.admission).generation;
        let prompt = Arc::new(prompt);
        let request = {
            let (session, prompt, receipt) =
                (Arc::clone(self), Arc::clone(&prompt), receipt.clone());
            self.spawn(async move {
                let _receipt = OnDrop::new(|| session.forget_command(&prompt));
                let result = session
                    .abortable_call("session.command", payload, &prompt.abort)
                    .await;
                let Err(cause) = result else {
                    return Ok(());
                };
                let cause = OpenCodeFailure::from(cause);
                // OpenCode answers only when generation ends; once admitted, the event stream owns
                // the outcome.
                let is_handled = *receipt.borrow()
                    || *prompt.abort.borrow()
                    || lock(&prompt.turn.state).finalized
                    || lock(&prompt.turn.admission).generation != generation;
                if !is_handled {
                    session.fail_turn(&prompt.state, &prompt.turn, &cause).await;
                }
                Err(cause)
            })
        };
        let Some(request) = request else {
            self.forget_command(&prompt);
            return Err(self.stopped());
        };
        let admitted = async {
            tokio::select! {
                biased;
                result = request => result.unwrap_or_else(|_| Err(self.stopped())),
                () = settled(&receipt) => Ok(()),
            }
        };
        if let Ok(result) = tokio::time::timeout(self.timeouts.native_call, admitted).await {
            return result;
        }
        let error = OpenCodeFailure::Runtime(OpenCodeRuntimeError::with_cause(
            "session.command",
            format!(
                "{} command admission did not complete within 10 seconds.",
                self.name()
            ),
            "Operation timed out",
        ));
        settle(&prompt.abort);
        self.fail_turn(&prompt.state, &prompt.turn, &error).await;
        Err(error)
    }

    fn forget_command(&self, prompt: &PromptSubmission) {
        let mut session = self.state();
        session.command_receipts.remove(&prompt.message_id);
        if let Some(controllers) = session.command_controllers.get_mut(&prompt.session_id) {
            controllers.retain(|controller| !controller.same_channel(&prompt.abort));
            if controllers.is_empty() {
                session.command_controllers.remove(&prompt.session_id);
            }
        }
    }

    /// Aborts the commands of `session_id` still waiting for OpenCode's answer.
    fn abort_commands(&self, session_id: &str) {
        let session = self.state();
        for controller in session
            .command_controllers
            .get(session_id)
            .into_iter()
            .flatten()
        {
            settle(controller);
        }
    }

    /// `finalizeTurn(state, turn, "failed", { failure: makeProviderFailure({ cause }) })`.
    async fn fail_turn(
        &self,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
        cause: &OpenCodeFailure,
    ) {
        let terminal = Some(OpenCodeTurnTerminal::reusable(failure_of(cause)));
        self.finalize_turn(state, turn, TerminalTurnStatus::Failed, terminal)
            .await;
    }

    fn protocol_error(&self, detail: impl Into<String>) -> OpenCodeFailure {
        protocol_error(&self.driver, detail, None).into()
    }

    /// The product this session runs, which its errors name.
    fn name(&self) -> &'static str {
        self.context.flavor.text.name
    }

    fn stream_ended(&self) -> OpenCodeFailure {
        self.protocol_error(format!(
            "{} event stream has ended; reconnect the provider session before starting another turn.",
            self.name()
        ))
    }

    fn stopped(&self) -> OpenCodeFailure {
        let driver = self.driver.clone();
        ProviderAdapterV2Error::SessionStopped { driver }.into()
    }

    /// Runs `operation` as a task of the session.
    async fn run<T: Send + 'static>(
        &self,
        operation: impl Future<Output = OperationResult<T>> + Send + 'static,
    ) -> OperationResult<T> {
        match self.spawn(operation) {
            Some(task) => task.await.unwrap_or_else(|_| Err(self.stopped())),
            None => Err(self.stopped()),
        }
    }

    /// Logs a failed operation; the error it raises may not keep all of it.
    fn log_failed_operation(&self, operation: &str, failure: &OpenCodeFailure) {
        self.log_warning(
            "orchestration-v2.opencode-operation-failed",
            json!({
                "operation": operation,
                "threadId": self.context.input.thread_id,
                "cause": failure.to_cause(),
            }),
        );
    }

    fn message_id(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        make_open_code_message_id(&self.context.message_id_clock, now, |max| {
            uuid::Uuid::new_v4().as_u128() as usize % (max + 1)
        })
    }

    fn previous_turn_active(&self, provider_thread: &Value) -> OpenCodeFailure {
        let thread_id = id_of(provider_thread);
        ProviderAdapterV2Error::Protocol {
            driver: self.driver.clone(),
            detail: format!(
                "{} provider thread {thread_id} already has an active turn",
                self.name()
            ),
            reason: Some(ProviderAdapterFailureReason::PreviousTurnActive),
            payload: None,
            cause: None,
        }
        .into()
    }

    fn parse_model(&self, model: &str) -> OperationResult<ParsedOpenCodeModelSlug> {
        parse_open_code_model_slug(Some(model)).ok_or_else(|| {
            self.protocol_error(format!(
                "{} model '{model}' must use provider/model format",
                self.name()
            ))
        })
    }

    async fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> OperationResult<Value> {
        let existing = input.existing_provider_thread;
        if let Some(existing) = &existing
            && !existing["nativeThreadRef"].is_null()
        {
            return self.resume_thread(existing, None).await;
        }
        let permission = self.permission_rules(&policy_json(&input.runtime_policy));
        // OpenCode generates a title only when session.create leaves it unset.
        let native_session = self
            .sdk_data(
                "session.create",
                json!({ "permission": permission_json(&permission) }),
            )
            .await?;
        let created = make_provider_thread(MakeProviderThreadInput {
            driver: &self.driver,
            provider_instance_id: &self.context.options.instance_id,
            provider_session_id: Some(&self.context.input.provider_session_id),
            app_thread_id: Some(&input.thread_id),
            owner_node_id: None,
            native_session: &native_session,
            forked_from: None,
            now: &now_iso(),
        });
        let provider_thread = match existing {
            None => created,
            Some(existing) => spread(
                &existing,
                json!({
                    "providerSessionId": self.context.input.provider_session_id,
                    "nativeThreadRef": created["nativeThreadRef"],
                    "nativeConversationHeadRef": created["nativeConversationHeadRef"],
                    "status": created["status"],
                    "updatedAt": created["updatedAt"],
                }),
            ),
        };
        let state = self.register_thread(&native_session, provider_thread.clone(), None);
        lock(&state.state).permission = permission;
        Ok(provider_thread)
    }

    async fn resume_thread(
        &self,
        provider_thread: &Value,
        policy: Option<&ProviderAdapterV2RuntimePolicy>,
    ) -> OperationResult<Value> {
        let session_id = native_thread_id(provider_thread)?;
        let native_session = self
            .sdk_data("session.get", json!({ "sessionID": session_id }))
            .await?;
        let directory = str_field(&native_session, "directory").unwrap_or_default();
        let cwd = &self.context.cwd;
        if let Some(move_session) = &self.context.flavor.move_session
            && comparable_directory(directory) != comparable_directory(cwd)
        {
            move_session(OpenCodeMoveSessionInput {
                url: self.context.url.clone(),
                server_password: self.context.server_password.clone(),
                session_id,
                directory: cwd.clone(),
            })
            .await?;
        }
        let provider_thread = spread(
            provider_thread,
            json!({
                "providerSessionId": self.context.input.provider_session_id,
                "status": "idle",
                "updatedAt":
                    date_time_from_epoch(native_session["time"].get("updated"), &now_iso()),
            }),
        );
        let state = self.register_thread(&native_session, provider_thread.clone(), None);
        if let Some(policy) = policy {
            self.apply_permission_rules(&state, &policy_json(policy))
                .await?;
        }
        Ok(provider_thread)
    }

    /// Installs `turn` and replays what a wake held. Returns whether a wake was taken.
    async fn install_turn(
        self: &Arc<Self>,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
        input: &ProviderAdapterV2TurnInput,
        is_continuation: bool,
    ) -> OperationResult<()> {
        let _lifecycle = state.lifecycle_permit.lock().await;
        let candidate = lock(&state.state).wake.clone();
        if !is_continuation
            && let Some(candidate) = candidate
            && !lock(&candidate.state).offered
        {
            // A noReply prompt saves a user message and never runs; OpenCode queues a
            // prompt behind a loop that did start, so the foreground submits either way.
            if self.wake_admission(&candidate).await.is_none() {
                let mut fields = lock(&state.state);
                if fields
                    .wake
                    .as_ref()
                    .is_some_and(|wake| Arc::ptr_eq(wake, &candidate))
                {
                    fields.wake = None;
                }
            }
        }
        let _events = self.event_permit.lock().await;
        let wake = {
            // Checked and installed under one lock, so the end of the stream finds the turn.
            let session = self.state();
            if session.has_ended() {
                return Err(self.stream_ended());
            }
            let mut fields = lock(&state.state);
            if fields.active_turn.is_some() {
                return Err(self.previous_turn_active(&input.provider_thread));
            }
            let wake = fields.wake.take();
            fields.app_thread = Some(input.app_thread.clone());
            fields.active_turn = Some(Arc::clone(turn));
            let mut active = lock(&turn.state);
            if !is_continuation {
                active.prior_wake_settled =
                    wake.as_ref().map(|wake| lock(&wake.state).settled.clone());
            }
            set_by_id(&mut fields.provider_turns, active.provider_turn.clone());
            wake
        };
        self.emit_provider_turn(state, turn, "running", None);
        let first_run_ordinal = lock(&state.state).provider_thread["firstRunOrdinal"].clone();
        self.update_provider_thread(
            state,
            json!({
                "status": "active",
                "firstRunOrdinal": if first_run_ordinal.is_null() {
                    json!(input.run_ordinal)
                } else {
                    first_run_ordinal
                },
                "lastRunOrdinal": input.run_ordinal,
            }),
        );
        self.update_provider_session("running", None);
        let Some(wake) = wake else {
            // Stop or a newer turn took the wake first; nothing is left to run.
            if is_continuation {
                self.finalize_turn(state, turn, TerminalTurnStatus::Completed, None)
                    .await;
            }
            return Ok(());
        };
        let events = lock(&wake.state).events.clone();
        let session_id = state.native_session_id.as_str();
        if !is_continuation {
            lock(&turn.state)
                .prior_wake_prompt_ids
                .extend(held_prompt_ids(&events, session_id));
        }
        let historical_root = (!is_continuation).then_some(session_id);
        for event in &events {
            // Work held after this turn settles is a later result; it starts its own wake.
            let replay = async {
                if is_active_turn(state, turn) {
                    self.route_event(event, historical_root).await
                } else {
                    self.accept_event(event).await
                }
            };
            let failure = match tokio::time::timeout(self.timeouts.native_call, replay).await {
                Ok(Ok(())) => continue,
                Ok(Err(error)) => error.into(),
                Err(elapsed) => elapsed.into(),
            };
            if is_active_turn(state, turn) {
                self.fail_replay(state, turn).await;
            }
            return Err(failure);
        }
        Ok(())
    }

    async fn fail_replay(&self, state: &Arc<OpenCodeThreadState>, turn: &Arc<ActiveOpenCodeTurn>) {
        {
            let active = lock(&turn.state);
            if let Some(abort) = &active.admission_abort_controller {
                settle(abort);
            }
            settle(&active.admission_settled);
        }
        let terminal = self.fail_native_stream(&format!(
            "{} buffered replay failed; reconnect the provider session.",
            self.name()
        ));
        let cleanup = self
            .cleanup_session_work(state, self.abort_root_session(state))
            .await;
        self.log_ignored("OpenCode replay cleanup failed.", cleanup);
        self.finalize_turn(state, turn, TerminalTurnStatus::Failed, Some(terminal))
            .await;
    }

    async fn start_turn(
        self: &Arc<Self>,
        input: ProviderAdapterV2TurnInput,
        is_continuation: bool,
    ) -> OperationResult<()> {
        if self.state().has_ended() {
            return Err(self.stream_ended());
        }
        let session_id = native_thread_id(&input.provider_thread)?;
        let Some(state) = self.thread(&session_id) else {
            return Err(self.protocol_error(format!(
                "{} session {session_id} is not registered",
                self.name()
            )));
        };
        if lock(&state.state).active_turn.is_some() {
            return Err(self.previous_turn_active(&input.provider_thread));
        }
        let model = self.parse_model(&input.model_selection.model)?;
        let runtime_policy = policy_json(&input.runtime_policy);
        self.apply_permission_rules(&state, &runtime_policy).await?;
        // A continuation admits a wake OpenCode is already running, so it sends no prompt.
        let is_compaction = !is_continuation
            && js_trim(&input.message.text) == "/compact"
            && input.message.attachments.is_empty();
        let parts = if is_compaction || is_continuation || input.resume == Some(true) {
            Vec::new()
        } else {
            self.message_parts(&input.message).ok_or_else(|| {
                self.protocol_error(format!(
                    "{} turns require text or at least one valid attachment",
                    self.name()
                ))
            })?
        };
        let started_at = now_iso();
        let native_turn_id = format!("{session_id}:attempt:{}", input.attempt_id);
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let provider_turn = json!({
            "id": id_allocator::provider_turn(&self.driver, &native_turn_id),
            "providerThreadId": provider_thread_id,
            "nodeId": input.root_node_id,
            "runAttemptId": input.attempt_id,
            "nativeTurnRef": self.provider_ref(&native_turn_id, "weak"),
            "ordinal": input.provider_turn_ordinal,
            "status": "running",
            "startedAt": started_at,
            "completedAt": null,
        });
        let app_context: Option<Vec<AppContextEntry>> = input.app_context.as_ref().map(|entries| {
            entries
                .iter()
                .map(|entry| AppContextEntry {
                    key: entry.key.clone(),
                    text: entry.text.clone(),
                    trusted: entry.trusted,
                })
                .collect()
        });
        let admission_message_id = (!is_continuation).then(|| self.message_id());
        let abort = watch::Sender::new(false);
        let generation = self.next_admission_generation(&state);
        let turn = NewOpenCodeTurn {
            is_root: true,
            thread_id: input.thread_id.clone(),
            run_id: Some(input.run_id.clone()),
            root_node_id: input.root_node_id.clone(),
            app_thread: input.app_thread.clone(),
            model_selection: input.model_selection.clone(),
            runtime_policy,
            agent_instructions: trusted_app_context_instructions(app_context.as_deref()),
            provider_thread_id,
            run_ordinal: i64::try_from(input.run_ordinal).unwrap_or(i64::MAX),
            started_at,
            provider_turn,
            next_item_ordinal: i64::try_from(input.provider_turn_ordinal)
                .unwrap_or_default()
                .saturating_mul(100)
                .saturating_add(1),
            native_user_message_id: None,
            admission_message_id: admission_message_id.clone(),
            admission: OpenCodePromptAdmission {
                generation,
                pending: !is_compaction && !is_continuation,
                accepted: is_compaction || is_continuation,
                ..OpenCodePromptAdmission::default()
            },
            admission_abort_controller: (!is_continuation).then(|| abort.clone()),
        }
        .build();
        lock(&turn.state)
            .usage
            .prompt_message_ids
            .extend(admission_message_id.clone());
        self.install_turn(&state, &turn, &input, is_continuation)
            .await?;
        let Some(message_id) = admission_message_id else {
            return Ok(());
        };
        let (prior_wake_settled, admission_settled) = {
            let active = lock(&turn.state);
            (
                active.prior_wake_settled.clone(),
                active.admission_settled.clone(),
            )
        };
        if let Some(prior) = prior_wake_settled {
            settled(&prior).await;
            lock(&turn.state).prior_wake_settled = None;
            if !turn_is_live(&state, &turn) {
                settle(&admission_settled);
                return Ok(());
            }
        }
        if is_compaction {
            let summarized = self.summarize(&state, &turn, &model, &abort).await;
            settle(&admission_settled);
            return summarized;
        }
        let submitted = self
            .submit_prompt(PromptSubmission {
                state: Arc::clone(&state),
                turn: Arc::clone(&turn),
                session_id,
                message_id,
                model,
                parts,
                abort: abort.clone(),
                message_text: input.message.text,
            })
            .await;
        let submitted =
            submitted.or_else(|cause| if *abort.borrow() { Ok(()) } else { Err(cause) });
        if let Err(cause) = &submitted {
            self.fail_turn(&state, &turn, cause).await;
        }
        Self::end_admission(&turn, &admission_settled, &abort);
        submitted?;
        if turn_is_live(&state, &turn) {
            self.accept_admission(&state, &turn);
        }
        Ok(())
    }

    /// `state.nextAdmissionGeneration++`.
    fn next_admission_generation(&self, state: &OpenCodeThreadState) -> u64 {
        let mut fields = lock(&state.state);
        let generation = fields.next_admission_generation;
        fields.next_admission_generation += 1;
        generation
    }

    fn end_admission(
        turn: &ActiveOpenCodeTurn,
        admission_settled: &watch::Sender<bool>,
        abort: &watch::Sender<bool>,
    ) {
        settle(admission_settled);
        let mut active = lock(&turn.state);
        if active
            .admission_abort_controller
            .as_ref()
            .is_some_and(|current| current.same_channel(abort))
        {
            active.admission_abort_controller = None;
        }
    }

    fn accept_admission(
        self: &Arc<Self>,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
    ) {
        let action = advance_open_code_prompt_admission(
            &mut lock(&turn.admission),
            OpenCodeAdmissionSignal::Accepted,
        );
        if action == OpenCodeAdmissionAction::ReconcileIdle {
            self.reconcile_prompt_admission(state, turn);
        }
    }

    /// `/compact`.
    async fn summarize(
        &self,
        state: &Arc<OpenCodeThreadState>,
        turn: &Arc<ActiveOpenCodeTurn>,
        model: &ParsedOpenCodeModelSlug,
        abort: &watch::Sender<bool>,
    ) -> OperationResult<()> {
        let summarized = self
            .abortable_call(
                "session.summarize",
                json!({
                    "sessionID": state.native_session_id,
                    "providerID": model.provider_id,
                    "modelID": model.model_id,
                    "auto": false,
                }),
                abort,
            )
            .await;
        let (is_interrupted, is_settled) = {
            let active = lock(&turn.state);
            (
                active.interrupted,
                active.finalized || active.context_overflow.is_some(),
            )
        };
        match summarized {
            Ok(_) => {
                let has_failed = self.state().native_stream_failure.is_some();
                if !is_interrupted && !is_settled && !has_failed {
                    self.emit_compaction_item(state, turn);
                }
                let status = if is_interrupted {
                    TerminalTurnStatus::Interrupted
                } else {
                    TerminalTurnStatus::Completed
                };
                self.finalize_turn(state, turn, status, None).await;
                Ok(())
            }
            Err(cause) => {
                let cause = OpenCodeFailure::from(cause);
                let status = if is_interrupted {
                    TerminalTurnStatus::Interrupted
                } else {
                    TerminalTurnStatus::Failed
                };
                let terminal = Some(OpenCodeTurnTerminal::reusable(failure_of(&cause)));
                self.finalize_turn(state, turn, status, terminal).await;
                Err(cause)
            }
        }
    }

    async fn steer_turn(
        self: &Arc<Self>,
        input: ProviderAdapterV2SteerInput,
    ) -> OperationResult<()> {
        let session_id = native_thread_id(&input.provider_thread)?;
        let not_active = || {
            self.protocol_error(format!(
                "{} turn {} is not active",
                self.name(),
                input.provider_turn_id
            ))
        };
        let state = self.thread(&session_id).ok_or_else(not_active)?;
        let turn = lock(&state.state).active_turn.clone();
        let turn = turn
            .filter(|turn| turn.provider_turn_id == input.provider_turn_id)
            .filter(|turn| !lock(&turn.state).interrupted)
            .ok_or_else(not_active)?;
        let model = self.parse_model(&turn.model_selection.model)?;
        let parts = self.message_parts(&input.message);
        if !turn_is_live(&state, &turn) {
            return Err(not_active());
        }
        let parts = parts.ok_or_else(|| {
            self.protocol_error(format!(
                "{} steering requires text or an attachment",
                self.name()
            ))
        })?;
        let message_id = self.message_id();
        let abort = watch::Sender::new(false);
        let admission_settled = watch::Sender::new(false);
        let generation = loop {
            let pending = {
                let mut fields = lock(&state.state);
                let is_active = fields
                    .active_turn
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &turn));
                let mut active = lock(&turn.state);
                if active.admission_abort_controller.is_none() {
                    if !is_active || active.finalized || active.interrupted {
                        return Err(not_active());
                    }
                    let mut admission = lock(&turn.admission);
                    // A retry of a steer whose earlier attempt may have reached OpenCode stays
                    // uncertain.
                    if !admission.pending {
                        active.admission_uncertain = false;
                    }
                    let generation = fields.next_admission_generation;
                    fields.next_admission_generation += 1;
                    *admission = OpenCodePromptAdmission {
                        generation,
                        pending: true,
                        ..OpenCodePromptAdmission::default()
                    };
                    active.admission_message_id = Some(message_id.clone());
                    active.admission_settled = admission_settled.clone();
                    active.admission_abort_controller = Some(abort.clone());
                    active.usage.prompt_message_ids.insert(message_id.clone());
                    break generation;
                }
                active.admission_settled.clone()
            };
            settled(&pending).await;
            // The admission that just settled gives up its controller next, unless another waiting
            // steer claimed admission first.
            let mut active = lock(&turn.state);
            if active.admission_settled.same_channel(&pending) {
                active.admission_abort_controller = None;
            }
        };
        let submitted = self
            .submit_prompt(PromptSubmission {
                state: Arc::clone(&state),
                turn: Arc::clone(&turn),
                session_id,
                message_id,
                model,
                parts,
                abort: abort.clone(),
                message_text: input.message.text.clone(),
            })
            .await;
        if let Err(error) = &submitted
            && prompt_admission_is_current(&state, &turn, generation)
        {
            let is_rejected = matches!(error, OpenCodeFailure::Runtime(error) if is_open_code_prompt_rejected(error));
            let is_uncertain = lock(&turn.state).admission_uncertain;
            if is_rejected && !is_uncertain {
                self.reconcile_prompt_admission(&state, &turn);
            } else {
                // OpenCode may have taken this or an earlier attempt: wait for its output or Stop.
                lock(&turn.state).admission_uncertain = true;
                self.accept_admission(&state, &turn);
            }
        }
        Self::end_admission(&turn, &admission_settled, &abort);
        submitted?;
        if turn_is_live(&state, &turn) {
            self.accept_admission(&state, &turn);
        }
        Ok(())
    }

    async fn interrupt_turn(
        self: &Arc<Self>,
        input: ProviderAdapterV2InterruptInput,
    ) -> OperationResult<()> {
        let session_id = native_thread_id(&input.provider_thread)?;
        let restarts_runtime = input.request_runtime_restart == Some(true);
        let Some(state) = self.thread(&session_id) else {
            if !restarts_runtime {
                return Err(self.protocol_error(format!(
                    "{} session {session_id} is not registered",
                    self.name()
                )));
            }
            self.abort_commands(&session_id);
            let descendants = self.abort_descendants(&session_id).await;
            self.interrupt_launched_subagents(&session_id).await?;
            return descendants;
        };
        let _lifecycle = state.lifecycle_permit.lock().await;
        let (turn, wake) = {
            let fields = lock(&state.state);
            (fields.active_turn.clone(), fields.wake.clone())
        };
        if turn.is_none() && restarts_runtime {
            self.abort_commands(&session_id);
            return match wake {
                Some(wake) => self.cancel_wake(&state, &wake).await,
                None => {
                    self.cleanup_session_work(&state, Box::pin(async { Ok(()) }))
                        .await
                }
            };
        }
        let Some(turn) = turn.filter(|turn| turn.provider_turn_id == input.provider_turn_id) else {
            return Err(self.protocol_error(format!(
                "{} turn {} is not active",
                self.name(),
                input.provider_turn_id
            )));
        };
        lock(&turn.state).interrupted = true;
        self.abort_commands(&session_id);
        let next_generation = self.next_admission_generation(&state);
        let was_pending = {
            let mut admission = lock(&turn.admission);
            let was_pending = admission.pending;
            cancel_open_code_prompt_admission(&mut admission, next_generation);
            was_pending
        };
        let admission_settled = {
            let active = lock(&turn.state);
            if let Some(abort) = &active.admission_abort_controller {
                settle(abort);
            }
            if let Some(prior) = &active.prior_wake_settled {
                settle(prior);
            }
            active.admission_settled.clone()
        };
        if was_pending {
            // Local admission timeout must not block the server-side abort.
            let _ =
                tokio::time::timeout(self.timeouts.native_call, settled(&admission_settled)).await;
        }
        let root_abort = Box::pin(async {
            let Err(cause) = self.abort_root_session(&state).await else {
                return Ok(());
            };
            let mut active = lock(&turn.state);
            if active.finalized {
                return Ok(());
            }
            active.interrupted = false;
            Err(match cause {
                OpenCodeFailure::Timeout => ProviderAdapterV2Error::InterruptTimeout {
                    driver: self.driver.clone(),
                    provider_thread_id: id_of(&input.provider_thread).to_owned(),
                    provider_turn_id: input.provider_turn_id.clone(),
                    timeout_ms: OPENCODE_STOP_CONFIRM_TIMEOUT.as_millis() as f64,
                }
                .into(),
                cause => cause,
            })
        });
        self.cleanup_session_work(&state, root_abort).await
    }

    async fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> OperationResult<()> {
        let request_id = &input.request_id;
        let pending = self
            .state()
            .pending_requests
            .iter()
            .find(|pending| pending.request_id == *request_id)
            .cloned();
        let Some(pending) = pending else {
            return Err(
                self.protocol_error(format!("No pending {} request {request_id}", self.name()))
            );
        };
        let (method, parameters) = if let Some(question) = &pending.question {
            let Some(answers) = &input.answers else {
                return Err(self.protocol_error(format!(
                    "{} question request {request_id} requires answers",
                    self.name()
                )));
            };
            let answers = to_open_code_question_answers(
                &native_questions(question),
                &answers.as_object().cloned().unwrap_or_default(),
            );
            let parameters = json!({ "requestID": pending.native_request_id, "answers": answers });
            ("question.reply", parameters)
        } else {
            let decision = input
                .decision
                .and_then(|decision| serde_json::to_value(decision).ok());
            let Some(decision) = decision.as_ref().and_then(Value::as_str) else {
                return Err(self.protocol_error(format!(
                    "{} approval request {request_id} requires a decision",
                    self.name()
                )));
            };
            let reply = to_open_code_permission_reply(decision).as_str();
            let parameters = json!({ "requestID": pending.native_request_id, "reply": reply });
            ("permission.reply", parameters)
        };
        let reply = self.sdk_call(method, parameters);
        tokio::time::timeout(self.timeouts.native_call, reply).await??;
        Ok(())
    }

    fn active_turn_of(&self, session_id: &str) -> Option<Arc<ActiveOpenCodeTurn>> {
        let state = self.thread(session_id)?;
        let fields = lock(&state.state);
        fields.active_turn.clone()
    }

    async fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> OperationResult<ProviderAdapterV2ThreadSnapshot> {
        let session_id = native_thread_id(&input.provider_thread)?;
        if self.active_turn_of(&session_id).is_some() {
            return Err(self.protocol_error(format!(
                "Cannot roll back OpenCode thread {} while a turn is active",
                id_of(&input.provider_thread)
            )));
        }
        let messages = self
            .sdk_data("session.messages", json!({ "sessionID": session_id }))
            .await?;
        let messages = messages.as_array().map_or(&[][..], Vec::as_slice);
        let (boundary, head) = match &input.target {
            ProviderAdapterV2RollbackTarget::ThreadStart { .. } => {
                let first = messages
                    .iter()
                    .find(|entry| entry["info"]["role"] == "user")
                    .map(|entry| id_of(&entry["info"]).to_owned());
                (first, Value::Null)
            }
            ProviderAdapterV2RollbackTarget::ProviderTurn { provider_turn, .. } => (
                open_code_boundary_after_provider_turn(
                    &input.provider_thread_turns,
                    id_of(provider_turn),
                ),
                provider_turn["nativeTurnRef"].clone(),
            ),
        };
        let mut retained_thread = input.provider_thread.clone();
        if let Some(boundary) = boundary {
            let boundary_index = messages
                .iter()
                .position(|entry| id_of(&entry["info"]) == boundary)
                .ok_or_else(|| {
                    self.protocol_error("The OpenCode rewind boundary is no longer available.")
                })?;
            let fork = self
                .sdk_data(
                    "session.fork",
                    json!({ "sessionID": session_id, "messageID": boundary }),
                )
                .await?;
            let fork_id = id_of(&fork);
            let retained = self
                .sdk_data("session.messages", json!({ "sessionID": fork_id }))
                .await?;
            if retained.as_array().map_or(0, Vec::len) != boundary_index {
                return Err(self.protocol_error(format!(
                    "{} did not preserve the requested rewind boundary.",
                    self.name()
                )));
            }
            let permission =
                self.permission_rules(&policy_json(&self.context.input.runtime_policy));
            self.sdk_call_logged(
                "session.update",
                json!({ "sessionID": fork_id }),
                Some(json!({
                    "sessionID": fork_id,
                    "permission": permission_json(&permission),
                })),
            )
            .await?;
            retained_thread["nativeThreadRef"] = self.provider_ref(fork_id, "strong");
            let app_thread = self
                .thread(&session_id)
                .and_then(|state| lock(&state.state).app_thread.clone());
            self.register_thread(&fork, retained_thread.clone(), app_thread);
        }
        let mut snapshot = self.read_snapshot(&retained_thread).await?;
        snapshot.provider_thread["nativeConversationHeadRef"] = head;
        Ok(snapshot)
    }

    async fn fork_thread(&self, input: ProviderAdapterV2ForkThreadInput) -> OperationResult<Value> {
        let source = &input.source_provider_thread;
        let session_id = native_thread_id(source)?;
        if self.active_turn_of(&session_id).is_some() {
            return Err(self.protocol_error(format!(
                "Cannot fork OpenCode thread {} while a turn is active",
                id_of(source)
            )));
        }
        let mut parameters = json!({ "sessionID": session_id });
        let mut forked_from = json!({ "providerThreadId": id_of(source) });
        if let Some(turn_id) = &input.provider_turn_id {
            let turns = input.source_provider_turns.as_deref().unwrap_or_default();
            if !turns.iter().any(|turn| id_of(turn) == turn_id) {
                return Err(self.protocol_error(format!(
                    "{} fork boundary turn {turn_id} was not found",
                    self.name()
                )));
            }
            if let Some(boundary) = open_code_boundary_after_provider_turn(turns, turn_id) {
                parameters["messageID"] = json!(boundary);
            }
            forked_from["providerTurnId"] = json!(turn_id);
        }
        let native_session = self.sdk_data("session.fork", parameters).await?;
        let provider_thread = make_provider_thread(MakeProviderThreadInput {
            driver: &self.driver,
            provider_instance_id: &self.context.options.instance_id,
            provider_session_id: Some(&self.context.input.provider_session_id),
            app_thread_id: Some(&input.target_thread_id),
            owner_node_id: input.owner_node_id.as_deref(),
            native_session: &native_session,
            forked_from: Some(forked_from),
            now: &now_iso(),
        });
        self.register_thread(&native_session, provider_thread.clone(), None);
        Ok(provider_thread)
    }
}

/// `runtimeSession`. Dropping it closes the session.
pub struct OpenCodeSessionRuntime {
    session: Arc<OpenCodeSession>,
}

impl OpenCodeSessionRuntime {
    /// Ends the session's scope.
    pub async fn close(&self) {
        self.session.close().await;
    }

    pub fn session(&self) -> &Arc<OpenCodeSession> {
        &self.session
    }

    /// Runs `operation` on the session, and gives its failure to `wrap`.
    fn operation<T: Send + 'static, F>(
        &self,
        name: &'static str,
        operation: impl FnOnce(Arc<OpenCodeSession>) -> F + Send + 'static,
        wrap: impl FnOnce(&str, OpenCodeFailure) -> ProviderAdapterV2Error + Send + 'static,
    ) -> BoxFuture<'static, Result<T, ProviderAdapterV2Error>>
    where
        F: Future<Output = OperationResult<T>> + Send + 'static,
    {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            let result = session.run(operation(Arc::clone(&session))).await;
            result.map_err(|failure| {
                session.log_failed_operation(name, &failure);
                wrap(&session.driver, failure)
            })
        })
    }
}

impl Drop for OpenCodeSessionRuntime {
    fn drop(&mut self) {
        let session = Arc::clone(&self.session);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { session.close().await });
        }
    }
}

impl ProviderAdapterV2SessionRuntime for OpenCodeSessionRuntime {
    fn instance_id(&self) -> &str {
        &self.session.context.options.instance_id
    }

    fn driver(&self) -> &str {
        &self.session.driver
    }

    fn provider_session_id(&self) -> &str {
        &self.session.context.input.provider_session_id
    }

    fn provider_session(&self) -> OrchestrationV2ProviderSession {
        self.session.provider_session.clone()
    }

    fn shared_process_key(&self) -> Option<&str> {
        let context = &self.session.context;
        context.shared.then_some(&context.shared_process_key)
    }

    /// The pooled server takes a session of any folder.
    fn will_share_process_with(&self, _cwd: &str) -> Option<bool> {
        self.session.context.shared.then_some(true)
    }

    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        let session = Arc::clone(&self.session);
        Some(Box::pin(async move { session.close().await }))
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        self.session.events.stream()
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(&self.session);
        Some(Box::pin(async move {
            let has_busy_session = !session.state().busy_session_ids.is_empty();
            has_busy_session
                || session.threads().iter().any(|state| {
                    let wake = lock(&state.state).wake.clone();
                    wake.is_some_and(|wake| lock(&wake.state).offered)
                })
        }))
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        let thread_id = input.thread_id.clone();
        self.operation(
            "ensureThread",
            move |session| async move { session.ensure_thread(input).await },
            move |driver, failure| ProviderAdapterV2Error::EnsureThread {
                driver: driver.to_owned(),
                thread_id,
                cause: Some(Box::new(failure.to_cause())),
            },
        )
    }

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let provider_session_id = self.provider_session_id().to_owned();
        self.operation(
            "resumeThread",
            move |session| async move {
                let policy = input.runtime_policy.as_ref();
                session.resume_thread(&input.provider_thread, policy).await
            },
            move |driver, failure| ProviderAdapterV2Error::ResumeThread {
                driver: driver.to_owned(),
                provider_session_id,
                provider_thread_id,
                cause: Some(Box::new(failure.to_cause())),
            },
        )
    }

    fn compact_thread(
        &self,
        mut input: ProviderAdapterV2TurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        input.message.text = "/compact".to_owned();
        Some(self.start_turn(input))
    }

    fn resume_turn(
        &self,
        input: ProviderAdapterV2ResumeTurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        Some(self.start_turn(resume_turn_input(input)))
    }

    fn start_turn(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let thread_id = input.thread_id.clone();
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let run_id = input.run_id.clone();
        let is_continuation = input.message.created_by == OrchestrationV2Actor::Agent
            && input.message.creation_source == OrchestrationV2CreationSource::Provider;
        self.operation(
            "startTurn",
            move |session| async move {
                let state = native_thread_id(&input.provider_thread)
                    .ok()
                    .and_then(|session_id| session.thread(&session_id));
                let wake = state.filter(|_| is_continuation).and_then(|state| {
                    let wake = lock(&state.state).wake.clone()?;
                    Some((state, wake))
                });
                let result = session.start_turn(input, is_continuation).await;
                if result.is_err()
                    && let Some((state, wake)) = wake
                {
                    session.stop_wake(&state, &wake).await;
                }
                result
            },
            move |driver, failure| ProviderAdapterV2Error::TurnStart {
                driver: driver.to_owned(),
                thread_id,
                provider_thread_id,
                run_id,
                cause: Some(Box::new(failure.to_cause())),
                refused_before_prompt: None,
            },
        )
    }

    fn steer_turn(
        &self,
        input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let provider_turn_id = input.provider_turn_id.clone();
        self.operation(
            "steerTurn",
            move |session| async move { session.steer_turn(input).await },
            move |driver, failure| ProviderAdapterV2Error::SteerRun {
                driver: driver.to_owned(),
                provider_thread_id,
                provider_turn_id,
                cause: Some(Box::new(failure.to_cause())),
            },
        )
    }

    fn interrupt_turn(
        &self,
        input: ProviderAdapterV2InterruptInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let provider_turn_id = input.provider_turn_id.clone();
        self.operation(
            "interruptTurn",
            move |session| async move { session.interrupt_turn(input).await },
            move |driver, failure| match failure {
                OpenCodeFailure::Adapter(
                    timeout @ ProviderAdapterV2Error::InterruptTimeout { .. },
                ) => timeout,
                failure => ProviderAdapterV2Error::Interrupt {
                    driver: driver.to_owned(),
                    provider_thread_id,
                    provider_turn_id,
                    cause: Some(Box::new(failure.to_cause())),
                },
            },
        )
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let request_id = input.request_id.clone();
        self.operation(
            "respondToRuntimeRequest",
            move |session| async move { session.respond_to_runtime_request(input).await },
            move |driver, failure| ProviderAdapterV2Error::RuntimeRequestResponse {
                driver: driver.to_owned(),
                request_id,
                cause: Some(Box::new(failure.to_cause())),
            },
        )
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        self.operation(
            "readThreadSnapshot",
            move |session| async move { session.read_snapshot(&input.provider_thread).await },
            move |driver, failure| ProviderAdapterV2Error::ReadThreadSnapshot {
                driver: driver.to_owned(),
                provider_thread_id,
                cause: Some(Box::new(failure.to_cause())),
            },
        )
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let (ProviderAdapterV2RollbackTarget::ThreadStart { checkpoint_id, .. }
        | ProviderAdapterV2RollbackTarget::ProviderTurn { checkpoint_id, .. }) = &input.target;
        let checkpoint_id = Some(checkpoint_id.clone());
        self.operation(
            "rollbackThread",
            move |session| async move { session.rollback_thread(input).await },
            move |driver, failure| ProviderAdapterV2Error::RollbackThread {
                driver: driver.to_owned(),
                provider_thread_id,
                checkpoint_id,
                cause: Some(Box::new(failure.to_cause())),
            },
        )
    }

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.source_provider_thread).to_owned();
        self.operation(
            "forkThread",
            move |session| async move { session.fork_thread(input).await },
            move |driver, failure| ProviderAdapterV2Error::ForkThread {
                driver: driver.to_owned(),
                provider_thread_id,
                cause: Some(Box::new(failure.to_cause())),
            },
        )
    }
}

/// `OpenCodeAdapterServices.create_subscribe`.
pub fn create_subscribe(input: &CreateOpenCodeSdkClientInput) -> OpenCodeSubscribeFn {
    create_open_code_subscribe(&open_code_sdk_client_config(input))
}

/// `OpenCodeAdapterServices.open_session`.
pub fn open_open_code_session(
    context: OpenCodeSessionContext,
) -> BoxFuture<'static, Result<OpenedOpenCodeSession, OpenCodeRuntimeError>> {
    Box::pin(async move {
        let runtime = OpenCodeSession::open(context, OpenCodeSessionTimeouts::default()).await?;
        let session = Arc::clone(runtime.session());
        Ok(OpenedOpenCodeSession {
            runtime,
            app_thread_id_of: Arc::new(move |session_id| session.app_thread_id_of(session_id)),
        })
    })
}

/// `OpenCodeAdapterV2DriverEnv` and the other services the driver's `create` reads.
#[derive(Clone)]
pub struct OpenCodeAdapterV2DriverServices {
    pub runtime: Arc<OpenCodeRuntime>,
    /// Holds the subagent threads stored before short ids, which keep their stored id.
    pub id_allocator: Arc<IdAllocatorV2>,
    pub host: OpenCodeProviderHost,
    pub mcp_sessions: McpProviderSessions,
    pub continuation_requests: ProviderContinuationRequests,
    pub log_warning: OpenCodeLogWarning,
    /// `ProviderEventLoggers.native`.
    pub native_event_logger: Option<EventNdjsonWriteFn>,
    /// `InferenceGatewayAccess`, on a host that has T3's gateway.
    pub gateway_access: Option<InferenceGatewayAccess>,
    /// `OpenCodeServerOwner`, when the instance has one.
    pub server_owner: Option<Arc<OpenCodeServerOwner>>,
    /// `HostProcess.Environment`.
    pub host_environment: HashMap<String, String>,
    pub home: String,
    /// `process.platform`.
    pub platform: String,
}

/// `makeOpenCodeAdapterV2Driver(flavor).create`; `OpenCodeAdapterV2Driver` passes
/// `OPENCODE_FLAVOR`. Nothing in it can fail here, so it has no `ProviderAdapterDriverCreateError`.
pub fn create_open_code_adapter_v2(
    flavor: OpenCodeFlavor,
    input: &ProviderDriverCreateInput<OpenCodeSettings>,
    services: &OpenCodeAdapterV2DriverServices,
) -> OpenCodeAdapterV2 {
    let variables: Vec<ProviderInstanceEnvironmentVariable> = input
        .environment
        .iter()
        .filter_map(|variable| {
            Some(ProviderInstanceEnvironmentVariable {
                name: str_field(variable, "name")?.to_owned(),
                value: str_field(variable, "value").map(str::to_owned),
                sensitive: variable["sensitive"].as_bool().unwrap_or(false),
            })
        })
        .collect();
    let environment = merge_provider_instance_environment(
        Some(&variables),
        &services.host_environment,
        &services.home,
        &services.platform,
    );
    make_open_code_adapter_v2(
        OpenCodeAdapterV2Options {
            instance_id: input.instance_id.clone(),
            settings: OpenCodeSettings {
                enabled: input.enabled,
                ..input.config.clone()
            },
            environment: environment
                .into_iter()
                .map(|(name, value)| (name, Some(value)))
                .collect(),
            gateway: Some(make_open_code_gateway_source(
                &input.instance_id,
                services.gateway_access.clone(),
            )),
            server_owner: services.server_owner.clone(),
            native_event_logger: services.native_event_logger.clone(),
            flavor: Some(flavor),
        },
        OpenCodeAdapterServices {
            runtime: Arc::clone(&services.runtime),
            id_allocator: Arc::clone(&services.id_allocator),
            host: services.host.clone(),
            mcp_sessions: services.mcp_sessions.clone(),
            continuation_requests: services.continuation_requests.clone(),
            create_subscribe: Arc::new(create_subscribe),
            open_session: Arc::new(open_open_code_session),
            log_warning: Arc::clone(&services.log_warning),
        },
    )
}

#[cfg(test)]
#[path = "adapter_tests.rs"]
mod adapter_tests;

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn splits_a_slash_command_like_the_typescript_pattern() {
        assert_eq!(
            slash_command(" /review  a b\nc "),
            Some(("review", "a b\nc"))
        );
        assert_eq!(slash_command("/init"), Some(("init", "")));
        assert_eq!(slash_command("/ init"), None);
        assert_eq!(slash_command("init"), None);
    }

    #[test]
    fn leaves_out_pasted_text_and_unreadable_files() {
        let image = json!({
            "type": "image", "id": "a", "name": "a.png", "mimeType": "image/png", "sizeBytes": 3,
        });
        let pasted = json!({
            "type": "file", "id": "b", "name": "b.txt", "mimeType": "text/plain", "sizeBytes": 3,
            "source": { "_tag": "pasted-text" },
        });
        let path = std::env::temp_dir().join("a.png");
        let path = path.to_string_lossy().into_owned();
        let attachments = [image, pasted];
        let parts = file_parts(&attachments, &|_| Some(path.clone()));
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["filename"], "a.png");
        assert!(file_parts(&attachments, &|_| None).is_empty());
    }
}
