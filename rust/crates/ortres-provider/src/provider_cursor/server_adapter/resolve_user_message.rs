#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-cursor/src/server/adapter.ts` lines 2902–3768 (#2423): the message
//! a turn sends, starting a turn, closing the session, and the session runtime.
//!
//! `CursorAdapterV2DriverEnv` is `CursorAdapterServices` in `cursor_projection_target.rs`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::cursor_projection_target::{
    ActiveCursorTurn, CURSOR_BACKGROUND_WAIT_INSTRUCTIONS, CursorDelivered, CursorFailure,
    CursorInterruptedPrompt, CursorLiveAgent, CursorSession, CursorTold,
    T3OrchestrationPromptInput, id_allocator, id_of, native_ref, now_iso, protocol_error,
    protocol_error_with, runner_error_cause, spread, str_field,
};
use super::emit_reasoning::{CursorTextKind, append_text_segment};
use super::native_thread_id::{classify_cursor_model_rejection, native_thread_id};
use super::nested_tool_result::text_from_agent_message;
use super::shell_output_text::{
    CursorTurnEnd, OpenAgentInput, OpenAgentOperation, ProviderTurnEnd,
    is_resume_failure_after_turn_ended, provider_turn_payload, terminal_status,
};
use super::{MakeProviderThreadInput, cursor_mcp_servers, make_provider_thread};
use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::cursor_models::{cursor_context_window_tokens, cursor_sdk_model_selection};
use crate::provider_adapter_error::{ProviderAdapterFailureReason, ProviderAdapterV2Error};
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage,
    ProviderInteractionMode, resume_turn_input,
};
use crate::provider_core::server_app_context::{AppContextEntry, trusted_app_context_instructions};
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderSession, OrchestrationV2ProviderThread,
    ProviderAdapterV2AwaitBackgroundTasksInput, ProviderAdapterV2AwaitBackgroundTasksResult,
    ProviderAdapterV2EventStream, ProviderAdapterV2ForkThreadInput,
    ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2StopTaskInput,
    ProviderAdapterV2ThreadSnapshot,
};
use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::CursorAgentSdkSendCallbacks;
use crate::provider_cursor::server_cursor_agent_sdk::{
    CURSOR_PROVIDER, CURSOR_RATE_LIMIT_MESSAGE, CursorAgentSdkRunnerError, CursorAgentSdkSendInput,
    CursorAgentSdkSession, CursorLimitKind, SdkErrorShape, cursor_limit_kind,
    cursor_sdk_failure_message,
};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_muse::server_adapter::launch_host::encode_base64;
use crate::provider_options::ModelSelection;
use crate::runtime_instructions::{
    RuntimeInstructionsInput, RuntimePolicyFolders, build_runtime_instructions,
};
use crate::server_attachment_prompt::{
    is_provider_native_image_attachment, provider_message_text_with_attachment_paths,
};

/// What `resolveUserMessage` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorUserMessage {
    pub message: Value,
    /// Absent for `/compress` and for a native resume.
    pub prompt: Option<String>,
    pub runtime_instructions: Option<String>,
}

/// How a resumed turn continues the stopped request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorResume {
    Native,
    Replay,
}

/// Updates that arrive before `send` returned wait here for the turn.
#[derive(Default)]
struct SendSlot {
    turn: Option<Arc<ActiveCursorTurn>>,
    pending: Vec<Value>,
}

/// Ends the startup phase when `send` settles or is dropped.
struct StartupPhaseGuard<'a> {
    session: &'a CursorSession,
    starting: Arc<AtomicBool>,
}

impl Drop for StartupPhaseGuard<'_> {
    fn drop(&mut self) {
        self.session.emit_startup_phase(None, &self.starting);
    }
}

fn store_cwd_of(provider_thread: &Value) -> Option<&str> {
    provider_thread
        .pointer("/nativeMetadata/cursorStoreCwd")
        .and_then(Value::as_str)
}

async fn run_checkpointed(
    session: &dyn CursorAgentSdkSession,
    run_id: Option<String>,
) -> Result<bool, CursorFailure> {
    match session.run_checkpointed(run_id) {
        Some(checkpointed) => Ok(checkpointed.await?),
        None => Ok(false),
    }
}

impl CursorSession {
    /// `providerMessageTextWithAttachmentPaths` over the message with its skills resolved.
    async fn message_text(
        &self,
        message: &ProviderAdapterV2TurnMessage,
        cwd: Option<&str>,
    ) -> String {
        let text = self.resolve_cursor_skill_text(&message.text, cwd).await;
        let host = &self.services.provider_host;
        let resolve_attachment = |attachment: &Value| (host.resolve_attachment_path)(attachment);
        let resolve_text = host
            .resolve_extracted_text_path
            .as_ref()
            .map(|resolve| move |id: &str| resolve(id));
        provider_message_text_with_attachment_paths(
            &text,
            &message.attachments,
            &resolve_attachment,
            resolve_text
                .as_ref()
                .map(|resolve| resolve as &dyn Fn(&str) -> Option<String>),
        )
    }

    async fn read_image(&self, attachment: &Value) -> Result<Value, ProviderAdapterV2Error> {
        let path =
            (self.services.provider_host.resolve_attachment_path)(attachment).ok_or_else(|| {
                protocol_error(format!("Invalid attachment id '{}'.", id_of(attachment)))
            })?;
        let bytes = tokio::fs::read(path).await.map_err(|cause| {
            protocol_error_with(
                format!("Failed to read attachment '{}'.", id_of(attachment)),
                Some(ProviderAdapterFailureReason::AttachmentUnreadable),
                Some(json!(cause.to_string())),
            )
        })?;
        Ok(json!({
            "data": encode_base64(&bytes),
            "mimeType": attachment.get("mimeType"),
        }))
    }

    /// `resolveUserMessage`.
    pub async fn resolve_user_message(
        &self,
        turn_input: &ProviderAdapterV2TurnInput,
        has_t3_mcp: bool,
        has_device_tools: bool,
        delivered: &CursorDelivered,
        interrupted: Option<&str>,
    ) -> Result<CursorUserMessage, ProviderAdapterV2Error> {
        let attachments = &turn_input.message.attachments;
        if js_trim(&turn_input.message.text) == "/compress" && attachments.is_empty() {
            return Ok(CursorUserMessage {
                message: json!("/compress"),
                prompt: None,
                runtime_instructions: None,
            });
        }
        let cwd = turn_input.runtime_policy.cwd.as_deref();
        let prompt = self.message_text(&turn_input.message, cwd).await;
        let new_text = (self.services.t3_orchestration_prompt)(&T3OrchestrationPromptInput {
            prompt: &prompt,
            has_t3_mcp,
            has_device_tools,
            orchestration_delivered: delivered.orchestration,
            device_instructions_delivered: delivered.device,
            provider_instructions: CURSOR_BACKGROUND_WAIT_INSTRUCTIONS,
            provider_instructions_delivered: delivered.background_wait,
        });
        let user_text = match interrupted {
            None => new_text,
            Some(interrupted) => format!(
                "Your previous turn was interrupted and is missing from your history. Some of its work may already be done. Its request was:\n\n{interrupted}\n\nThe new message, which may continue or change that request:\n\n{new_text}"
            ),
        };
        let mut images = Vec::new();
        for attachment in attachments {
            if is_provider_native_image_attachment(attachment) {
                images.push(self.read_image(attachment).await?);
            }
        }
        if user_text.is_empty() && images.is_empty() {
            return Err(protocol_error(
                "Cursor turn requires non-empty text or attachments.",
            ));
        }
        // The profile rides with the runtime instructions, so it shares their delivery tracking.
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
        let mut parts = vec![
            build_runtime_instructions(&RuntimeInstructionsInput {
                harness: "Cursor",
                model: Some(&turn_input.model_selection.model),
                runtime_policy: Some(RuntimePolicyFolders {
                    cwd,
                    workspace: turn_input.runtime_policy.workspace.as_ref(),
                }),
                ..RuntimeInstructionsInput::default()
            }),
            trusted_app_context_instructions(app_context.as_deref()),
        ];
        parts.retain(|part| !part.is_empty());
        let runtime_instructions = parts.join("\n\n");
        // Resend only on a new/compacted/rewound conversation or when the instructions change.
        let send_runtime = delivered.runtime.as_ref() != Some(&runtime_instructions);
        let text = match (send_runtime, user_text.is_empty()) {
            (false, _) => user_text.clone(),
            (true, true) => runtime_instructions.clone(),
            (true, false) => format!("{user_text}\n\n{runtime_instructions}"),
        };
        Ok(CursorUserMessage {
            message: if images.is_empty() {
                json!(text)
            } else {
                json!({ "text": text, "images": images })
            },
            prompt: Some(user_text),
            runtime_instructions: send_runtime.then_some(runtime_instructions),
        })
    }

    /// `startTurn`.
    pub async fn start_turn(
        self: Arc<Self>,
        turn_input: ProviderAdapterV2TurnInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let driver = CURSOR_PROVIDER.to_owned();
        let thread_id = turn_input.thread_id.clone();
        let provider_thread_id = id_of(&turn_input.provider_thread).to_owned();
        let run_id = turn_input.run_id.clone();
        self.run_turn(turn_input)
            .await
            .map_err(|failure| ProviderAdapterV2Error::TurnStart {
                driver,
                thread_id,
                provider_thread_id,
                run_id,
                cause: Some(Box::new(failure.to_cause())),
                refused_before_prompt: None,
            })
    }

    async fn run_turn(
        self: Arc<Self>,
        turn_input: ProviderAdapterV2TurnInput,
    ) -> Result<(), CursorFailure> {
        let _permit = self.turn_permit.lock().await;
        if let Some(current) = &self.state().active_turn {
            return Err(protocol_error_with(
                format!(
                    "Cursor provider turn {} is still active.",
                    current.provider_turn_id
                ),
                Some(ProviderAdapterFailureReason::PreviousTurnActive),
                None,
            )
            .into());
        }
        let agent_id = native_thread_id(&turn_input.provider_thread)?;
        let agent = self
            .open_agent(&OpenAgentInput {
                operation: OpenAgentOperation::Resume {
                    agent_id: &agent_id,
                },
                store_cwd: store_cwd_of(&turn_input.provider_thread),
                thread_id: &turn_input.thread_id,
                model_selection: &turn_input.model_selection,
                runtime_policy: &turn_input.runtime_policy,
            })
            .await?;
        let mcp_session = self.services.mcp_sessions.read(&turn_input.thread_id);
        let library_servers = self.read_library_servers(&turn_input.thread_id).await;
        let mcp_servers = cursor_mcp_servers(mcp_session.as_ref(), &library_servers);
        let has_t3_mcp = mcp_servers.is_some();
        let has_device_tools = has_t3_mcp
            && mcp_session
                .and_then(|session| session.capabilities)
                .is_some_and(|capabilities| capabilities.contains("device"));
        let (delivered, interrupted, resumed) = {
            let state = self.state();
            let native = &agent.native_thread_id;
            (
                state
                    .told
                    .as_ref()
                    .filter(|told| &told.agent == native)
                    .map(|told| told.delivered.clone()),
                state
                    .interrupted_prompt
                    .clone()
                    .filter(|interrupted| &interrupted.agent == native),
                state.resumed_agent.as_ref() == Some(native),
            )
        };
        // A conversation this process has not sent to was told on its first run.
        let delivered = delivered.unwrap_or_else(|| CursorDelivered {
            orchestration: turn_input
                .native_thread_has_turns
                .unwrap_or(turn_input.run_ordinal > 1),
            ..CursorDelivered::default()
        });
        let session = agent.session.as_ref();
        let dropped: Option<&CursorInterruptedPrompt> = match &interrupted {
            Some(interrupted)
                if !run_checkpointed(session, Some(interrupted.run_id.clone())).await? =>
            {
                Some(interrupted)
            }
            _ => None,
        };
        // Cursor's ResumeAction continues from the latest checkpoint, which only holds a stopped
        // request once that run checkpointed; an earlier stop replays the request it dropped.
        let resume = if turn_input.resume != Some(true) {
            None
        } else if dropped.is_some() {
            Some(CursorResume::Replay)
        } else if interrupted.is_some() || resumed || run_checkpointed(session, None).await? {
            Some(CursorResume::Native)
        } else {
            return Err(ProviderAdapterV2Error::ResumeUnsupported {
                driver: CURSOR_PROVIDER.to_owned(),
                provider_thread_id: id_of(&turn_input.provider_thread).to_owned(),
            }
            .into());
        };
        let user_message = match (resume, dropped) {
            (Some(CursorResume::Replay), Some(dropped)) => CursorUserMessage {
                message: dropped.message.clone(),
                prompt: Some(dropped.text.clone()),
                runtime_instructions: dropped.runtime_instructions.clone(),
            },
            (Some(_), _) => CursorUserMessage {
                message: json!(""),
                prompt: None,
                runtime_instructions: interrupted
                    .as_ref()
                    .and_then(|interrupted| interrupted.runtime_instructions.clone()),
            },
            (None, dropped) => {
                self.resolve_user_message(
                    &turn_input,
                    has_t3_mcp,
                    has_device_tools,
                    &delivered,
                    dropped.map(|dropped| dropped.text.as_str()),
                )
                .await?
            }
        };
        let compacted = resume.is_none() && user_message.prompt.is_none();
        // A send-time set replaces the create-time set, so the workspace servers go only here and
        // are read again each turn from mcp.json and mcp-disabled.json; both merge with
        // settingSources.
        let mut turn_mcp_servers = self
            .resolve_workspace_mcp_servers(&turn_input.runtime_policy)
            .await;
        if let Some(Value::Object(mcp_servers)) = mcp_servers {
            turn_mcp_servers.extend(mcp_servers);
        }
        let model_selection = json!(turn_input.model_selection);
        let mut options = json!({
            "model": cursor_sdk_model_selection(
                &model_selection,
                &self.options.models(),
                &self.options.sdk_models(),
            ),
            "mode": if turn_input.runtime_policy.interaction_mode == ProviderInteractionMode::Plan {
                "plan"
            } else {
                "agent"
            },
        });
        if !turn_mcp_servers.is_empty() {
            options["mcpServers"] = Value::Object(turn_mcp_servers);
        }

        let slot = Arc::new(Mutex::new(SendSlot::default()));
        let starting = Arc::new(AtomicBool::new(true));
        let run = {
            let _phase = StartupPhaseGuard {
                session: &self,
                starting: Arc::clone(&starting),
            };
            agent
                .session
                .send(
                    CursorAgentSdkSendInput {
                        message: user_message.message.clone(),
                        options: Some(options),
                        summarize: Some(compacted),
                        resume: Some(resume == Some(CursorResume::Native)),
                    },
                    self.send_callbacks(&turn_input, &slot, &starting),
                )
                .await
                .map_err(|error| classify_cursor_model_rejection(&model_selection, error))?
        };
        // Nothing below awaits: the run is live, so its turn must be registered and watched.
        let run_id = run.run_id();
        let turn = Arc::new(ActiveCursorTurn {
            agent_id: run.agent_id(),
            provider_turn_id: id_allocator::provider_turn(&run_id),
            started_at: now_iso(),
            completed: watch::Sender::new(false),
            prompt: user_message.prompt,
            message: user_message.message,
            runtime_instructions: user_message.runtime_instructions,
            session: Arc::clone(&agent.session),
            summarize: compacted,
            compacted: AtomicBool::new(compacted),
            interrupted: AtomicBool::new(false),
            finalized: AtomicBool::new(false),
            turn_ended: AtomicBool::new(false),
            state: Mutex::default(),
            input: turn_input,
            run,
            run_id,
        });
        self.register_turn(
            &turn,
            &agent,
            &slot,
            resume,
            CursorDelivered {
                orchestration: !compacted && (delivered.orchestration || has_t3_mcp),
                device: !compacted && has_device_tools,
                background_wait: !compacted && (delivered.background_wait || has_t3_mcp),
                runtime: delivered.runtime.filter(|_| !compacted),
            },
        );
        let session = Arc::clone(&self);
        self.spawn(async move { session.watch_run(&turn).await });
        Ok(())
    }

    fn send_callbacks(
        self: &Arc<Self>,
        turn_input: &ProviderAdapterV2TurnInput,
        slot: &Arc<Mutex<SendSlot>>,
        starting: &Arc<AtomicBool>,
    ) -> CursorAgentSdkSendCallbacks {
        // Weak: the runner may keep the callbacks for as long as the agent lives.
        let session = Arc::downgrade(self);
        let slot = Arc::clone(slot);
        let on_delta = move |update: Value| -> BoxFuture<'static, Result<(), Value>> {
            let turn = {
                let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
                match &slot.turn {
                    Some(turn) => Some((Arc::clone(turn), update)),
                    None => {
                        slot.pending.push(update);
                        None
                    }
                }
            };
            if let (Some((turn, update)), Some(session)) = (turn, session.upgrade()) {
                session.handle_interaction_update(&turn, &update);
            }
            Box::pin(async { Ok(()) })
        };
        let session = Arc::downgrade(self);
        let shell_turn_input = Arc::new(turn_input.clone());
        let on_background_shell = move |shell| -> BoxFuture<'static, ()> {
            if let Some(session) = session.upgrade() {
                session.on_background_shell(&shell_turn_input, shell);
            }
            Box::pin(async {})
        };
        let session = Arc::downgrade(self);
        let starting = Arc::clone(starting);
        let on_startup_phase = move |phase: String| -> BoxFuture<'static, ()> {
            if let Some(session) = session.upgrade() {
                session.emit_startup_phase(Some(phase), &starting);
            }
            Box::pin(async {})
        };
        CursorAgentSdkSendCallbacks {
            on_delta: Some(Arc::new(on_delta)),
            on_background_shell: Some(Arc::new(on_background_shell)),
            on_startup_phase: Some(Arc::new(on_startup_phase)),
        }
    }

    /// Makes a sent run the active turn and replays the updates that came before it.
    fn register_turn(
        &self,
        turn: &Arc<ActiveCursorTurn>,
        agent: &CursorLiveAgent,
        slot: &Mutex<SendSlot>,
        resume: Option<CursorResume>,
        told: CursorDelivered,
    ) {
        // Held until the replay is done, so an update that arrives now queues behind it.
        let mut turn_state = turn.lock();
        let compacted = turn.is_compacted();
        {
            let mut state = self.state();
            // A resume sends no new instructions, and a native one still continues the stopped
            // request.
            if resume.is_none() {
                state.told = Some(CursorTold {
                    agent: agent.native_thread_id.clone(),
                    delivered: told,
                });
            }
            if !compacted && resume != Some(CursorResume::Native) {
                state.interrupted_prompt = None;
            }
            if !compacted {
                state.resumed_agent =
                    (resume == Some(CursorResume::Native)).then(|| agent.native_thread_id.clone());
            }
            state.active_turn = Some(Arc::clone(turn));
            state.latest_run_id = Some(turn.input.run_id.clone());
            self.events.turn(provider_turn_payload(
                turn,
                &turn_state,
                "running",
                ProviderTurnEnd::default(),
            ));
            self.emit_provider_thread(
                &mut state,
                &spread(
                    &turn.input.provider_thread,
                    json!({
                        "providerSessionId": id_of(&self.provider_session),
                        "status": "active",
                        "updatedAt": turn.started_at,
                    }),
                ),
                false,
            );
        }
        let pending = {
            let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
            slot.turn = Some(Arc::clone(turn));
            std::mem::take(&mut slot.pending)
        };
        for update in &pending {
            self.apply_interaction_update(turn, &mut turn_state, update);
        }
    }

    /// Waits for the run and ends its turn.
    async fn watch_run(&self, turn: &ActiveCursorTurn) {
        match turn.run.wait().await {
            Ok(result) => self.finish_run(turn, &result).await,
            Err(cause) => {
                let (status, failure) = if turn.is_interrupted() {
                    (CursorTurnEnd::Interrupted, None)
                } else {
                    (CursorTurnEnd::Failed, Some(run_failure(&cause)))
                };
                self.finalize_turn(turn, status, failure).await;
                self.log_warning(
                    "orchestration-v2.cursor-run-failed",
                    json!({
                        "providerSessionId": self.input.provider_session_id,
                        "providerThreadId": turn.provider_thread_id(),
                        "providerTurnId": turn.provider_turn_id,
                        "cause": runner_error_cause(&cause),
                    }),
                );
            }
        }
    }

    async fn finish_run(&self, turn: &ActiveCursorTurn, result: &Value) {
        let resume_failed = is_resume_failure_after_turn_ended(turn, result);
        let transport_failure = {
            let mut state = turn.lock();
            let text = str_field(result, "result").unwrap_or_default();
            // A summarize run's result is the summary, not an answer, and text from a resume that
            // made no progress is not the turn's answer.
            if state.assistant.next_segment == 0
                && !turn.summarize
                && !resume_failed
                && !text.is_empty()
                && !turn.is_finalized()
            {
                state.assistant_reply.push(text);
                append_text_segment(turn, &mut state, CursorTextKind::Assistant, text);
            }
            state.assistant_reply.failure()
        };
        if resume_failed {
            self.log_warning(
                "orchestration-v2.cursor-resume-failed-after-turn-ended",
                json!({
                    "providerSessionId": self.input.provider_session_id,
                    "providerThreadId": turn.provider_thread_id(),
                    "providerTurnId": turn.provider_turn_id,
                }),
            );
        }
        let status = if transport_failure.is_some() {
            CursorTurnEnd::Failed
        } else {
            terminal_status(turn, result)
        };
        let failure = (status == CursorTurnEnd::Failed).then(|| match &transport_failure {
            Some(message) => make_provider_failure(&ProviderFailureInput {
                message: Some(message),
                class: Some(OrchestrationV2ProviderFailureClass::TransportError),
                ..ProviderFailureInput::default()
            }),
            None => result_failure(result.get("error")),
        });
        self.finalize_turn(turn, status, failure).await;
    }

    /// `closeSession`, once: the runs' tasks stop first, as the session scope's do.
    pub async fn close(&self) {
        self.closing
            .get_or_init(|| async {
                let tasks = {
                    let mut state = self.state();
                    state.closed = true;
                    std::mem::take(&mut state.tasks)
                };
                for task in tasks {
                    task.abort();
                }
                self.stop_background_shells(None);
                let existing = self.state().live_agent.take();
                if let Some(existing) = existing {
                    let _ = existing.session.close().await;
                }
                if let Err(cause) = self.services.runner.assert_complete().await {
                    self.log_warning(
                        "orchestration-v2.cursor-runner-incomplete",
                        json!({
                            "providerSessionId": self.input.provider_session_id,
                            "cause": runner_error_cause(&cause),
                        }),
                    );
                }
            })
            .await;
    }

    /// Opens the agent of a stored provider thread with the session's own settings.
    async fn open_stored_agent(
        &self,
        provider_thread: &Value,
    ) -> Result<CursorLiveAgent, CursorFailure> {
        self.open_agent(&OpenAgentInput {
            operation: OpenAgentOperation::Resume {
                agent_id: &native_thread_id(provider_thread)?,
            },
            store_cwd: store_cwd_of(provider_thread),
            thread_id: self.app_thread_id(provider_thread),
            model_selection: &self.input.model_selection,
            runtime_policy: &self.input.runtime_policy,
        })
        .await
    }

    /// `providerThread.appThreadId ?? input.threadId`.
    fn app_thread_id<'a>(&'a self, provider_thread: &'a Value) -> &'a str {
        str_field(provider_thread, "appThreadId").unwrap_or(&self.input.thread_id)
    }

    /// The provider thread, idle and owned by this session.
    fn idle_thread(&self, provider_thread: &Value, now: &str) -> Value {
        spread(
            provider_thread,
            json!({
                "providerSessionId": self.input.provider_session_id,
                "status": "idle",
                "updatedAt": now,
            }),
        )
    }

    /// The failure as the adapter logs it; the error it raises keeps it as `cause`.
    fn log_lost_cause(&self, operation: &str, failure: &CursorFailure) {
        self.log_warning(
            "orchestration-v2.cursor-operation-failed",
            json!({
                "providerSessionId": self.input.provider_session_id,
                "operation": operation,
                "cause": failure.to_cause(),
            }),
        );
    }

    async fn ensure_thread(
        &self,
        input: &ProviderAdapterV2EnsureThreadInput,
    ) -> Result<Value, CursorFailure> {
        let opened = self
            .open_agent(&OpenAgentInput {
                operation: OpenAgentOperation::Create,
                store_cwd: None,
                thread_id: &input.thread_id,
                model_selection: &input.model_selection,
                runtime_policy: &input.runtime_policy,
            })
            .await?;
        Ok(make_provider_thread(
            id_allocator::provider_thread,
            MakeProviderThreadInput {
                provider_instance_id: &self.options.instance_id,
                app_thread_id: Some(&input.thread_id),
                provider_session_id: Some(&self.input.provider_session_id),
                native_thread_id: &opened.native_thread_id,
                store_cwd: &opened.store_cwd,
                owner_node_id: None,
                forked_from: None,
                now: &now_iso(),
            },
        ))
    }

    async fn resume_thread(&self, provider_thread: &Value) -> Result<Value, CursorFailure> {
        let opened = self.open_stored_agent(provider_thread).await?;
        Ok(with_store_cwd(
            &self.idle_thread(provider_thread, &now_iso()),
            &opened.store_cwd,
        ))
    }

    async fn steer_turn(&self, input: &ProviderAdapterV2SteerInput) -> Result<(), CursorFailure> {
        let turn = self
            .state()
            .active_turn
            .clone()
            .filter(|turn| !turn.is_finalized() && turn.provider_turn_id == input.provider_turn_id)
            .ok_or_else(|| not_active(&input.provider_turn_id))?;
        // The live run already has the runtime instructions from startTurn.
        let text = self
            .message_text(&input.message, turn.input.runtime_policy.cwd.as_deref())
            .await;
        if js_trim(&text).is_empty() {
            return Err(protocol_error("Cursor steer requires non-empty text.").into());
        }
        let outcome = match turn.run.steer(text) {
            Some(outcome) => outcome.await?,
            None => json!("revert_to_followup"),
        };
        if outcome == "complete_delivered" {
            return Ok(());
        }
        if turn.is_interrupted() {
            return Err(protocol_error(
                "Cursor steer was interrupted before the run could take it.",
            )
            .into());
        }
        Err(ProviderAdapterV2Error::SteerDeclined {
            driver: CURSOR_PROVIDER.to_owned(),
            provider_thread_id: id_of(&input.provider_thread).to_owned(),
            provider_turn_id: input.provider_turn_id.clone(),
        }
        .into())
    }

    async fn interrupt_turn(
        self: &Arc<Self>,
        input: &ProviderAdapterV2InterruptInput,
    ) -> Result<(), CursorFailure> {
        let provider_thread_id = id_of(&input.provider_thread);
        let turn = self.state().active_turn.clone();
        // A user Stop ends what the agent left running too; a steer leaves it alone.
        if input.request_runtime_restart == Some(true) {
            {
                let mut state = self.state();
                if let Some(run_id) = state.latest_run_id.clone() {
                    state.stopped_runs.insert(run_id);
                }
            }
            self.stop_background_shells(Some(provider_thread_id));
            if turn.is_none() {
                return Ok(());
            }
        }
        let turn = turn
            .filter(|turn| turn.provider_turn_id == input.provider_turn_id)
            .ok_or_else(|| not_active(&input.provider_turn_id))?;
        turn.interrupted.store(true, Ordering::SeqCst);
        turn.run.cancel().await?;
        let mut completed = turn.completed.subscribe();
        let settled = tokio::time::timeout(
            self.services.interrupt_timeout,
            completed.wait_for(|completed| *completed),
        )
        .await
        .is_ok();
        if settled {
            return Ok(());
        }
        self.log_warning(
            "orchestration-v2.cursor-interrupt-timeout",
            json!({
                "providerSessionId": self.input.provider_session_id,
                "providerThreadId": provider_thread_id,
                "providerTurnId": input.provider_turn_id,
            }),
        );
        // The session's own task, so a caller that gives up cannot leave the turn half settled.
        let session = Arc::clone(self);
        let finalize = self.spawn(async move {
            session
                .finalize_turn(&turn, CursorTurnEnd::Interrupted, None)
                .await;
        });
        if let Some(finalize) = finalize {
            let _ = finalize.await;
        }
        Ok(())
    }

    fn await_background_tasks(
        &self,
        input: &ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Vec<String> {
        let provider_thread_id = id_of(&input.provider_thread);
        let mut state = self.state();
        let mut matched: Vec<String> = Vec::new();
        for task_id in &input.task_ids {
            if matched.contains(task_id) {
                continue;
            }
            // Cursor shows the agent a shell's id and its pid; either names it.
            let shells = &mut state.background_shells;
            let shell = if shells.get(task_id).is_some() {
                shells.get_mut(task_id)
            } else {
                shells
                    .values_mut()
                    .find(|shell| shell.pid.is_some_and(|pid| pid.to_string() == *task_id))
            };
            if let Some(shell) =
                shell.filter(|shell| shell.provider_thread_id == provider_thread_id)
            {
                shell.awaited = input.awaited;
                matched.push(task_id.clone());
            }
        }
        if !matched.is_empty() {
            self.publish_background_shells(&mut state, provider_thread_id);
        }
        matched
    }

    async fn read_thread_snapshot(
        &self,
        provider_thread: &Value,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, CursorFailure> {
        let requested_agent_id = native_thread_id(provider_thread)?;
        let agent = self.open_stored_agent(provider_thread).await?;
        let messages = agent.session.list_messages().await?;
        let now = now_iso();
        let thread_id = self.app_thread_id(provider_thread);
        let projected = messages
            .iter()
            .filter_map(|message| {
                let text = text_from_agent_message(message);
                let role = str_field(message, "type");
                (!text.is_empty()).then(|| {
                    json!({
                        "createdBy": if role == Some("user") { "user" } else { "agent" },
                        "creationSource": "provider",
                        "id": id_allocator::message(str_field(message, "uuid").unwrap_or_default()),
                        "threadId": thread_id,
                        "runId": null,
                        "nodeId": null,
                        "role": role,
                        "text": text,
                        "attachments": [],
                        "streaming": false,
                        "createdAt": now,
                        "updatedAt": now,
                    })
                })
            })
            .collect();
        Ok(ProviderAdapterV2ThreadSnapshot {
            provider_thread: self.idle_thread(provider_thread, &now),
            messages: projected,
            reasoning_message_ids: None,
            runtime_requests: Vec::new(),
            provider_payload: Some(json!({ "agentId": requested_agent_id, "messages": messages })),
        })
    }

    /// The kept turns may predate a compaction, so the instructions are sent again.
    fn forget_conversation(&self, agent: &str, provider_thread_id: &str) {
        {
            let mut state = self.state();
            state.told = Some(CursorTold {
                agent: agent.to_owned(),
                delivered: CursorDelivered::default(),
            });
            state.interrupted_prompt = None;
            state.resumed_agent = None;
        }
        // A shell the discarded runs left running must not wake the rewound thread.
        self.stop_background_shells(Some(provider_thread_id));
    }

    async fn rollback_thread(
        &self,
        input: &ProviderAdapterV2RollbackThreadInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, CursorFailure> {
        let _permit = self.turn_permit.lock().await;
        let provider_thread = &input.provider_thread;
        let provider_thread_id = id_of(provider_thread);
        if let Some(current) = &self.state().active_turn {
            return Err(protocol_error(format!(
                "Cannot roll back Cursor provider thread {provider_thread_id} while turn {} is active.",
                current.provider_turn_id
            ))
            .into());
        }
        let now = now_iso();
        let rolled_back = |provider_thread| ProviderAdapterV2ThreadSnapshot {
            provider_thread,
            messages: Vec::new(),
            reasoning_message_ids: None,
            runtime_requests: Vec::new(),
            provider_payload: None,
        };
        if let ProviderAdapterV2RollbackTarget::ProviderTurn { provider_turn, .. } = &input.target {
            let kept_run_id = provider_turn
                .pointer("/nativeTurnRef/nativeId")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    protocol_error(format!(
                        "Provider turn {} has no Cursor run id.",
                        id_of(provider_turn)
                    ))
                })?;
            let agent = self.open_stored_agent(provider_thread).await?;
            let rewound = agent
                .session
                .rewind_after_run(kept_run_id.to_owned())
                .ok_or_else(|| {
                    protocol_error("This Cursor SDK session cannot rewind its conversation.")
                })?;
            rewound.await?;
            self.forget_conversation(&agent.native_thread_id, provider_thread_id);
            let _ = agent.session.close().await;
            self.state().live_agent = None;
            return Ok(rolled_back(self.idle_thread(provider_thread, &now)));
        }
        // The first run starts without a checkpoint, so there is nothing to rewind onto.
        let opened = self
            .open_agent(&OpenAgentInput {
                operation: OpenAgentOperation::Create,
                store_cwd: None,
                thread_id: self.app_thread_id(provider_thread),
                model_selection: &self.input.model_selection,
                runtime_policy: &self.input.runtime_policy,
            })
            .await?;
        self.forget_conversation(&opened.native_thread_id, provider_thread_id);
        let restarted = spread(
            &self.idle_thread(provider_thread, &now),
            json!({
                "nativeThreadRef": native_ref(&opened.native_thread_id, "strong"),
                "nativeConversationHeadRef": null,
            }),
        );
        Ok(rolled_back(with_store_cwd(&restarted, &opened.store_cwd)))
    }
}

/// `{ ...nativeMetadata, cursorStoreCwd }`.
fn with_store_cwd(provider_thread: &Value, store_cwd: &str) -> Value {
    let metadata = provider_thread
        .get("nativeMetadata")
        .cloned()
        .unwrap_or_default();
    spread(
        provider_thread,
        json!({ "nativeMetadata": spread(&metadata, json!({ "cursorStoreCwd": store_cwd })) }),
    )
}

fn not_active(provider_turn_id: &str) -> ProviderAdapterV2Error {
    protocol_error(format!(
        "Cursor provider turn {provider_turn_id} is not active."
    ))
}

/// The failure of a run that ended with `status: "error"`.
fn result_failure(error: Option<&Value>) -> OrchestrationV2ProviderFailure {
    let shape = error.map(SdkErrorShape::from);
    let kind = cursor_limit_kind(None, shape.as_ref());
    let rate = kind == Some(CursorLimitKind::Rate);
    let message = error.and_then(|error| str_field(error, "message"));
    make_provider_failure(&ProviderFailureInput {
        cause: error,
        // makeProviderFailure never reads a cause's own text.
        message: if rate {
            Some(CURSOR_RATE_LIMIT_MESSAGE)
        } else {
            message
        },
        code: rate.then_some("rate_limit"),
        class: Some(match kind {
            Some(CursorLimitKind::Usage) => OrchestrationV2ProviderFailureClass::UsageLimit,
            _ => OrchestrationV2ProviderFailureClass::ProviderError,
        }),
        ..ProviderFailureInput::default()
    })
}

/// The failure of a run whose wait itself failed.
fn run_failure(cause: &CursorAgentSdkRunnerError) -> OrchestrationV2ProviderFailure {
    let kind = cursor_limit_kind(Some(cause), None);
    let rate = kind == Some(CursorLimitKind::Rate);
    let message = cursor_sdk_failure_message(cause);
    make_provider_failure(&ProviderFailureInput {
        cause: Some(&runner_error_cause(cause)),
        message: Some(if rate {
            CURSOR_RATE_LIMIT_MESSAGE
        } else {
            message.as_str()
        }),
        code: rate.then_some("rate_limit"),
        class: Some(match kind {
            Some(CursorLimitKind::Usage) => OrchestrationV2ProviderFailureClass::UsageLimit,
            Some(CursorLimitKind::Rate) => OrchestrationV2ProviderFailureClass::ProviderError,
            None => OrchestrationV2ProviderFailureClass::TransportError,
        }),
        ..ProviderFailureInput::default()
    })
}

/// `runtime`: the session's methods. Dropping it closes the session.
pub struct CursorSessionRuntime {
    session: Arc<CursorSession>,
}

impl CursorSessionRuntime {
    pub fn new(session: Arc<CursorSession>) -> Self {
        Self { session }
    }

    /// Ends the session's scope.
    pub async fn close(&self) {
        self.session.close().await;
    }
}

impl Drop for CursorSessionRuntime {
    fn drop(&mut self) {
        let session = Arc::clone(&self.session);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { session.close().await });
        }
    }
}

impl ProviderAdapterV2SessionRuntime for CursorSessionRuntime {
    fn instance_id(&self) -> &str {
        &self.session.options.instance_id
    }

    fn driver(&self) -> &str {
        CURSOR_PROVIDER
    }

    fn provider_session_id(&self) -> &str {
        &self.session.input.provider_session_id
    }

    fn provider_session(&self) -> OrchestrationV2ProviderSession {
        self.session.provider_session.clone()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        self.session.events.stream()
    }

    /// `close` stops every shell, so idle release must wait while any still runs.
    fn background_tasks_end_with_process(&self) -> Option<bool> {
        Some(true)
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(&self.session);
        Some(Box::pin(async move {
            !session.state().background_shells.is_empty()
        }))
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: OrchestrationV2ProviderThread,
        _options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(&self.session);
        Some(Box::pin(async move {
            session
                .state()
                .background_shells
                .values()
                .any(|shell| shell.provider_thread_id == id_of(&provider_thread))
        }))
    }

    fn get_model_context_window(
        &self,
        model_selection: &ModelSelection,
        _cwd: Option<&str>,
    ) -> Option<u64> {
        if model_selection.instance_id != self.session.options.instance_id {
            return None;
        }
        cursor_context_window_tokens(&json!(model_selection), &self.session.options.models())
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            session.ensure_thread(&input).await.map_err(|failure| {
                session.log_lost_cause("ensureThread", &failure);
                ProviderAdapterV2Error::EnsureThread {
                    driver: CURSOR_PROVIDER.to_owned(),
                    thread_id: input.thread_id,
                    cause: Some(Box::new(failure.to_cause())),
                }
            })
        })
    }

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            let resumed = session.resume_thread(&input.provider_thread).await;
            resumed.map_err(|failure| {
                session.log_lost_cause("resumeThread", &failure);
                ProviderAdapterV2Error::ResumeThread {
                    driver: CURSOR_PROVIDER.to_owned(),
                    provider_session_id: session.input.provider_session_id.clone(),
                    provider_thread_id: id_of(&input.provider_thread).to_owned(),
                    cause: Some(Box::new(failure.to_cause())),
                }
            })
        })
    }

    fn start_turn(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        Box::pin(Arc::clone(&self.session).start_turn(input))
    }

    fn resume_turn(
        &self,
        input: ProviderAdapterV2ResumeTurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        Some(self.start_turn(resume_turn_input(input)))
    }

    fn compact_thread(
        &self,
        mut input: ProviderAdapterV2TurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        input.message.text = "/compress".to_owned();
        Some(self.start_turn(input))
    }

    fn steer_turn(
        &self,
        input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            session
                .steer_turn(&input)
                .await
                .map_err(|failure| match failure {
                    CursorFailure::Adapter(
                        declined @ ProviderAdapterV2Error::SteerDeclined { .. },
                    ) => declined,
                    failure => {
                        session.log_lost_cause("steerTurn", &failure);
                        ProviderAdapterV2Error::SteerRun {
                            driver: CURSOR_PROVIDER.to_owned(),
                            provider_thread_id: id_of(&input.provider_thread).to_owned(),
                            provider_turn_id: input.provider_turn_id,
                            cause: Some(Box::new(failure.to_cause())),
                        }
                    }
                })
        })
    }

    fn await_background_tasks(
        &self,
        input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Option<
        BoxFuture<
            'static,
            Result<ProviderAdapterV2AwaitBackgroundTasksResult, ProviderAdapterV2Error>,
        >,
    > {
        let session = Arc::clone(&self.session);
        Some(Box::pin(async move {
            Ok(ProviderAdapterV2AwaitBackgroundTasksResult {
                matched: session.await_background_tasks(&input),
            })
        }))
    }

    fn stop_task(
        &self,
        input: ProviderAdapterV2StopTaskInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        let session = Arc::clone(&self.session);
        Some(Box::pin(async move {
            let stop = session
                .state()
                .background_shells
                .get(&input.task_id)
                .filter(|shell| shell.provider_thread_id == id_of(&input.provider_thread))
                .map(|shell| Arc::clone(&shell.stop));
            if let Some(stop) = stop {
                stop();
            }
            Ok(())
        }))
    }

    fn interrupt_turn(
        &self,
        input: ProviderAdapterV2InterruptInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            session.interrupt_turn(&input).await.map_err(|failure| {
                session.log_lost_cause("interruptTurn", &failure);
                ProviderAdapterV2Error::Interrupt {
                    driver: CURSOR_PROVIDER.to_owned(),
                    provider_thread_id: id_of(&input.provider_thread).to_owned(),
                    provider_turn_id: input.provider_turn_id,
                    cause: Some(Box::new(failure.to_cause())),
                }
            })
        })
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let refused: CursorFailure =
            protocol_error("Cursor Agent SDK does not expose interactive approval requests.")
                .into();
        self.session
            .log_lost_cause("respondToRuntimeRequest", &refused);
        let cause = Some(Box::new(refused.to_cause()));
        Box::pin(async move {
            Err(ProviderAdapterV2Error::RuntimeRequestResponse {
                driver: CURSOR_PROVIDER.to_owned(),
                request_id: input.request_id,
                cause,
            })
        })
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            let snapshot = session.read_thread_snapshot(&input.provider_thread).await;
            snapshot.map_err(|failure| {
                session.log_lost_cause("readThreadSnapshot", &failure);
                ProviderAdapterV2Error::ReadThreadSnapshot {
                    driver: CURSOR_PROVIDER.to_owned(),
                    provider_thread_id: id_of(&input.provider_thread).to_owned(),
                    cause: Some(Box::new(failure.to_cause())),
                }
            })
        })
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        let session = Arc::clone(&self.session);
        Box::pin(async move {
            session.rollback_thread(&input).await.map_err(|failure| {
                session.log_lost_cause("rollbackThread", &failure);
                let (ProviderAdapterV2RollbackTarget::ThreadStart { checkpoint_id, .. }
                | ProviderAdapterV2RollbackTarget::ProviderTurn { checkpoint_id, .. }) =
                    input.target;
                ProviderAdapterV2Error::RollbackThread {
                    driver: CURSOR_PROVIDER.to_owned(),
                    provider_thread_id: id_of(&input.provider_thread).to_owned(),
                    checkpoint_id: Some(checkpoint_id),
                    cause: Some(Box::new(failure.to_cause())),
                }
            })
        })
    }

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        self.session.log_warning(
            "orchestration-v2.cursor-operation-failed",
            json!({
                "providerSessionId": self.session.input.provider_session_id,
                "operation": "forkThread",
                "cause": "Cursor Agent SDK does not expose native agent forks.",
            }),
        );
        Box::pin(async move {
            Err(ProviderAdapterV2Error::ForkThread {
                driver: CURSOR_PROVIDER.to_owned(),
                provider_thread_id: id_of(&input.source_provider_thread).to_owned(),
                cause: Some(Box::new(json!(
                    "Cursor Agent SDK does not expose native agent forks."
                ))),
            })
        })
    }
}

#[cfg(test)]
#[path = "adapter_tests.rs"]
mod adapter_tests;
