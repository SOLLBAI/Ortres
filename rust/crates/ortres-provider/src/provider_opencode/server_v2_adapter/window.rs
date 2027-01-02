//! Port of `adapter.ts` lines 2550–3096 (part 7, #2632): the requests OpenCode asks, and the events
//! of a running turn.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize as _;
use serde_json::{Value, json};

use super::claude_usage_limit::{
    claude_usage_limit, deliver, is_usage_limit, usage_limit_reset_at,
};
use super::replaying::{ToolResult, ordinal_of};
use super::wake::{
    FORM_GONE, PERMISSION_GONE, form_questions, native_ref, session_grant_label, string_field,
    subagent_output, text_of,
};
use super::{
    ActiveTurn, BlockKind, BlockRef, CallStatus, Compaction, OPENCODE_PROVIDER, OpenCode2Failure,
    OpenCode2Session, PendingNative, PendingRequest, ShellEnd, ShellLaunch, SubagentCall,
    SubagentCallFields, ThreadState, Tokens, Tool, TrackedShell, TrackedShellFields, TurnTerminal,
    WorkStatus, now_iso, text_at, within,
};
use crate::adapter_event::{OrchestrationV2ProviderFailureClass, ThreadDisposition};
use crate::provider_core::server_id_allocator::{allocate, derive};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_opencode::server_adapter::abort_descendants::spread;
use crate::provider_opencode::server_open_code_runtime_permissions::open_code_permission_request_kind;
use crate::provider_opencode::server_provider_error_message::readable_provider_error_message;
use crate::provider_opencode::server_v2_open_code2_client::{
    OpenCode2StreamEvent, OpenCodeClientError, is_execution_end,
};

/// A request OpenCode asked: a `Permission.Request` or a `Form.Info`.
pub enum Asked {
    Permission(Value),
    Form(Value),
}

impl Asked {
    fn session_id(&self) -> String {
        let (Self::Permission(request) | Self::Form(request)) = self;
        text_at(request, "sessionID")
    }

    fn native(&self) -> NativeRequest {
        match self {
            Self::Permission(request) => NativeRequest::Permission(text_at(request, "id")),
            Self::Form(form) => NativeRequest::Form(text_at(form, "id")),
        }
    }
}

/// The ID of a native request.
pub enum NativeRequest {
    Permission(String),
    Form(String),
}

/// What a request shows.
enum RequestBody {
    Approval {
        kind: &'static str,
        prompt: String,
        options: Value,
    },
    UserInput {
        questions: Vec<Value>,
    },
}

/// The end of a turn that failed with this message.
pub(super) fn failed(message: &str, class: OrchestrationV2ProviderFailureClass) -> TurnTerminal {
    TurnTerminal::Failed(make_provider_failure(&ProviderFailureInput {
        message: Some(message),
        class: Some(class),
        ..ProviderFailureInput::default()
    }))
}

/// `Effect.catchTags`, for errors that mean there is nothing left to do.
pub(super) fn unless_gone(
    result: Result<(), OpenCodeClientError>,
    gone: &[&str],
) -> Result<(), OpenCodeClientError> {
    match result {
        Err(OpenCodeClientError::Declared { tag, .. }) if gone.contains(&tag) => Ok(()),
        result => result,
    }
}

/// `sessionOfEvent`.
pub fn session_of_event(event: &OpenCode2StreamEvent) -> Option<&str> {
    match event {
        OpenCode2StreamEvent::Terminal(end) => Some(&end.session_id),
        OpenCode2StreamEvent::Start(start) => Some(&start.session_id),
        OpenCode2StreamEvent::Protocol(event) if event["type"] == "form.created" => {
            event["data"]["form"]["sessionID"].as_str()
        }
        OpenCode2StreamEvent::Protocol(event) => event["data"]["sessionID"].as_str(),
    }
}

/// `executionEnd`, or the marker of one this version cannot read.
pub fn ends_execution(event: &OpenCode2StreamEvent) -> bool {
    match event {
        OpenCode2StreamEvent::Terminal(_) => true,
        OpenCode2StreamEvent::Start(_) => false,
        OpenCode2StreamEvent::Protocol(event) => {
            event["type"].as_str().is_some_and(is_execution_end)
        }
    }
}

/// Whether an execution started, readable or not.
pub fn starts_execution(event: &OpenCode2StreamEvent) -> bool {
    match event {
        OpenCode2StreamEvent::Terminal(_) => false,
        OpenCode2StreamEvent::Start(_) => true,
        OpenCode2StreamEvent::Protocol(event) => event["type"] == "session.execution.started",
    }
}

/// How a shell with this native status and exit code ended.
pub(super) fn shell_ended(status: Option<&str>, exit: Option<i64>) -> WorkStatus {
    if status == Some("killed") {
        WorkStatus::Interrupted
    } else if exit == Some(0) {
        WorkStatus::Completed
    } else {
        WorkStatus::Failed
    }
}

pub(super) fn exit_of(info: &Value) -> Option<i64> {
    info["exit"].as_f64().map(|exit| exit as i64)
}

/// The files among a tool result's content.
pub(super) fn files_of(content: &Value) -> Vec<Value> {
    let parts = content.as_array().into_iter().flatten();
    parts
        .filter(|part| part["type"] == "file")
        .cloned()
        .collect()
}

fn texts_of(value: &Value) -> Vec<String> {
    let texts = value.as_array().into_iter().flatten();
    texts.filter_map(Value::as_str).map(str::to_owned).collect()
}

impl OpenCode2Session {
    /// `client.session.interrupt`, within a limit.
    pub(super) async fn interrupt_session(
        &self,
        session_id: &str,
        limit: Duration,
    ) -> Result<(), OpenCode2Failure> {
        let client = self.client();
        let input = json!({ "sessionID": session_id });
        within(limit, client.session_interrupt(&input))
            .await
            .map(drop)
    }

    /// `abandonRequest`: OpenCode waits forever on unanswered requests; stop that run and keep its
    /// end from settling the next.
    pub async fn abandon_request(self: &Arc<Self>, state: &Arc<ThreadState>, reason: &str) {
        self.log_warning(
            "Could not answer an OpenCode request; ending its turn.",
            json!({ "reason": reason }),
        );
        if state.active().is_none() {
            return;
        }
        self.mark_unsettled(state);
        let terminal = failed(
            "OpenCode is waiting on a request Ortres couldn't answer.",
            OrchestrationV2ProviderFailureClass::ProviderError,
        );
        self.finish_turn(state, &terminal, ThreadDisposition::Reusable);
        let limit = Duration::from_secs(2);
        let stopped = self.interrupt_session(&state.session_id, limit).await;
        self.log_ignored("Could not stop an OpenCode session.", stopped);
    }

    /// `stopStaleRequest`.
    pub async fn stop_stale_request(&self, session_id: &str, native: &NativeRequest) {
        let client = self.client();
        let answer = async {
            match native {
                NativeRequest::Permission(id) => {
                    let input = json!({
                        "sessionID": session_id,
                        "requestID": id,
                        "decision": "reject",
                    });
                    unless_gone(client.permission_reply(&input).await, &PERMISSION_GONE)
                }
                NativeRequest::Form(id) => {
                    unless_gone(client.form_cancel(session_id, id, None).await, &FORM_GONE)
                }
            }
        };
        let stopped = within(self.timeouts.request_reply, answer).await;
        self.log_ignored("Could not stop an OpenCode request.", stopped);
    }

    /// `stopLeftoverRequests`: T3 expired pre-load requests and no longer shows them; stop them so
    /// OpenCode cannot wait forever.
    pub async fn stop_leftover_requests(&self, state: &Arc<ThreadState>) {
        let session_id = &state.session_id;
        let listed = within(self.timeouts.active_check, self.list_requests(session_id)).await;
        let Ok((permissions, forms)) = listed else {
            let message = "Could not list an OpenCode session's open requests.";
            self.log_warning(message, json!({}));
            return;
        };
        if permissions.is_empty() && forms.is_empty() {
            return;
        }
        self.mark_unsettled(state);
        let permissions = permissions.into_iter().map(Asked::Permission);
        for asked in permissions.chain(forms.into_iter().map(Asked::Form)) {
            self.stop_stale_request(session_id, &asked.native()).await;
        }
    }

    /// The open permission requests and forms of a session.
    pub(super) async fn list_requests(
        &self,
        session_id: &str,
    ) -> Result<(Vec<Value>, Vec<Value>), OpenCodeClientError> {
        let client = self.client();
        let permissions = client.permission_list(session_id).await?;
        Ok((permissions, client.form_list(session_id).await?))
    }

    fn show_request(&self, session_id: &str, native: PendingNative, body: RequestBody) {
        let Some(target) = self.request_turn(session_id) else {
            return;
        };
        let (state, turn) = (target.state, target.turn);
        let shown = self.pending();
        if shown.iter().any(|entry| entry.native.id() == native.id()) {
            return;
        }
        let now = now_iso();
        let driver = OPENCODE_PROVIDER;
        let provider_turn_id = turn.provider_turn_id();
        let provider_thread_id = state.provider_thread_id();
        let request_id =
            allocate::runtime_request(driver, Some(&provider_turn_id), Some(native.id()));
        let node_id = derive::approval_node(&request_id);
        let (item_type, request_kind) = match &body {
            RequestBody::Approval { kind, .. } => ("approval_request", *kind),
            RequestBody::UserInput { .. } => ("user_input_request", "user_input"),
        };
        let request = json!({
            "id": request_id,
            "nodeId": node_id,
            "providerTurnId": provider_turn_id,
            "nativeRequestRef": native_ref(native.id()),
            "kind": request_kind,
            "status": "pending",
            "responseCapability": {
                "type": "live",
                "providerSessionId": self.input.provider_session_id,
            },
            "createdAt": now,
            "resolvedAt": null,
        });
        let node = json!({
            "id": node_id,
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "parentNodeId": turn.input.root_node_id,
            "rootNodeId": turn.input.root_node_id,
            "kind": item_type,
            "status": "waiting",
            "countsForRun": false,
            "providerThreadId": provider_thread_id,
            "providerTurnId": provider_turn_id,
            "nativeItemRef": native_ref(native.id()),
            "runtimeRequestId": request_id,
            "checkpointScopeId": null,
            "startedAt": now,
            "completedAt": null,
        });
        let base = json!({
            "id": derive::approval_turn_item(&request_id),
            "threadId": turn.input.thread_id,
            "runId": turn.input.run_id,
            "nodeId": node_id,
            "providerThreadId": provider_thread_id,
            "providerTurnId": provider_turn_id,
            "nativeItemRef": native_ref(native.id()),
            "parentItemId": null,
            "ordinal": ordinal_of(&turn, native.id()),
            "status": "waiting",
            "startedAt": now,
            "completedAt": null,
            "updatedAt": now,
            "type": item_type,
            "requestId": request_id,
        });
        let permission = match &native {
            PendingNative::Permission { action, .. } => Some(action.clone()),
            PendingNative::Form { .. } => None,
        };
        let members = match body {
            RequestBody::Approval {
                kind,
                prompt,
                options,
            } => json!({
                "title": permission,
                "requestKind": kind,
                "prompt": prompt,
                "options": options,
            }),
            RequestBody::UserInput { questions } => json!({
                "title": "User input",
                "questions": questions,
            }),
        };
        let item = spread(&base, members);
        let entry = Arc::new(PendingRequest {
            request: request.clone(),
            item: item.clone(),
            node: node.clone(),
            state,
            turn: Arc::clone(&turn),
            session_id: session_id.to_owned(),
            answering: AtomicBool::new(false),
            native,
        });
        self.state().pending.insert(request_id, entry);
        self.events.node(node);
        self.events.turn_item(item);
        // A response can commit as soon as the actionable request is published.
        self.events.runtime_request(&turn.input.thread_id, request);
        self.set_session_status("waiting", None);
    }

    fn on_permission_asked(&self, data: &Value) {
        let session_id = text_at(data, "sessionID");
        let turn = self.thread(&session_id).and_then(|state| state.active());
        let tool_name = data["source"]["id"].as_str().and_then(|id| {
            let turn = turn?;
            let fields = turn.fields();
            fields.tools.get(id).map(|tool| tool.name.clone())
        });
        let action = text_at(data, "action");
        let (resources, save) = (texts_of(&data["resources"]), texts_of(&data["save"]));
        let mut options = vec![
            json!({ "decision": "cancel", "label": "Cancel" }),
            json!({ "decision": "decline", "label": "Decline" }),
        ];
        if !save.is_empty() {
            let label = session_grant_label(&action, &save);
            options.push(json!({ "decision": "acceptForSession", "label": label }));
        }
        options.push(json!({ "decision": "accept", "label": "Approve" }));
        let body = RequestBody::Approval {
            kind: open_code_permission_request_kind(&action, tool_name.as_deref()).as_str(),
            prompt: if resources.is_empty() {
                action.clone()
            } else {
                resources.join("\n")
            },
            options: Value::Array(options),
        };
        let native = PendingNative::Permission {
            id: text_at(data, "id"),
            action,
            resources,
            save,
        };
        self.show_request(&session_id, native, body);
    }

    async fn on_form_created(self: &Arc<Self>, form: Value) {
        let session_id = text_at(&form, "sessionID");
        let Some(target) = self.request_turn(&session_id) else {
            return;
        };
        let id = text_at(&form, "id");
        let unsupported = match form_questions(&form) {
            Ok(questions) => {
                let native = PendingNative::Form { id, form };
                let body = RequestBody::UserInput { questions };
                self.show_request(&session_id, native, body);
                return;
            }
            Err(unsupported) => unsupported,
        };
        // Cancel reports user Stop; record failure here and skip that execution end.
        self.log_warning(
            "Declined an OpenCode form Ortres cannot show.",
            json!({ "reason": unsupported }),
        );
        let client = self.client();
        let cancel = || client.form_cancel(&session_id, &id, None);
        let cancelled = deliver(self.timeouts.request_reply, cancel).await;
        // Cancel stops the asking child's session, not its parent; child sessions have no Stop end
        // to skip.
        let asker = self.thread(&session_id).unwrap_or(target.state);
        if !cancelled {
            self.abandon_request(&asker, "form cancel failed").await;
            return;
        }
        if asker.parent().is_none() {
            self.mark_unsettled(&asker);
        }
        let message = format!(
            "OpenCode asked for {unsupported}, which Ortres can't show. The question was declined."
        );
        let class = OrchestrationV2ProviderFailureClass::ProviderError;
        self.finish_turn(
            &asker,
            &failed(&message, class),
            ThreadDisposition::Reusable,
        );
    }

    /// `onAsked`.
    pub async fn on_asked(self: &Arc<Self>, asked: Asked) {
        let asking = asked.session_id();
        let stray = self.state().strays.contains_key(&asking);
        if stray {
            self.stop_stale_request(&asking, &asked.native()).await;
            return;
        }
        let Some(state) = self.owner_of(&asking) else {
            return;
        };
        let awaits_start = |turn: &ActiveTurn| turn.fields().awaiting_start;
        let target = self.request_turn(&asking);
        if target.is_some_and(|target| !awaits_start(&target.turn)) {
            match asked {
                Asked::Permission(request) => self.on_permission_asked(&request),
                Asked::Form(form) => self.on_form_created(form).await,
            }
            return;
        }
        let (unsettled, active) = {
            let fields = state.fields();
            (fields.unsettled, fields.active.clone())
        };
        if unsettled || active.is_some_and(|turn| awaits_start(&turn)) {
            self.stop_stale_request(&asking, &asked.native()).await;
        }
    }

    fn start_call(&self, state: &Arc<ThreadState>, turn: &Arc<ActiveTurn>, tool_id: &str) {
        let native_id = format!("{}{tool_id}", turn.scope);
        let call = Arc::new(SubagentCall {
            ordinal: ordinal_of(turn, &native_id),
            native_id: native_id.clone(),
            state: Arc::clone(state),
            turn: Arc::clone(turn),
            started_at: now_iso(),
            fields: Mutex::new(SubagentCallFields {
                prompt: String::new(),
                title: None,
                agent: None,
                model: None,
                background: false,
                run: None,
                answer: None,
                child: None,
                status: CallStatus::Running,
                result: None,
                completed_at: None,
            }),
        });
        turn.fields().used_subagents = true;
        state.fields().calls.insert(native_id, Arc::clone(&call));
        self.emit_subagent(&call);
    }

    /// `onTurnEvent`, for a protocol event.
    pub async fn on_turn_event(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        event: &Value,
    ) {
        let event_type = event["type"].as_str().unwrap_or_default();
        let data = &event["data"];
        // OpenCode sends nothing when a retry goes through; the provider's first output marks it.
        let is_output = [
            "session.text.started",
            "session.reasoning.started",
            "session.tool.input.started",
        ]
        .contains(&event_type);
        if is_output && turn.fields().retry.is_some() {
            self.emit_retry(state, turn, WorkStatus::Completed, None);
            turn.fields().retry = None;
        }
        match event_type {
            "session.text.started" | "session.text.delta" | "session.text.ended" => {
                self.on_block(state, turn, data, BlockKind::Text);
            }
            "session.reasoning.started" | "session.reasoning.delta" | "session.reasoning.ended" => {
                self.on_block(state, turn, data, BlockKind::Reasoning);
            }
            "session.tool.input.started" => self.on_tool_started(state, turn, data),
            "session.tool.called" => self.on_tool_called(state, turn, data),
            "session.tool.progress" => {
                let call = call_of(state, turn, data);
                let child_id = string_field(data.get("metadata"), "sessionID");
                if let (Some(call), Some(child_id)) = (call, child_id) {
                    self.attach_child(&call, child_id).await;
                }
            }
            "session.tool.success" => self.on_tool_success(state, turn, data).await,
            "session.tool.failed" => self.on_tool_failed(state, turn, data),
            "session.compaction.started" => {
                let provider_turn_id = turn.provider_turn_id();
                {
                    let mut fields = turn.fields();
                    let native_id = format!("{provider_turn_id}:compaction:{}", fields.compactions);
                    fields.compactions += 1;
                    fields.compaction = Some(Compaction {
                        native_id,
                        started_at: now_iso(),
                    });
                }
                self.emit_compaction(state, turn, WorkStatus::Running, None);
            }
            "session.compaction.ended" => {
                let summary = data["text"].as_str();
                self.emit_compaction(state, turn, WorkStatus::Completed, summary);
            }
            "session.compaction.failed" => {
                self.emit_compaction(state, turn, WorkStatus::Failed, None);
            }
            "session.step.started" => {
                let model = &data["model"];
                let model = format!("{}/{}", text_at(model, "providerID"), text_at(model, "id"));
                let mut fields = turn.fields();
                fields.started_steps += 1;
                if !fields.models.contains(&model) {
                    fields.models.push(model);
                }
            }
            "session.step.ended" | "session.step.failed" => count_tokens(turn, data),
            "session.retry.scheduled" => {
                let at = data["at"].as_f64().unwrap_or_default();
                let created = event["created"].as_f64().unwrap_or_default();
                self.update_retry(state, turn, data, at - created);
            }
            "session.execution.started" => turn.fields().held_end = None,
            "session.execution.succeeded" => {
                let end = success_of(turn);
                self.end_execution(state, turn, end);
            }
            "session.execution.interrupted" => {
                self.end_execution(state, turn, TurnTerminal::Interrupted);
            }
            "session.execution.failed" => {
                self.end_execution(state, turn, native_failure(&data["error"]));
            }
            _ => {}
        }
    }

    /// A text or reasoning block; an ended one carries its whole text.
    fn on_block(&self, state: &ThreadState, turn: &ActiveTurn, data: &Value, kind: BlockKind) {
        let block = BlockRef {
            assistant_message_id: text_at(data, "assistantMessageID"),
            ordinal: data["ordinal"].as_i64().unwrap_or_default(),
        };
        let update = |mut text: String| {
            if let Some(delta) = data["delta"].as_str() {
                text.push_str(delta);
                return text;
            }
            data["text"].as_str().map_or(text, str::to_owned)
        };
        let completed = data.get("text").is_some();
        self.emit_text(state, turn, &block, kind, update, completed, None);
    }

    pub(super) fn on_tool_started(
        &self,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        data: &Value,
    ) {
        let (id, name) = (text_at(data, "id"), text_at(data, "name"));
        turn.fields().closing_text = None;
        match name.as_str() {
            "question" => {}
            "subagent" => self.start_call(state, turn, &id),
            _ => {
                {
                    let input = json!({});
                    let mut fields = turn.fields();
                    fields.tools.insert(id.as_str(), Tool { name, input });
                    fields.started_at.insert(id.clone(), now_iso());
                }
                self.emit_tool(state, turn, &id, WorkStatus::Running, None);
            }
        }
    }

    pub(super) fn on_tool_called(
        &self,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        data: &Value,
    ) {
        let id = text_at(data, "id");
        if let Some(call) = call_of(state, turn, data) {
            let input = data.get("input");
            let field = |key: &str| string_field(input, key).map(str::to_owned);
            {
                let mut fields = call.fields();
                if let Some(prompt) = field("prompt") {
                    fields.prompt = prompt;
                }
                fields.title = field("description").or_else(|| fields.title.take());
                fields.agent = field("agent");
                fields.model = field("model").or_else(|| fields.model.take());
                fields.background = input.is_some_and(|input| input["background"] == true);
            }
            self.emit_subagent(&call);
            return;
        }
        if let Some(tool) = turn.fields().tools.get_mut(&id) {
            tool.input = data["input"].clone();
        }
        self.emit_tool(state, turn, &id, WorkStatus::Running, None);
    }

    pub(super) async fn on_tool_success(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        data: &Value,
    ) {
        let id = text_at(data, "id");
        let metadata = data.get("metadata");
        if let Some(call) = call_of(state, turn, data) {
            if let Some(child_id) = string_field(metadata, "sessionID") {
                self.attach_child(&call, child_id).await;
            }
            // Background and joined-background calls return at launch; reports settle them.
            if metadata.is_some_and(|metadata| metadata["status"] == "running") {
                let launched = !std::mem::replace(&mut call.fields().background, true);
                if launched {
                    self.emit_subagent(&call);
                }
                return;
            }
            let output = text_of(&data["content"]);
            self.settle_call(&call, CallStatus::Completed, Some(subagent_output(&output)));
            return;
        }
        let shell_id = string_field(metadata, "shellID");
        let tool = turn.fields().tools.get(&id).cloned();
        if let (Some(shell_id), Some(metadata), Some(tool)) = (shell_id, metadata, tool)
            && tool.name == "shell"
            && metadata.get("exit").is_none()
            && metadata.get("signal").is_none()
            && metadata["timeout"] != true
        {
            let launch = ShellLaunch {
                turn: Arc::clone(turn),
                tool_id: id,
                tool,
            };
            self.launch_shell(state, launch, shell_id).await;
            return;
        }
        if let Some(shell_id) = shell_id {
            self.state().shell_info.remove(shell_id);
        }
        self.complete_tool(state, turn, &id, &data["content"], metadata);
    }

    /// Shows a finished tool; one that draws an image stays until its image arrives.
    pub(super) fn complete_tool(
        &self,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        id: &str,
        content: &Value,
        metadata: Option<&Value>,
    ) {
        let result = ToolResult {
            output: Some(text_of(content)),
            native_task_id: None,
            metadata: metadata.cloned(),
            files: files_of(content),
        };
        self.emit_tool(state, turn, id, WorkStatus::Completed, Some(&result));
        let draws_image = {
            let fields = state.fields();
            let mut jobs = fields.image_jobs.values();
            jobs.any(|job| Arc::ptr_eq(&job.turn, turn) && job.tool_id == id)
        };
        if !draws_image {
            turn.fields().tools.remove(id);
        }
    }

    /// Tracks the background shell a tool call left running.
    async fn launch_shell(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        launch: ShellLaunch,
        shell_id: &str,
    ) {
        let (known, replaying) = {
            let state = self.state();
            let known = state.shell_info.get(shell_id).cloned();
            (known, state.replaying.clone())
        };
        let (awaited, ended) = replaying.map_or((false, None), |wake| {
            let fields = wake.fields();
            let ended = fields.ended.get(shell_id).copied();
            (fields.awaited.contains(shell_id), ended)
        });
        let known_status = known.as_ref().and_then(|known| known["status"].as_str());
        let running = ended.is_none() && known_status.is_none_or(|status| status == "running");
        let command = string_field(Some(&launch.tool.input), "command").unwrap_or("Shell command");
        let shell = Arc::new(TrackedShell {
            state: Arc::clone(state),
            command: command.to_owned(),
            launch: Some(launch),
            recovered_run_id: None,
            fields: Mutex::new(TrackedShellFields {
                running,
                awaited,
                ..TrackedShellFields::default()
            }),
        });
        self.state().shells.insert(shell_id, shell);
        let read = self.read_shell_output(shell_id, !running).await;
        self.log_ignored("Could not read an OpenCode shell's output.", read);
        let known_exit = known.as_ref().and_then(exit_of);
        let status = match ended {
            _ if running => WorkStatus::Running,
            Some(ShellEnd { status, .. }) => status,
            None => shell_ended(known_status, known_exit),
        };
        let exit = ended.and_then(|ended| ended.exit).or(known_exit);
        self.emit_shell(shell_id, status, exit);
        if ended.is_some() {
            let forgotten = self.state().shells.remove(shell_id);
            drop(forgotten);
        }
        self.sync_roster_ancestors(state);
    }

    pub(super) fn on_tool_failed(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        data: &Value,
    ) {
        let aborted = data["error"]["type"] == "aborted";
        let message = text_at(&data["error"], "message");
        if let Some(call) = call_of(state, turn, data) {
            let status = if aborted {
                CallStatus::Interrupted
            } else {
                CallStatus::Failed
            };
            self.settle_call(&call, status, Some(&message));
            return;
        }
        let status = if aborted {
            WorkStatus::Interrupted
        } else {
            WorkStatus::Failed
        };
        let id = text_at(data, "id");
        self.fail_tool(state, turn, &id, status, message, data.get("metadata"));
    }

    pub(super) fn fail_tool(
        &self,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        id: &str,
        status: WorkStatus,
        message: String,
        metadata: Option<&Value>,
    ) {
        let result = ToolResult {
            output: Some(message),
            metadata: metadata.cloned(),
            ..ToolResult::default()
        };
        self.emit_tool(state, turn, id, status, Some(&result));
        turn.fields().tools.remove(id);
    }
}

/// `state.calls.get(event.data.id)`.
fn call_of(state: &ThreadState, turn: &ActiveTurn, data: &Value) -> Option<Arc<SubagentCall>> {
    let key = format!("{}{}", turn.scope, data["id"].as_str()?);
    state.fields().calls.get(&key).cloned()
}

/// How a turn whose execution succeeded ends.
pub(super) fn success_of(turn: &ActiveTurn) -> TurnTerminal {
    if turn.fields().interrupted {
        TurnTerminal::Interrupted
    } else {
        TurnTerminal::Completed
    }
}

pub(super) fn native_failure(error: &Value) -> TurnTerminal {
    let message = error["message"].as_str();
    let readable = readable_provider_error_message(
        message,
        error["status"].as_f64(),
        error["response"]["body"].as_str(),
    );
    let class = if is_usage_limit(error) {
        OrchestrationV2ProviderFailureClass::UsageLimit
    } else {
        OrchestrationV2ProviderFailureClass::ProviderError
    };
    let reset_at = claude_usage_limit(message)
        .flatten()
        .or_else(|| usage_limit_reset_at(error["response"]["body"].as_str()));
    TurnTerminal::Failed(make_provider_failure(&ProviderFailureInput {
        message: readable.as_deref(),
        code: error["type"].as_str(),
        class: Some(class),
        reset_at: reset_at.as_deref(),
        ..ProviderFailureInput::default()
    }))
}

fn count_tokens(turn: &ActiveTurn, data: &Value) {
    let Ok(tokens) = Tokens::deserialize(&data["tokens"]) else {
        return;
    };
    let mut fields = turn.fields();
    fields.steps += 1;
    fields.last_step = Some(tokens);
    let usage = &mut fields.usage;
    usage.input += tokens.input + tokens.cache.read + tokens.cache.write;
    usage.cached += tokens.cache.read;
    usage.cache_write += tokens.cache.write;
    usage.output += tokens.output + tokens.reasoning;
    usage.reasoning += tokens.reasoning;
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn names_the_session_of_each_kind_of_event() {
        let of = |event: Value| {
            session_of_event(&OpenCode2StreamEvent::Protocol(event)).map(str::to_owned)
        };
        let form = json!({ "type": "form.created", "data": { "form": { "sessionID": "ses_1" } } });
        assert_eq!(of(form).as_deref(), Some("ses_1"));
        let text = json!({ "type": "session.text.delta", "data": { "sessionID": "ses_2" } });
        assert_eq!(of(text).as_deref(), Some("ses_2"));
        assert_eq!(of(json!({ "type": "shell.exited", "data": {} })), None);
    }

    #[test]
    fn reads_how_a_shell_ended() {
        assert_eq!(
            shell_ended(Some("killed"), Some(0)),
            WorkStatus::Interrupted
        );
        assert_eq!(shell_ended(Some("exited"), Some(0)), WorkStatus::Completed);
        assert_eq!(shell_ended(Some("timeout"), None), WorkStatus::Failed);
    }

    #[test]
    fn a_spent_claude_plan_is_a_usage_limit_with_its_reset() {
        let error = json!({
            "type": "provider.unknown",
            "message": "You've hit your weekly limit · Resets at 2026-08-01T10:00:00.000Z.",
        });
        let end = native_failure(&error);
        let failure = end
            .failure()
            .map(|failure| (failure.class, failure.reset_at.clone()));
        let reset = Some(Some("2026-08-01T10:00:00.000Z".to_owned()));
        assert_eq!(
            failure,
            Some((OrchestrationV2ProviderFailureClass::UsageLimit, reset))
        );
    }
}
