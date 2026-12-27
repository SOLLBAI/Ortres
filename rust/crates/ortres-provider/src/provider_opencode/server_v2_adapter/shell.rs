//! Port of `adapter.ts` lines 846–858 and 5368–5672 (part 12, #2637): the rest of the session
//! runtime, and the adapter that opens sessions.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream;
use serde_json::{Value, json};

use super::claude_usage_limit::{borrow, boundary_after, deliver, root_of, supports_native_goals};
use super::state::ServerLink;
use super::wake::{
    DECLINED, DISMISSED, FORM_GONE, PERMISSION_GONE, approves, declined_note, form_answer,
    native_ref, session_id_of,
};
use super::window::unless_gone;
use super::{
    FileStat, OPEN_CODE2_PROVIDER_CAPABILITIES, OPENCODE_PROVIDER, OpenCode2Failure,
    OpenCode2Session, OpenCode2SessionContext, OpenCode2Timeouts, PendingNative, PendingRequest,
    Rule, ThreadState, now_iso, text_at, within,
};
use crate::provider_acp::server_adapter::can_report_background_work::LiveValue;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2ResumeTurnInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput, ProviderApprovalDecision, resume_turn_input,
};
use crate::provider_core::selection_transition::turn_scoped_selection_transition;
use crate::provider_core::server_id_allocator::{IdAllocatorV2, derive};
use crate::provider_core::server_inference_gateway::{CredentialLease, InferenceGatewayAccess};
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, OrchestrationV2ProviderSession,
    OrchestrationV2ProviderThread, ProviderAdapterV2, ProviderAdapterV2AwaitBackgroundTasksInput,
    ProviderAdapterV2AwaitBackgroundTasksResult, ProviderAdapterV2EventStream,
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackTarget, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2StopTaskInput,
    ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2UnloadThreadInput,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use crate::provider_opencode::server_adapter::abort_descendants::lock;
use crate::provider_opencode::server_adapter::active_open_code_turn::{
    OpenCodeLogWarning, protocol_error,
};
use crate::provider_opencode::server_adapter::task_session_id::OpenCodeProviderHost;
use crate::provider_opencode::server_v2_open_code2_server::OpenCode2Server;
use crate::provider_options::ModelSelection;
use crate::server_mcp_provider_sessions::McpProviderSessions;

const CLOSING_INTERRUPT_TIMEOUT: Duration = Duration::from_secs(1);

type Operation<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

fn protocol_failure(detail: String) -> OpenCode2Failure {
    protocol_error(OPENCODE_PROVIDER, detail, None).into()
}

/// [`protocol_error`] that keeps what failed.
fn caused_protocol_error(detail: &str, inner: Value) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: OPENCODE_PROVIDER.to_owned(),
        detail: detail.to_owned(),
        reason: None,
        payload: None,
        cause: Some(Box::new(inner)),
    }
}

fn decision_text(decision: ProviderApprovalDecision) -> &'static str {
    match decision {
        ProviderApprovalDecision::Accept => "accept",
        ProviderApprovalDecision::AcceptForSession => "acceptForSession",
        ProviderApprovalDecision::AcceptAlways => "acceptAlways",
        ProviderApprovalDecision::Decline => "decline",
        ProviderApprovalDecision::Cancel => "cancel",
    }
}

impl OpenCode2Session {
    fn thread_of(&self, provider_thread: &Value) -> Option<Arc<ThreadState>> {
        self.thread(provider_thread["nativeThreadRef"]["nativeId"].as_str()?)
    }

    /// `stopTask`.
    async fn stop_task(
        self: &Arc<Self>,
        input: ProviderAdapterV2StopTaskInput,
    ) -> Result<(), OpenCode2Failure> {
        let shell = self.shell(&input.task_id);
        let state = self.thread_of(&input.provider_thread);
        let (Some(shell), Some(state)) = (shell, state) else {
            return Ok(());
        };
        let sessions = self.sessions_of(&state);
        if !sessions.iter().any(|it| Arc::ptr_eq(it, &shell.state)) {
            return Ok(());
        }
        let _permit = self.lock.lock().await;
        self.stop_shell(&input.task_id).await.map_err(|failure| {
            self.log_failure("Could not stop an OpenCode shell.", &failure);
            let detail = "Could not stop the OpenCode shell.";
            caused_protocol_error(detail, failure.to_cause()).into()
        })
    }

    /// `unloadThread`.
    async fn unload_thread(&self, provider_thread: &Value) {
        let Some(state) = self.thread_of(provider_thread) else {
            return;
        };
        if state.active().is_some() || self.has_background(&state) {
            return;
        }
        let unloaded: Vec<_> = {
            let mut session = self.state();
            let owned = session.child_owners.iter();
            let children: Vec<String> = owned
                .filter(|(_, owner)| Arc::ptr_eq(owner, &state))
                .map(|(child, _)| child.clone())
                .collect();
            session.threads.remove(&state.session_id);
            children
                .iter()
                .map(|child| {
                    let owner = session.child_owners.remove(child);
                    (owner, session.threads.remove(child))
                })
                .collect()
        };
        drop(unloaded);
        let mcp = state.fields().mcp.clone();
        if let Some(mcp) = mcp {
            self.remove_mcp(&mcp).await;
        }
    }

    /// `respondToRuntimeRequest`.
    async fn respond_to_runtime_request(
        self: &Arc<Self>,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Result<(), OpenCode2Failure> {
        let request_id = &input.request_id;
        let entry = self.state().pending.get(request_id).cloned();
        let entry = entry.filter(|entry| !entry.answering.load(Ordering::SeqCst));
        let Some(entry) = entry else {
            let detail = format!("No pending OpenCode request {request_id}");
            return Err(protocol_failure(detail));
        };
        let asks_permission = matches!(entry.native, PendingNative::Permission { .. });
        if asks_permission && input.decision.is_none() {
            let detail = format!("OpenCode approval request {request_id} requires a decision");
            return Err(protocol_failure(detail));
        }
        if entry.answering.swap(true, Ordering::SeqCst) {
            let detail = format!("No pending OpenCode request {request_id}");
            return Err(protocol_failure(detail));
        }
        // Native always grants persist in the asking subagent's project, not its parent's.
        let asker = self
            .thread(&entry.session_id)
            .unwrap_or_else(|| Arc::clone(&entry.state));
        let delivered = match (&entry.native, input.decision) {
            (
                PendingNative::Permission {
                    id,
                    action,
                    resources,
                    save,
                },
                Some(decision),
            ) => {
                if matches!(
                    decision,
                    ProviderApprovalDecision::AcceptForSession
                        | ProviderApprovalDecision::AcceptAlways
                ) {
                    self.grant(&asker, action, save).await;
                }
                if decision == ProviderApprovalDecision::Decline {
                    self.note_declined(&entry, action, resources).await;
                }
                self.reply_to_permission(&entry.session_id, id, decision)
                    .await
            }
            (PendingNative::Permission { .. }, None) => false,
            (PendingNative::Form { id, form }, decision) => {
                let dismissed = matches!(
                    decision,
                    Some(ProviderApprovalDecision::Decline | ProviderApprovalDecision::Cancel)
                );
                let answers = input.answers.as_ref().filter(|_| !dismissed);
                let answer = answers.map(|answers| Value::Object(form_answer(form, answers)));
                self.answer_form(&asker, &entry.session_id, id, answer)
                    .await
            }
        };
        self.forget_request(&entry);
        if !delivered {
            self.abandon_request(&asker, "answer not delivered").await;
        }
        Ok(())
    }

    /// Allows an action on these resources for the rest of the session.
    async fn grant(self: &Arc<Self>, asker: &Arc<ThreadState>, action: &str, save: &[String]) {
        {
            let mut fields = asker.fields();
            for resource in save {
                let known = fields
                    .grants
                    .iter()
                    .any(|grant| grant.action == action && grant.resource == *resource);
                if !known {
                    fields.grants.push(Rule {
                        action: action.to_owned(),
                        resource: resource.clone(),
                        effect: "allow".to_owned(),
                    });
                }
            }
        }
        let policy = root_of(asker).fields().policy.clone();
        let written = self.write_rules(asker, policy).await;
        self.log_ignored("Could not write an OpenCode session's rules.", written);
    }

    async fn note_declined(&self, entry: &PendingRequest, action: &str, resources: &[String]) {
        let note = json!({
            "text": declined_note(action, resources),
            "delivery": "steer",
            "resume": false,
        });
        let client = self.client();
        let noted = client.session_synthetic(&entry.session_id, note);
        let noted = within(self.timeouts.request_reply, noted).await;
        self.log_ignored("Could not tell OpenCode about a declined request.", noted);
    }

    async fn reply_to_permission(
        &self,
        session_id: &str,
        id: &str,
        decision: ProviderApprovalDecision,
    ) -> bool {
        let approved = approves(decision_text(decision));
        let mut reply = json!({
            "sessionID": session_id,
            "requestID": id,
            "decision": if approved { "once" } else { "reject" },
        });
        if decision == ProviderApprovalDecision::Decline {
            reply["message"] = json!(DECLINED);
        }
        let (client, reply) = (&self.client(), &reply);
        let answer =
            || async move { unless_gone(client.permission_reply(reply).await, &PERMISSION_GONE) };
        deliver(self.timeouts.request_reply, answer).await
    }

    async fn answer_form(
        &self,
        asker: &ThreadState,
        session_id: &str,
        id: &str,
        answer: Option<Value>,
    ) -> bool {
        // Without a message OpenCode aborts the step, and a background subagent never reports.
        let message = asker.fields().subagent.is_some().then_some(DISMISSED);
        let (client, answer) = (&self.client(), &answer);
        let send = || async move {
            let answered = match answer {
                Some(answer) => client.form_reply(session_id, id, answer.clone()).await,
                None => client.form_cancel(session_id, id, message).await,
            };
            unless_gone(answered, &FORM_GONE)
        };
        deliver(self.timeouts.request_reply, send).await
    }

    /// `readThreadSnapshot`.
    async fn read_thread_snapshot(
        &self,
        provider_thread: &Value,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, OpenCode2Failure> {
        let session_id = session_id_of(provider_thread)?;
        self.snapshot_of(provider_thread, &session_id).await
    }

    /// `rollbackThread`, inside the session's gate.
    async fn rollback_thread(
        self: &Arc<Self>,
        input: &ProviderAdapterV2RollbackThreadInput,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, OpenCode2Failure> {
        let provider_thread = &input.provider_thread;
        let session_id = session_id_of(provider_thread)?;
        self.ensure_quiet(&session_id, "roll back").await?;
        if self.thread(&session_id).is_none() {
            self.resume_within(ProviderAdapterV2ResumeThreadInput {
                provider_thread: provider_thread.clone(),
                thread_id: None,
                model_selection: None,
                runtime_policy: None,
                imported_native_session: None,
            })
            .await?;
            self.ensure_quiet(&session_id, "roll back").await?;
        }
        let kept = match &input.target {
            ProviderAdapterV2RollbackTarget::ProviderTurn { provider_turn, .. } => {
                Some(provider_turn)
            }
            ProviderAdapterV2RollbackTarget::ThreadStart { .. } => None,
        };
        let prompts = self.user_messages(&session_id, &[]).await?;
        let provider_thread_id = text_at(provider_thread, "id");
        let turns = &input.provider_thread_turns;
        if let Some(boundary) = boundary_after(turns, &provider_thread_id, kept, &prompts)? {
            self.roll_back_to(&session_id, &boundary).await?;
        }
        self.snapshot_of(provider_thread, &session_id).await
    }

    /// `forkThread`, inside the source session's gate.
    async fn fork_thread(
        self: &Arc<Self>,
        input: &ProviderAdapterV2ForkThreadInput,
    ) -> Result<Value, OpenCode2Failure> {
        let source = &input.source_provider_thread;
        let source_id = session_id_of(source)?;
        let source_thread_id = text_at(source, "id");
        // Fork only quiet history; OpenCode otherwise copies partially written runs.
        self.ensure_quiet(&source_id, "fork").await?;
        let turns = input.source_provider_turns.as_deref().unwrap_or_default();
        let mut forked_from = json!({ "providerThreadId": source_thread_id });
        let mut before = None;
        if let Some(turn_id) = &input.provider_turn_id {
            let selected = turns.iter().find(|turn| turn["id"] == turn_id.as_str());
            let Some(selected) = selected else {
                let detail = format!("OpenCode fork boundary turn {turn_id} was not found");
                return Err(protocol_failure(detail));
            };
            let kinds = ["user", "synthetic"];
            let prompts = self.user_messages(&source_id, &kinds).await?;
            before = boundary_after(turns, &source_thread_id, Some(selected), &prompts)?;
            forked_from["providerTurnId"] = json!(turn_id);
        }
        let forked = self
            .client()
            .session_fork(&source_id, before.as_deref())
            .await?;
        let forked_id = text_at(&forked, "id");
        let created_at = now_iso();
        let provider_thread = json!({
            "id": derive::provider_thread(OPENCODE_PROVIDER, None, &forked_id),
            "driver": OPENCODE_PROVIDER,
            "providerInstanceId": self.instance_id,
            "providerSessionId": self.input.provider_session_id,
            "appThreadId": input.target_thread_id,
            "ownerNodeId": input.owner_node_id,
            "nativeThreadRef": native_ref(&forked_id),
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": forked_from,
            "createdAt": created_at,
            "updatedAt": created_at,
        });
        // Forks inherit source worktrees and skip initial resume; relocate to the destination now.
        let policy = input.runtime_policy.as_ref();
        let cwd = policy.and_then(|policy| policy.cwd.as_deref());
        let native_directory = text_at(&forked["location"], "directory");
        let directory = cwd.unwrap_or(&native_directory);
        let state = self.register(provider_thread, &forked, directory);
        let policy = policy
            .cloned()
            .unwrap_or_else(|| state.fields().policy.clone());
        self.write_rules(&state, policy).await?;
        if let Some(cwd) = cwd.filter(|cwd| *cwd != native_directory) {
            self.client().session_move(&forked_id, cwd).await?;
        }
        let provider_thread = state.fields().provider_thread.clone();
        Ok(provider_thread)
    }

    /// External servers outlive T3; stop their turns before losing observation.
    async fn interrupt_external_turns(self: &Arc<Self>) {
        let mut threads = self.threads();
        threads.retain(|state| state.active().is_some());
        let stops: Vec<BoxFuture<'static, ()>> = threads
            .into_iter()
            .map(|state| {
                let session = Arc::clone(self);
                let stop: BoxFuture<'static, ()> = Box::pin(async move {
                    let limit = CLOSING_INTERRUPT_TIMEOUT;
                    let stopped = session.interrupt_session(&state.session_id, limit).await;
                    session.log_ignored("Could not stop an OpenCode session.", stopped);
                });
                stop
            })
            .collect();
        stream::iter(stops)
            .buffer_unordered(8)
            .for_each(std::future::ready)
            .await;
    }
}

/// What an open session holds until it closes.
struct OpenedSession {
    session: Arc<OpenCode2Session>,
    link: Arc<ServerLink>,
    /// The connection it opened with belongs to the user.
    external: bool,
    attribution: Mutex<Option<CredentialLease>>,
    closing: tokio::sync::OnceCell<()>,
}

impl OpenedSession {
    async fn close(self: &Arc<Self>) {
        self.closing
            .get_or_init(|| async {
                let opened = Arc::clone(self);
                // On its own task, so a dropped caller cannot leave the scope half closed.
                let _ = tokio::spawn(async move { opened.end_scope().await }).await;
            })
            .await;
    }

    async fn end_scope(&self) {
        self.session.remove_all_mcp().await;
        if self.external {
            self.session.interrupt_external_turns().await;
        }
        self.session.release();
        self.session.events.end();
        let borrowed = lock(&self.link.borrowed).take();
        drop(borrowed);
        let attribution = lock(&self.attribution).take();
        if let Some(attribution) = attribution {
            attribution.release().await;
        }
    }
}

/// `runtime`. Dropping it closes the session.
pub struct OpenCode2SessionRuntime {
    opened: Arc<OpenedSession>,
    provider_session: LiveValue<Value>,
}

impl Drop for OpenCode2SessionRuntime {
    fn drop(&mut self) {
        let opened = Arc::clone(&self.opened);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { opened.close().await });
        }
    }
}

impl OpenCode2SessionRuntime {
    /// Ends the session's scope.
    pub async fn close(&self) {
        self.opened.close().await;
    }

    pub fn session(&self) -> &Arc<OpenCode2Session> {
        &self.opened.session
    }

    /// Runs `operation`; `wrap` names a failure that is not the adapter's own yet.
    fn operation<T, F>(
        &self,
        operation: impl FnOnce(Arc<OpenCode2Session>) -> F,
        wrap: impl FnOnce(Value) -> ProviderAdapterV2Error + Send + 'static,
    ) -> Operation<T>
    where
        F: Future<Output = Result<T, OpenCode2Failure>> + Send + 'static,
    {
        let session = Arc::clone(self.session());
        let running = operation(Arc::clone(&session));
        Box::pin(async move {
            let answer = running.await;
            answer.map_err(|failure| session.adapter_error(failure, wrap))
        })
    }
}

impl ProviderAdapterV2SessionRuntime for OpenCode2SessionRuntime {
    fn instance_id(&self) -> &str {
        &self.session().instance_id
    }

    fn driver(&self) -> &str {
        OPENCODE_PROVIDER
    }

    fn provider_session_id(&self) -> &str {
        &self.session().input.provider_session_id
    }

    fn provider_session(&self) -> OrchestrationV2ProviderSession {
        self.session().state().session.clone()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        self.session().events.stream()
    }

    /// Idle release must wait for background children and held wakes after parent settlement.
    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(self.session());
        Some(Box::pin(async move {
            let threads = session.threads();
            threads.iter().any(|state| session.owes_work(state))
        }))
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: OrchestrationV2ProviderThread,
        _options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(self.session());
        Some(Box::pin(async move {
            let state = session.thread_of(&provider_thread);
            state.is_some_and(|state| session.has_background(&state))
        }))
    }

    fn get_model_context_window(
        &self,
        model_selection: &ModelSelection,
        cwd: Option<&str>,
    ) -> Option<u64> {
        let session = self.session();
        if model_selection.instance_id != session.instance_id {
            return None;
        }
        let provider_session = self.provider_session();
        let cwd = cwd.or(provider_session["cwd"].as_str());
        session.window_of(cwd, &model_selection.model)
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> Operation<OrchestrationV2ProviderThread> {
        let thread_id = input.thread_id.clone();
        self.operation(
            |session| async move { session.ensure_thread(input).await },
            |cause| ProviderAdapterV2Error::EnsureThread {
                driver: OPENCODE_PROVIDER.to_owned(),
                thread_id,
                cause: Some(Box::new(cause)),
            },
        )
    }

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> Operation<OrchestrationV2ProviderThread> {
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let session = Arc::clone(self.session());
        self.operation(
            |session| async move { session.resume_thread(input).await },
            move |cause| session.resume_error(provider_thread_id, cause),
        )
    }

    fn compact_thread(&self, mut input: ProviderAdapterV2TurnInput) -> Option<Operation<()>> {
        input.message.text = "/compact".to_owned();
        Some(self.start_turn(input))
    }

    fn resume_turn(&self, input: ProviderAdapterV2ResumeTurnInput) -> Option<Operation<()>> {
        Some(self.start_turn(resume_turn_input(input)))
    }

    fn start_turn(&self, input: ProviderAdapterV2TurnInput) -> Operation<()> {
        let thread_id = input.thread_id.clone();
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let run_id = input.run_id.clone();
        self.operation(
            |session| async move { session.start_turn(input).await },
            |cause| ProviderAdapterV2Error::TurnStart {
                driver: OPENCODE_PROVIDER.to_owned(),
                thread_id,
                provider_thread_id,
                run_id,
                cause: Some(Box::new(cause)),
                refused_before_prompt: None,
            },
        )
    }

    fn steer_turn(&self, input: ProviderAdapterV2SteerInput) -> Operation<()> {
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let provider_turn_id = input.provider_turn_id.clone();
        self.operation(
            |session| async move { session.steer_turn(input).await },
            |cause| ProviderAdapterV2Error::SteerRun {
                driver: OPENCODE_PROVIDER.to_owned(),
                provider_thread_id,
                provider_turn_id,
                cause: Some(Box::new(cause)),
            },
        )
    }

    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Operation<()> {
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let provider_turn_id = input.provider_turn_id.clone();
        self.operation(
            |session| async move { session.interrupt_turn(input).await },
            |cause| ProviderAdapterV2Error::Interrupt {
                driver: OPENCODE_PROVIDER.to_owned(),
                provider_thread_id,
                provider_turn_id,
                cause: Some(Box::new(cause)),
            },
        )
    }

    fn await_background_tasks(
        &self,
        input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Option<Operation<ProviderAdapterV2AwaitBackgroundTasksResult>> {
        let session = Arc::clone(self.session());
        Some(Box::pin(async move {
            let matched = session.await_background_tasks(input).await;
            Ok(ProviderAdapterV2AwaitBackgroundTasksResult { matched })
        }))
    }

    fn stop_task(&self, input: ProviderAdapterV2StopTaskInput) -> Option<Operation<()>> {
        Some(self.operation(
            |session| async move { session.stop_task(input).await },
            |cause| {
                let detail = "Could not stop the OpenCode shell.";
                caused_protocol_error(detail, cause)
            },
        ))
    }

    fn unload_thread(&self, input: ProviderAdapterV2UnloadThreadInput) -> Option<Operation<()>> {
        let session = Arc::clone(self.session());
        Some(Box::pin(async move {
            session.unload_thread(&input.provider_thread).await;
            Ok(())
        }))
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Operation<()> {
        let request_id = input.request_id.clone();
        self.operation(
            |session| async move { session.respond_to_runtime_request(input).await },
            |cause| ProviderAdapterV2Error::RuntimeRequestResponse {
                driver: OPENCODE_PROVIDER.to_owned(),
                request_id,
                cause: Some(Box::new(cause)),
            },
        )
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Operation<ProviderAdapterV2ThreadSnapshot> {
        let provider_thread_id = text_at(&input.provider_thread, "id");
        self.operation(
            |session| async move { session.read_thread_snapshot(&input.provider_thread).await },
            |cause| ProviderAdapterV2Error::ReadThreadSnapshot {
                driver: OPENCODE_PROVIDER.to_owned(),
                provider_thread_id,
                cause: Some(Box::new(cause)),
            },
        )
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Operation<ProviderAdapterV2ThreadSnapshot> {
        let provider_thread_id = text_at(&input.provider_thread, "id");
        let (ProviderAdapterV2RollbackTarget::ThreadStart { checkpoint_id, .. }
        | ProviderAdapterV2RollbackTarget::ProviderTurn { checkpoint_id, .. }) = &input.target;
        let checkpoint_id = Some(checkpoint_id.clone());
        self.operation(
            |session| async move {
                let rollback = session.rollback_thread(&input);
                session.exclusive(&input.provider_thread, rollback).await
            },
            |cause| ProviderAdapterV2Error::RollbackThread {
                driver: OPENCODE_PROVIDER.to_owned(),
                provider_thread_id,
                checkpoint_id,
                cause: Some(Box::new(cause)),
            },
        )
    }

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> Operation<OrchestrationV2ProviderThread> {
        let provider_thread_id = text_at(&input.source_provider_thread, "id");
        self.operation(
            |session| async move {
                let fork = session.fork_thread(&input);
                session.exclusive(&input.source_provider_thread, fork).await
            },
            |cause| ProviderAdapterV2Error::ForkThread {
                driver: OPENCODE_PROVIDER.to_owned(),
                provider_thread_id,
                cause: Some(Box::new(cause)),
            },
        )
    }
}

/// The services `make` reads.
#[derive(Clone)]
pub struct OpenCode2AdapterServices {
    pub server: Arc<OpenCode2Server>,
    pub id_allocator: Arc<IdAllocatorV2>,
    pub host: OpenCodeProviderHost,
    pub mcp_sessions: McpProviderSessions,
    pub continuation_requests: ProviderContinuationRequests,
    /// `InferenceGatewayAccess`, on a host that has T3's gateway.
    pub gateway: Option<InferenceGatewayAccess>,
    pub log_warning: OpenCodeLogWarning,
    pub stat: FileStat,
    pub timeouts: OpenCode2Timeouts,
}

/// The adapter `make` gives.
#[derive(Clone)]
pub struct OpenCode2Adapter {
    instance_id: String,
    services: OpenCode2AdapterServices,
    /// Unset until a session knows the server's version.
    native_goal_support: Arc<Mutex<Option<bool>>>,
    log_info: OpenCodeLogWarning,
}

/// `make`.
pub fn make(instance_id: &str, services: OpenCode2AdapterServices) -> OpenCode2Adapter {
    OpenCode2Adapter {
        instance_id: instance_id.to_owned(),
        services,
        native_goal_support: Arc::default(),
        log_info: Arc::new(|_, _| {}),
    }
}

impl OpenCode2Adapter {
    /// Where the sessions' `Effect.logInfo` lines go; without it they are dropped.
    #[must_use]
    pub fn with_log_info(self, log_info: OpenCodeLogWarning) -> Self {
        Self { log_info, ..self }
    }

    /// `openSession`. The session borrows the instance's server for as long as it is open, so a
    /// spawned server is not idle-stopped under a long tool call.
    pub async fn open_open_code2_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Result<OpenCode2SessionRuntime, OpenCode2Failure> {
        let services = &self.services;
        let borrowed = borrow(Arc::clone(&services.server)).await?;
        let connection = borrowed.connection.clone();
        let session = OpenCode2Session::new(OpenCode2SessionContext {
            instance_id: self.instance_id.clone(),
            input,
            connection: connection.clone(),
            host: services.host.clone(),
            mcp_sessions: services.mcp_sessions.clone(),
            continuation_requests: services.continuation_requests.clone(),
            id_allocator: Arc::clone(&services.id_allocator),
            log_warning: Arc::clone(&services.log_warning),
            log_info: Arc::clone(&self.log_info),
            stat: Arc::clone(&services.stat),
            timeouts: services.timeouts,
        });
        *lock(&self.native_goal_support) = Some(supports_native_goals(&connection));
        let link = Arc::new(ServerLink {
            server: Arc::clone(&services.server),
            native_goal_support: Arc::clone(&self.native_goal_support),
            borrowed: Mutex::new(Some(borrowed)),
        });
        // From here on, dropping the runtime closes what was opened.
        let runtime = OpenCode2SessionRuntime {
            opened: Arc::new(OpenedSession {
                session: Arc::clone(&session),
                link: Arc::clone(&link),
                external: connection.external,
                attribution: Mutex::new(None),
                closing: tokio::sync::OnceCell::new(),
            }),
            provider_session: LiveValue::new(),
        };
        if let Some(gateway) = &services.gateway {
            let attribution = session.attribute_sessions(gateway).await;
            *lock(&runtime.opened.attribution) = Some(attribution);
        }
        // Subscribed before any session or prompt call, so no event of theirs is missed.
        let events = connection.api.events().await?;
        session.spawn(Arc::clone(&session).follow(link, events));
        session.spawn(Arc::clone(&session).poll_shells());
        let cwd = session.directory_of(session.input.runtime_policy.cwd.as_deref());
        session.read_models(&cwd).await;
        Ok(runtime)
    }
}

impl ProviderAdapterV2 for OpenCode2Adapter {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn driver(&self) -> &str {
        OPENCODE_PROVIDER
    }

    fn get_capabilities(&self) -> Operation<OrchestrationV2ProviderCapabilities> {
        let mut capabilities = OPEN_CODE2_PROVIDER_CAPABILITIES.clone();
        if let Some(supported) = *lock(&self.native_goal_support) {
            capabilities["turns"]["supportsNativeGoals"] = json!(supported);
        }
        Box::pin(std::future::ready(Ok(capabilities)))
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> Operation<ProviderSelectionTransitionPlan> {
        let plan = serde_json::to_value(turn_scoped_selection_transition());
        let plan = plan.map_err(|error| protocol_error(OPENCODE_PROVIDER, error.to_string(), None));
        Box::pin(std::future::ready(plan))
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Operation<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        let adapter = self.clone();
        Box::pin(async move {
            let provider_session_id = input.provider_session_id.clone();
            match adapter.open_open_code2_session(input).await {
                Ok(runtime) => {
                    let runtime: Arc<dyn ProviderAdapterV2SessionRuntime> = Arc::new(runtime);
                    Ok(runtime)
                }
                Err(failure) => Err(ProviderAdapterV2Error::OpenSession {
                    driver: OPENCODE_PROVIDER.to_owned(),
                    provider_session_id,
                    requires_sign_in: None,
                    cause: Some(Box::new(failure.to_cause())),
                }),
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::OnceLock;

    use pretty_assertions::assert_eq;

    use super::super::replay_support::{Options, Run, opening};
    use super::*;

    // Own test: finalizers run last to first, so the connection goes before the attribution.
    #[tokio::test]
    async fn gives_the_connection_back_before_it_ends_the_attribution() {
        let opened: Arc<OnceLock<Arc<OpenedSession>>> = Arc::default();
        let lent: Arc<Mutex<Vec<bool>>> = Arc::default();
        let (closing, seen) = (Arc::clone(&opened), Arc::clone(&lent));
        let gateway = InferenceGatewayAccess {
            resolve: Arc::new(|_, _| unreachable!()),
            managed_server: Arc::new(|_, _| unreachable!()),
            background_credential: Arc::new(|_, _| unreachable!()),
            instance_credential: Arc::new(|_, _| unreachable!()),
            attribute_sessions: Arc::new(move |_, _| {
                let (closing, seen) = (Arc::clone(&closing), Arc::clone(&seen));
                let lease = CredentialLease::new(move || {
                    let opened = closing.get().unwrap();
                    let is_lent = lock(&opened.link.borrowed).is_some();
                    lock(&seen).push(is_lent);
                    Box::pin(std::future::ready(()))
                });
                Box::pin(std::future::ready(lease))
            }),
        };
        let options = Options {
            gateway: Some(gateway),
            ..Options::default()
        };
        let run = Run::open(opening(), options).await;
        assert!(opened.set(Arc::clone(&run.runtime.opened)).is_ok());
        assert!(lock(&run.runtime.opened.link.borrowed).is_some());
        run.finish().await;
        assert_eq!(*lock(&lent), [false]);
    }
}
