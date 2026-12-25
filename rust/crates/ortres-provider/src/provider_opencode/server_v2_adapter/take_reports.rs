//! Port of `adapter.ts` lines 3097–3633 (part 8, #2633): background reports, wakes, goals that hold
//! a turn, and where each native event goes.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use serde::Deserialize as _;
use serde_json::{Value, json};

use super::claude_usage_limit::{calls_of, is_own_prompt};
use super::replaying::ToolResult;
use super::wake::{report_outcome, string_field, subagent_output};
use super::window::{
    Asked, ends_execution, exit_of, failed, session_of_event, shell_ended, starts_execution,
    success_of,
};
use super::{
    ActiveTurn, CallStatus, DeliveredReport, ExternalPrompt, ImageJob, ImageJobStatus, ModelRef,
    OpenCode2Failure, OpenCode2Session, ShellEnd, SubagentCall, ThreadState, TurnTerminal, Wake,
    WakeFields, WorkStatus, decode_goal, now_iso, text_at, within,
};
use crate::adapter_event::{OrchestrationV2ProviderFailureClass, ThreadDisposition};
use crate::provider_core::server_id_allocator::allocate;
use crate::provider_opencode::server_adapter::abort_descendants::spread;
use crate::provider_opencode::server_v2_open_code2_client::{
    OpenCode2StreamEvent, PROVIDER_SEND_TURN_MAX_IMAGE_BYTES, base64_encode, image_preview_mime,
};
use crate::server_notification::{BackgroundWorkReport, NotificationOutcome};

const SHELL_INFO_LIMIT: usize = 128;

/// The path a completion notice names, `/Saved image: (.+) \([^\n]+\)\./`.
fn saved_image(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        let (_, rest) = line.split_once("Saved image: ")?;
        let mut models = rest.rmatch_indices(" (");
        let (end, _) = models.find(|(at, _)| {
            let model = &rest[at + 2..];
            *at > 0 && model.rfind(").").is_some_and(|end| end > 0)
        })?;
        Some(&rest[..end])
    })
}

fn image_status(outcome: &str) -> Option<ImageJobStatus> {
    match outcome {
        "completed" => Some(ImageJobStatus::Completed),
        "error" => Some(ImageJobStatus::Error),
        "cancelled" => Some(ImageJobStatus::Cancelled),
        _ => None,
    }
}

/// Settles an image's tool when dropped: a known outcome must still settle it if preview I/O is
/// interrupted.
struct SettleImage<'a> {
    session: &'a OpenCode2Session,
    state: &'a Arc<ThreadState>,
    job_id: &'a str,
    job: ImageJob,
    outcome: ImageJobStatus,
    text: &'a str,
    files: Vec<Value>,
}

impl Drop for SettleImage<'_> {
    fn drop(&mut self) {
        let files = std::mem::take(&mut self.files);
        let job = &self.job;
        {
            let mut fields = self.state.fields();
            if let Some(job) = fields.image_jobs.get_mut(self.job_id) {
                job.status = self.outcome;
                job.previewed |= !files.is_empty();
            }
        }
        let status = match self.outcome {
            ImageJobStatus::Completed => WorkStatus::Completed,
            ImageJobStatus::Error => WorkStatus::Failed,
            ImageJobStatus::Running | ImageJobStatus::Cancelled => WorkStatus::Interrupted,
        };
        let result = ToolResult {
            output: Some(self.text.to_owned()),
            files,
            ..ToolResult::default()
        };
        let (turn, tool_id) = (&job.turn, job.tool_id.as_str());
        turn.fields().tools.insert(tool_id, job.tool.clone());
        self.session
            .emit_tool(self.state, turn, tool_id, status, Some(&result));
        turn.fields().tools.remove(tool_id);
        self.session.sync_roster_ancestors(self.state);
    }
}

/// The status a shell's report gives it.
fn reported_shell_status(outcome: NotificationOutcome) -> WorkStatus {
    match outcome {
        NotificationOutcome::Failed => WorkStatus::Failed,
        NotificationOutcome::Cancelled => WorkStatus::Interrupted,
        _ => WorkStatus::Completed,
    }
}

impl OpenCode2Session {
    /// `takeReports`: the reports a run delivers, and whether it was stopped for them.
    async fn take_reports(&self, state: &Arc<ThreadState>) -> (Vec<DeliveredReport>, bool) {
        let (delivered, stopped) = {
            let mut fields = state.fields();
            let delivered: Vec<_> = fields.reports.values().cloned().collect();
            fields.reports.clear();
            let known = &mut fields.stopped_children;
            let stopped =
                !delivered.is_empty() && delivered.iter().all(|it| known.contains(&it.child_id));
            for entry in &delivered {
                known.remove(&entry.child_id);
            }
            (delivered, stopped)
        };
        if stopped {
            self.mark_unsettled(state);
            let limit = self.timeouts.interrupt;
            let interrupted = self.interrupt_session(&state.session_id, limit).await;
            self.log_ignored("Could not stop an OpenCode session.", interrupted);
        }
        (delivered, stopped)
    }

    async fn on_wake(&self, state: &Arc<ThreadState>) {
        let (delivered, stopped) = self.take_reports(state).await;
        if stopped {
            return;
        }
        // History begins at whichever OpenCode queued first: a report or another client's prompt.
        // A prompt leads only this wake, so one dropped undelivered cannot move a later boundary.
        let leading = {
            let mut fields = state.fields();
            let leading = fields
                .external_prompts
                .iter()
                .find(|(_, prompt)| prompt.leads)
                .map(|(inbox_id, _)| inbox_id.to_owned());
            for prompt in fields.external_prompts.values_mut() {
                prompt.leads = false;
            }
            leading
        };
        let texts: Vec<_> = delivered.iter().map(|it| it.text.as_str()).collect();
        let route = state.app_thread_id();
        let wake = Arc::new(Wake {
            message_id: route.map(|route| allocate::message(&route, 0)),
            detail: (!texts.is_empty()).then(|| texts.join("\n\n")),
            after: delivered.last().map(|it| it.inbox_id.clone()),
            first: leading.or_else(|| delivered.first().map(|it| it.inbox_id.clone())),
            reports: delivered.into_iter().map(|it| it.report).collect(),
            fields: Mutex::new(WakeFields {
                running: true,
                ..WakeFields::default()
            }),
        });
        let provider_thread_id = {
            let mut fields = state.fields();
            fields.wakes.push(Arc::clone(&wake));
            fields.provider_thread["id"].clone()
        };
        (self.log_info)(
            "OpenCode started a turn on its own; asking for a continuation.",
            json!({ "providerThreadId": provider_thread_id }),
        );
        self.offer_wake(state, &wake);
    }

    /// `imageReport`, of an image job's notice or of what stands in for one.
    pub(super) async fn image_report(
        &self,
        state: &Arc<ThreadState>,
        text: &str,
        metadata: Option<&Value>,
    ) {
        let Some(job_id) = string_field(metadata, "jobID") else {
            return;
        };
        let outcome = string_field(metadata, "state").and_then(image_status);
        let job = state.fields().image_jobs.get(job_id).cloned();
        let (Some(job), Some(outcome)) = (job, outcome) else {
            return;
        };
        // Native job inventory exposes the stem, while a completion notice names the saved file.
        let preview_path = saved_image(text).filter(|saved| {
            let extension = saved.strip_prefix(job.path.as_str());
            extension.is_some_and(|extension| extension.starts_with('.'))
        });
        let completes = outcome == ImageJobStatus::Completed;
        let adds_preview = job.status == ImageJobStatus::Completed
            && completes
            && !job.previewed
            && preview_path.is_some();
        if job.status != ImageJobStatus::Running && !adds_preview {
            return;
        }
        let mut settle = SettleImage {
            session: self,
            state,
            job_id,
            job,
            outcome,
            text,
            files: Vec::new(),
        };
        if let Some(path) = preview_path.filter(|_| completes) {
            let directory = state.fields().directory.clone();
            let read = self.read_preview(path, &directory);
            if let Ok(Some(file)) = tokio::time::timeout(self.timeouts.inventory, read).await {
                settle.files.push(file);
            }
        }
    }

    /// A saved image as a data URI, if it can be shown.
    async fn read_preview(&self, path: &str, directory: &str) -> Option<Value> {
        let connection = self.connection();
        if connection.external {
            let image = connection.api.read_image(path, directory).await.ok()?;
            return Some(json!({ "uri": image.uri, "mime": image.mime }));
        }
        let extension = Path::new(path).extension()?.to_str()?;
        let mime = image_preview_mime(&format!(".{extension}"))?;
        let limit = PROVIDER_SEND_TURN_MAX_IMAGE_BYTES;
        let size = (self.stat)(path.into()).await.ok()?;
        if size > limit as u64 {
            return None;
        }
        let bytes = tokio::fs::read(path).await.ok()?;
        (bytes.len() <= limit).then(|| {
            let uri = format!("data:{mime};base64,{}", base64_encode(&bytes));
            json!({ "uri": uri, "mime": mime })
        })
    }

    /// `onReport`: a `synthetic` prompt that tells of background work.
    async fn on_report(self: &Arc<Self>, state: &Arc<ThreadState>, inbox_id: &str, data: &Value) {
        let metadata = data.get("metadata");
        match string_field(metadata, "source") {
            Some("shell") => self.on_shell_report(state, inbox_id, data).await,
            Some("experimental_image_generate") => {
                let text = data["text"].as_str().unwrap_or_default();
                self.image_report(state, text, metadata).await;
            }
            Some("subagent") => self.on_subagent_report(state, inbox_id, data),
            _ => {}
        }
    }

    async fn on_shell_report(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        inbox_id: &str,
        data: &Value,
    ) {
        let metadata = data.get("metadata");
        let id = string_field(metadata, "shellID");
        let shell = id.and_then(|id| self.shell(id));
        let owned = shell.as_ref().map(|it| Arc::ptr_eq(&it.state, state));
        if owned == Some(false) {
            return;
        }
        let outcome = report_outcome(string_field(metadata, "state"));
        let label = shell.as_ref().map(|shell| shell.command.as_str());
        let report = DeliveredReport {
            inbox_id: inbox_id.to_owned(),
            child_id: id.unwrap_or(inbox_id).to_owned(),
            text: text_at(data, "text"),
            report: BackgroundWorkReport {
                kind: "command".to_owned(),
                label: label
                    .or_else(|| data["description"].as_str())
                    .map(str::to_owned),
                child_thread_id: None,
                exit_code: None,
                outcome,
            },
        };
        state.fields().reports.insert(inbox_id, report);
        let Some(id) = id else {
            return;
        };
        match shell {
            Some(shell) => {
                let (running, stopping) = {
                    let fields = shell.fields();
                    (fields.running, fields.stopping)
                };
                if stopping {
                    return;
                }
                if running {
                    let read = self.read_shell_output(id, true).await;
                    self.log_ignored("Could not read an OpenCode shell's output.", read);
                    shell.fields().running = false;
                    self.emit_shell(id, reported_shell_status(outcome), None);
                }
            }
            None => self.end_held_launch(state, id, outcome),
        }
        self.forget_ended_shell(id);
    }

    /// The report of a shell whose launch a wake still holds.
    fn end_held_launch(&self, state: &Arc<ThreadState>, id: &str, outcome: NotificationOutcome) {
        let known = self.state().shell_info.get(id).cloned();
        let exit = known.as_ref().and_then(exit_of);
        let native_status = known.as_ref().and_then(|known| known["status"].as_str());
        // A known exit outranks the report, which says "completed" for a timeout.
        let status = match native_status {
            Some(status) if status != "running" => shell_ended(Some(status), exit),
            _ => reported_shell_status(outcome),
        };
        if let Some(wake) = self.held_launch(state, id) {
            let end = ShellEnd { status, exit };
            wake.fields().ended.insert(id.to_owned(), end);
        }
    }

    fn forget_ended_shell(&self, id: &str) {
        let forgotten = {
            let mut state = self.state();
            state.shell_info.remove(id);
            state.shells.remove(id)
        };
        drop(forgotten);
    }

    fn on_subagent_report(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        inbox_id: &str,
        data: &Value,
    ) {
        let metadata = data.get("metadata");
        let Some(child_id) = string_field(metadata, "childID") else {
            return;
        };
        let stray = self.state().strays.remove(child_id);
        drop(stray);
        let mut open = calls_of(state);
        open.retain(|call| {
            let child = call.fields().child.clone();
            child.is_some_and(|child| child.session_id == child_id)
        });
        let text = text_at(data, "text");
        let output = subagent_output(&text);
        let run_of = |call: &SubagentCall| call.fields().run;
        let mut started: Vec<_> = open
            .iter()
            .filter_map(|call| Some((Arc::clone(call), run_of(call)?)))
            .collect();
        started.sort_by_key(|(_, run)| *run);
        // The report names only the child, and reports arrive in order. So it belongs to the
        // oldest open run, unless that run ended with a different text: then its own report is
        // lost.
        let answer_of = |call: &SubagentCall| call.fields().answer.clone();
        let next = started.iter().find(|(call, _)| {
            let answer = answer_of(call);
            answer.is_none_or(|answer| answer == output)
        });
        let written = next.filter(|(call, _)| answer_of(call).as_deref() == Some(output));
        let call = match written {
            Some((call, _)) => Some(call),
            None => open.first(),
        };
        let calls: Vec<_> = match call.and_then(|call| run_of(call)) {
            None => open.iter().take(1).cloned().collect(),
            Some(run) => {
                let same_run = open.iter().filter(|call| run_of(call) == Some(run));
                same_run.cloned().collect()
            }
        };
        let lost: Vec<_> = written.map_or_else(Vec::new, |(_, written)| {
            let earlier = started.iter().filter(|(_, run)| run < written);
            earlier.map(|(call, _)| Arc::clone(call)).collect()
        });
        let outcome = report_outcome(string_field(metadata, "state"));
        let title = call.and_then(|call| call.fields().title.clone());
        let label = title.or_else(|| string_field(metadata, "description").map(str::to_owned));
        let child = call.and_then(|call| call.fields().child.clone());
        let child_thread_id = child.and_then(|child| {
            let fields = child.fields();
            let subagent = fields.subagent.as_ref()?;
            Some(text_at(&subagent.app_thread, "id"))
        });
        let report = DeliveredReport {
            inbox_id: inbox_id.to_owned(),
            child_id: child_id.to_owned(),
            text: text.clone(),
            report: BackgroundWorkReport {
                kind: "subagent".to_owned(),
                label,
                child_thread_id,
                exit_code: None,
                outcome,
            },
        };
        let was_stopped = {
            let mut fields = state.fields();
            fields.reports.insert(inbox_id, report);
            fields.stopped_children.contains(child_id)
        };
        let status = match outcome {
            _ if was_stopped => CallStatus::Interrupted,
            NotificationOutcome::Failed => CallStatus::Failed,
            NotificationOutcome::Cancelled => CallStatus::Cancelled,
            _ => CallStatus::Completed,
        };
        for each in lost {
            let answer = answer_of(&each);
            self.settle_call(&each, CallStatus::Completed, answer.as_deref());
        }
        for each in calls {
            self.settle_call(&each, status, Some(output));
        }
    }

    /// `holderOf`: the wake whose run this session's events belong to, with its thread.
    fn holder_of(&self, session_id: &str) -> Option<(Arc<ThreadState>, Arc<Wake>)> {
        if let Some(own) = self.thread(session_id) {
            let wake = own.fields().wakes.last().cloned()?;
            let running = wake.fields().running;
            return running.then_some((own, wake));
        }
        let holder = {
            let state = self.state();
            let parent = state.announced.get(session_id)?["parentID"].as_str()?;
            state.threads.get(parent).cloned()?
        };
        let wake = {
            let fields = holder.fields();
            if fields.active.is_some() {
                return None;
            }
            fields.wakes.last().cloned()?
        };
        Some((holder, wake))
    }

    /// `endExecution`: undelivered steers start another execution owned by this turn; Stop starts
    /// nothing.
    pub fn end_execution(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        end: TurnTerminal,
    ) {
        let holds = self.goal_holds_turn(state);
        let steered = !turn.fields().steers.is_empty();
        if end == TurnTerminal::Completed && (steered || holds) {
            turn.fields().held_end = Some(end);
            // OpenCode can pause a goal without telling this server, such as another process's
            // restart sweep, so confirm the goal is still active before waiting on it.
            let refreshing = state.fields().goal_refreshing;
            if holds && !refreshing {
                self.refresh_goal(state);
            }
            return;
        }
        self.finish_turn(state, &end, ThreadDisposition::Reusable);
    }

    pub(super) fn end_if_settled(self: &Arc<Self>, state: &Arc<ThreadState>, turn: &ActiveTurn) {
        let held_end = {
            let fields = turn.fields();
            fields.held_end.clone().filter(|_| fields.steers.is_empty())
        };
        if let Some(end) = held_end
            && !self.goal_holds_turn(state)
        {
            self.finish_turn(state, &end, ThreadDisposition::Reusable);
        }
    }

    /// `refreshGoal`: holds a goal turn until OpenCode's goal is read again; a failed read
    /// releases it.
    pub(super) fn refresh_goal(self: &Arc<Self>, state: &Arc<ThreadState>) {
        let revision = {
            let mut fields = state.fields();
            fields.goal_fresh = false;
            fields.goal_refreshing = true;
            fields.goal_revision += 1;
            fields.goal_revision
        };
        let (session, state) = (Arc::clone(self), Arc::clone(state));
        self.spawn(async move {
            let limit = session.timeouts.inventory;
            let read = within(limit, session.read_goal(&state)).await;
            let applied = read.unwrap_or_else(|failure| {
                session.log_failure("Could not refresh OpenCode goal state.", &failure);
                false
            });
            let _permit = session.lock.lock().await;
            let turn = {
                let mut fields = state.fields();
                if fields.goal_revision == revision {
                    fields.goal_refreshing = false;
                } else if !applied {
                    // A newer goal event or a reconnect's read owns settlement now.
                    return;
                }
                fields.active.clone()
            };
            if let Some(turn) = turn {
                session.end_if_settled(&state, &turn);
            }
        });
    }

    /// `handleEvent`; the caller holds the session's lock.
    pub async fn handle_event(self: &Arc<Self>, event: OpenCode2StreamEvent) {
        if let OpenCode2StreamEvent::Protocol(native) = &event {
            match native["type"].as_str().unwrap_or_default() {
                "shell.created" => {
                    self.on_shell_created(&native["data"]["info"]);
                    return;
                }
                event_type @ ("shell.exited" | "shell.deleted") => {
                    let deleted = event_type == "shell.deleted";
                    self.on_shell_ended(&native["data"], deleted).await;
                    return;
                }
                _ => {}
            }
        }
        let session_id = session_of_event(&event).map(str::to_owned);
        let (started, ended) = (starts_execution(&event), ends_execution(&event));
        if let Some(session_id) = &session_id {
            let clearing = self.state().clearing.get(session_id).cloned();
            if let Some(cleared) = clearing {
                if ended {
                    cleared.send_replace(true);
                }
                if ended || started {
                    return;
                }
            }
            self.count_execution(session_id, started, ended);
        }
        if let OpenCode2StreamEvent::Protocol(native) = &event
            && native["type"] == "session.created"
            && let Some(parent_id) = native["data"]["parentID"].as_str()
        {
            self.on_session_created(&native["data"], parent_id);
            return;
        }
        let holder = session_id.as_deref().and_then(|id| self.holder_of(id));
        if let Some((state, wake)) = holder {
            let own = session_id.as_ref() == Some(&state.session_id);
            let mut fields = wake.fields();
            fields.events.push(event);
            if own && ended {
                fields.running = false;
            }
            return;
        }
        self.route(&event, session_id.as_deref(), false).await;
    }

    fn on_shell_created(&self, info: &Value) {
        let session_id = string_field(info.get("metadata"), "sessionID");
        if session_id.is_none_or(|session_id| self.owner_of(session_id).is_none()) {
            return;
        }
        let mut state = self.state();
        state.shell_info.insert(text_at(info, "id"), info.clone());
        if state.shell_info.len() > SHELL_INFO_LIMIT {
            let oldest = state.shell_info.keys().next().map(str::to_owned);
            if let Some(oldest) = oldest {
                state.shell_info.remove(&oldest);
            }
        }
    }

    async fn on_shell_ended(self: &Arc<Self>, data: &Value, deleted: bool) {
        let id = text_at(data, "id");
        let native_status = if deleted {
            Some("killed")
        } else {
            data["status"].as_str()
        };
        {
            let mut state = self.state();
            if let Some(known) = state.shell_info.get_mut(&id) {
                let mut patch = json!({ "status": native_status });
                if let Some(exit) = data.get("exit") {
                    patch["exit"] = exit.clone();
                } else if let Some(known) = known.as_object_mut() {
                    known.shift_remove("exit");
                }
                *known = spread(known, patch);
            }
        }
        let Some(shell) = self.shell(&id) else {
            return;
        };
        let live = {
            let fields = shell.fields();
            fields.running && !fields.stopping
        };
        if !live {
            return;
        }
        if !deleted {
            let read = self.read_shell_output(&id, true).await;
            self.log_ignored("Could not read an OpenCode shell's output.", read);
        }
        shell.fields().running = false;
        let exit = exit_of(data);
        self.emit_shell(&id, shell_ended(native_status, exit), exit);
        self.forget_ended_shell(&id);
        self.sync_roster_ancestors(&shell.state);
    }

    fn count_execution(&self, session_id: &str, started: bool, ended: bool) {
        if started {
            // Executions are serial: a second start proves the unsettled run lost its end.
            if let Some(state) = self.thread(session_id) {
                let mut fields = state.fields();
                fields.starts += 1;
                if fields.unsettled {
                    fields.unsettled = !fields.unsettled_started;
                    fields.unsettled_started = true;
                }
            }
            self.state().busy.insert(session_id.to_owned());
        } else if ended {
            self.state().busy.remove(session_id);
        }
    }

    fn on_session_created(&self, data: &Value, parent_id: &str) {
        let session_id = text_at(data, "sessionID");
        {
            let mut state = self.state();
            if let Some(caller) = state.strays.get(parent_id).cloned() {
                state.strays.insert(session_id, caller);
                return;
            }
        }
        let Some(owner) = self.owner_of(parent_id) else {
            return;
        };
        {
            let mut state = self.state();
            state.child_owners.insert(session_id.clone(), owner);
            state.announced.insert(session_id.clone(), data.clone());
        }
        if let Some((_, wake)) = self.holder_of(parent_id) {
            wake.fields().children.push(session_id);
        }
    }

    /// `route`; `held` events come from a wake that waited for its run.
    pub async fn route(
        self: &Arc<Self>,
        event: &OpenCode2StreamEvent,
        session_id: Option<&str>,
        held: bool,
    ) {
        let state = session_id.and_then(|id| self.thread(id));
        if let Some(state) = &state
            && !held
            && ends_execution(event)
            && std::mem::take(&mut state.fields().unsettled)
        {
            return;
        }
        let native = match event {
            OpenCode2StreamEvent::Protocol(native) => native,
            OpenCode2StreamEvent::Terminal(end) => {
                if let Some(state) = &state {
                    self.on_unreadable_end(state, &end.execution_type);
                }
                return;
            }
            OpenCode2StreamEvent::Start(_) => {
                let Some(state) = state else {
                    return;
                };
                if let Some(turn) = state.active() {
                    let mut fields = turn.fields();
                    fields.awaiting_start = false;
                    fields.held_end = None;
                    return;
                }
                self.on_started(&state).await;
                return;
            }
        };
        let event_type = native["type"].as_str().unwrap_or_default();
        let data = &native["data"];
        match event_type {
            "permission.asked" => {
                self.on_asked(Asked::Permission(data.clone())).await;
                return;
            }
            "form.created" => {
                self.on_asked(Asked::Form(data["form"].clone())).await;
                return;
            }
            "permission.replied" => {
                let answered = data["reply"] != "reject";
                self.on_answered(data["requestID"].as_str(), answered);
                return;
            }
            "form.replied" | "form.cancelled" => {
                self.on_answered(data["id"].as_str(), event_type == "form.replied");
                return;
            }
            _ => {}
        }
        let Some(state) = state else {
            return;
        };
        match event_type {
            "rpc.opencode.goal.changed" => {
                self.on_goal_changed(&state, data.get("goal"));
                return;
            }
            "session.model.selected" | "session.step.started" => {
                self.on_model_reported(&state, event_type, &data["model"]);
            }
            "session.inbox.enqueued" => {
                if self.on_enqueued(&state, data, held).await {
                    return;
                }
            }
            "session.inbox.cancelled" | "session.inbox.delivered" => {
                let delivered = event_type == "session.inbox.delivered";
                self.on_inbox_settled(&state, &text_at(data, "inboxID"), delivered);
                return;
            }
            _ => {}
        }
        let started = event_type == "session.execution.started";
        let Some(turn) = state.active() else {
            if started {
                self.on_started(&state).await;
            }
            return;
        };
        {
            let mut fields = turn.fields();
            if fields.awaiting_start {
                fields.awaiting_start = !started;
                return;
            }
        }
        self.on_turn_event(&state, &turn, native).await;
    }

    fn on_unreadable_end(self: &Arc<Self>, state: &Arc<ThreadState>, execution_type: &str) {
        let Some(turn) = state.active() else {
            return;
        };
        if turn.fields().awaiting_start {
            return;
        }
        let end = match execution_type {
            "session.execution.succeeded" => success_of(&turn),
            "session.execution.interrupted" => TurnTerminal::Interrupted,
            _ => failed(
                "OpenCode ended the turn with an error this version cannot read.",
                OrchestrationV2ProviderFailureClass::ProviderError,
            ),
        };
        self.end_execution(state, &turn, end);
    }

    /// An execution that no T3 turn waits for.
    async fn on_started(self: &Arc<Self>, state: &Arc<ThreadState>) {
        let is_child = state.fields().subagent.is_some();
        if !is_child {
            self.on_wake(state).await;
            return;
        }
        let (_, stopped) = self.take_reports(state).await;
        if stopped {
            if let Some(subagent) = state.fields().subagent.as_mut() {
                subagent.queued = None;
            }
            return;
        }
        self.start_child_turn(state);
    }

    fn on_answered(&self, native_id: Option<&str>, answered: bool) {
        let mut pending = self.pending().into_iter();
        let entry = pending.find(|entry| Some(entry.native.id()) == native_id);
        let Some(entry) = entry.filter(|entry| !entry.answering.load(Ordering::SeqCst)) else {
            return;
        };
        self.settle_request(&entry, if answered { "resolved" } else { "cancelled" });
    }

    fn on_goal_changed(self: &Arc<Self>, state: &Arc<ThreadState>, goal: Option<&Value>) {
        if !self.supports_native_goals() {
            return;
        }
        let goal = goal.map_or(Err(OpenCode2Failure::Schema), decode_goal);
        let Ok(goal) = goal else {
            let message = "Could not decode an OpenCode goal update; refreshing its state.";
            self.log_warning(message, json!({}));
            self.refresh_goal(state);
            return;
        };
        self.update_goal(state, goal.as_ref());
        if let Some(turn) = state.active() {
            self.end_if_settled(state, &turn);
        }
    }

    fn on_model_reported(&self, state: &Arc<ThreadState>, event_type: &str, model: &Value) {
        let Ok(model) = ModelRef::deserialize(model) else {
            return;
        };
        let known = {
            let mut fields = state.fields();
            if event_type == "session.model.selected" {
                fields.model = Some(model.clone());
            }
            fields.provider_thread.clone()
        };
        let reported = self.with_reported_model(known.clone(), Some(&model));
        if reported != known {
            let patch = json!({
                "nativeMetadata": reported["nativeMetadata"],
                "updatedAt": now_iso(),
            });
            self.patch_provider_thread(state, patch);
        }
    }

    /// A prompt OpenCode queued; whether nothing else is to be done with the event.
    async fn on_enqueued(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        data: &Value,
        held: bool,
    ) -> bool {
        let inbox_id = text_at(data, "inboxID");
        let item = &data["item"];
        {
            let mut fields = state.fields();
            if fields.active.is_none()
                && let Some(subagent) = fields.subagent.as_mut()
            {
                subagent.queued.get_or_insert_with(|| inbox_id.clone());
            }
        }
        if item["type"] == "synthetic" {
            self.on_report(state, &inbox_id, &item["payload"]).await;
            return true;
        }
        if item["type"] != "user" {
            return false;
        }
        let mut fields = state.fields();
        // No T3 turn existed while a wake held these, so its user items came from another client.
        if fields.active.is_some() && !(held && fields.subagent.is_none()) {
            return false;
        }
        let text = text_at(&item["payload"], "text");
        if let Some(subagent) = fields.subagent.as_mut() {
            subagent.prompt.get_or_insert(text);
        } else if !is_own_prompt(&inbox_id) {
            // T3's own prompts can be admitted after a failed submit ended their turn.
            let leads = !held && fields.reports.is_empty();
            let prompt = ExternalPrompt { text, leads };
            fields.external_prompts.insert(inbox_id, prompt);
        }
        true
    }

    fn on_inbox_settled(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        inbox_id: &str,
        delivered: bool,
    ) {
        let (report, external, turn) = {
            let mut fields = state.fields();
            let report = fields.reports.remove(inbox_id);
            let external = fields.external_prompts.remove(inbox_id);
            (report, external, fields.active.clone())
        };
        let Some(turn) = turn else {
            return;
        };
        if settle_steer(&turn, inbox_id) {
            if !delivered {
                self.end_if_settled(state, &turn);
            }
            return;
        }
        if !delivered {
            return;
        }
        if let Some(external) = external {
            self.emit_external_prompt(state, &turn, inbox_id, &external.text);
        } else if let Some(report) = report {
            self.emit_delivered_report(state, &turn, inbox_id, &report.report);
        }
    }
}

/// Moves a steer to the settled ones; whether this turn had sent it.
pub(super) fn settle_steer(turn: &ActiveTurn, inbox_id: &str) -> bool {
    let mut fields = turn.fields();
    let sent = fields.steers.iter().position(|steer| steer == inbox_id);
    let Some(index) = sent else {
        return false;
    };
    fields.steers.remove(index);
    fields.settled_inbox.insert(inbox_id.to_owned());
    true
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_the_path_a_completion_notice_names() {
        let notice = "Done.\nSaved image: /tmp/a (1).png (gpt-image).\nMore";
        assert_eq!(saved_image(notice), Some("/tmp/a (1).png"));
        assert_eq!(saved_image("Saved image: /tmp/a.png"), None);
        assert_eq!(saved_image("Saved image: /tmp/a.png ()."), None);
    }
}
