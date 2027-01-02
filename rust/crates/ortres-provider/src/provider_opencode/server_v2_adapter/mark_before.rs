//! Port of `adapter.ts` lines 4517–5367 (part 11, #2636): starting, steering and stopping turns,
//! replaying wakes, and creating and resuming threads.

use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::claude_usage_limit::{
    CLEAR_PROMPT_REJECTIONS, OPENCODE_2_STILL_STOPPING, agent_for, command_of, malformed_model,
    root_of, same_model, skill_mentions, steer_prompt_id, turn_prompt_id,
};
use super::state::next_page;
use super::turn_item::make_turn;
use super::wake::{is_continuation, native_ref, session_id_of, wake_turn_id, weak_ref};
use super::window::{failed, session_of_event, success_of};
use super::{
    ActiveTurn, CallStatus, OPENCODE_PROVIDER, OpenCode2Failure, OpenCode2Session, OrderedMap,
    SubagentCall, ThreadState, TurnOwner, TurnTerminal, Wake, now_iso, text_at, within,
};
use crate::adapter_event::{OrchestrationV2ProviderFailureClass, ThreadDisposition};
use crate::provider_adapter_error::{ProviderAdapterFailureReason, ProviderAdapterV2Error};
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage,
};
use crate::provider_core::server_id_allocator::derive;
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2AwaitBackgroundTasksInput, ProviderAdapterV2ResumeThreadInput,
};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_opencode::server_adapter::abort_descendants::{OnDrop, spread};
use crate::provider_opencode::server_adapter::active_open_code_turn::protocol_error;
use crate::provider_opencode::server_v2_open_code2_client::{
    MessageListInput, MessageOrder, OpenCodeClient, OpenCodeClientError,
};

const SESSION_GONE: &str =
    "The OpenCode session no longer exists. Send the message again to continue in a new session.";

/// `OrchestrationV2GoalCommand`, as far as this adapter tells its commands apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GoalCommand {
    Show,
    /// `pause` or `clear`.
    End,
    /// `resume`, or a new objective.
    Continue,
}

/// `parseGoalCommand`.
fn parse_goal_command(message: &ProviderAdapterV2TurnMessage) -> Option<GoalCommand> {
    if !message.attachments.is_empty() {
        return None;
    }
    let argument = js_trim(&message.text).strip_prefix("/goal")?;
    let trimmed = js_trim(argument);
    if !argument.is_empty() && trimmed.len() == argument.len() {
        return None;
    }
    Some(match trimmed.to_lowercase().as_str() {
        "" | "edit" => GoalCommand::Show,
        "clear" | "pause" => GoalCommand::End,
        _ => GoalCommand::Continue,
    })
}

fn protocol_failure(detail: String) -> OpenCode2Failure {
    protocol_error(OPENCODE_PROVIDER, detail, None).into()
}

fn is_gone(failure: &OpenCode2Failure) -> bool {
    matches!(
        failure,
        OpenCode2Failure::Client(OpenCodeClientError::Declared {
            tag: "SessionNotFoundError",
            ..
        })
    )
}

fn has_failed_clearly(failure: &OpenCode2Failure) -> bool {
    CLEAR_PROMPT_REJECTIONS.contains(&failure.tag().as_str())
}

/// Whether a user prompt, an answer or an end was saved after `before`, newest first.
async fn ran_since(
    client: &OpenCodeClient,
    session_id: &str,
    before: Option<&str>,
) -> Result<bool, OpenCodeClientError> {
    let mut next = Some(MessageListInput {
        session_id: session_id.to_owned(),
        order: Some(MessageOrder::Desc),
        limit: Some(1),
        ..MessageListInput::default()
    });
    while next.is_some() {
        for message in next_page(client, &mut next).await? {
            if before.is_some_and(|before| message["id"] == before) {
                return Ok(false);
            }
            let kind = message["type"].as_str().unwrap_or_default();
            if ["user", "assistant", "idle"].contains(&kind) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// A turn that was started and still has to be prompted.
struct Started {
    state: Arc<ThreadState>,
    turn: Arc<ActiveTurn>,
}

/// Takes a steer back when its caller stops waiting before it was sent.
struct UnsentSteer {
    session: Arc<OpenCode2Session>,
    state: Arc<ThreadState>,
    turn: Arc<ActiveTurn>,
    inbox_id: String,
    prepared: bool,
}

impl Drop for UnsentSteer {
    fn drop(&mut self) {
        if self.prepared {
            return;
        }
        let session = Arc::clone(&self.session);
        let (state, turn) = (Arc::clone(&self.state), Arc::clone(&self.turn));
        let inbox_id = std::mem::take(&mut self.inbox_id);
        self.session.spawn(async move {
            let _permit = session.lock.lock().await;
            forget_steer(&state, &turn, &inbox_id);
            if state.is_active(&turn) {
                session.end_if_settled(&state, &turn);
            }
        });
    }
}

fn forget_steer(state: &ThreadState, turn: &ActiveTurn, inbox_id: &str) {
    turn.fields().steers.retain(|steer| steer != inbox_id);
    let mut fields = state.fields();
    fields.stranded_steers.retain(|steer| steer != inbox_id);
}

impl OpenCode2Session {
    /// `markBefore`.
    fn mark_before(&self, session_id: &str, before: Option<String>) {
        if let Some(turn) = self.thread(session_id).and_then(|state| state.active()) {
            turn.fields().before = Some(before);
        }
    }

    fn stream_error(&self) -> OpenCode2Failure {
        let error = ProviderAdapterV2Error::EventStream {
            driver: OPENCODE_PROVIDER.to_owned(),
            provider_session_id: self.input.provider_session_id.clone(),
            detached_thread_id: None,
            raised_by_t3: None,
            cause: None,
        };
        error.into()
    }

    fn has_stream_failure(&self) -> bool {
        self.state().stream_failure.is_some()
    }

    /// `beginTurn`.
    fn begin_turn(
        &self,
        state: &Arc<ThreadState>,
        input: &ProviderAdapterV2TurnInput,
        awaiting_start: bool,
    ) -> Result<Arc<ActiveTurn>, OpenCode2Failure> {
        let started_at = now_iso();
        let (session_id, attempt_id) = (&state.session_id, &input.attempt_id);
        let native_turn_id = format!("{session_id}:attempt:{attempt_id}");
        let prompt_id = if is_continuation(input) {
            wake_turn_id(session_id, attempt_id)
        } else {
            turn_prompt_id(session_id, attempt_id)
        };
        let provider_turn = json!({
            "id": derive::provider_turn(OPENCODE_PROVIDER, &native_turn_id),
            "providerThreadId": input.provider_thread["id"],
            "nodeId": input.root_node_id,
            "runAttemptId": attempt_id,
            "nativeTurnRef": weak_ref(&prompt_id),
            "ordinal": input.provider_turn_ordinal,
            "status": "running",
            "startedAt": started_at,
            "completedAt": null,
        });
        let owner = TurnOwner {
            app_thread: input.app_thread.clone(),
            thread_id: input.thread_id.clone(),
            run_id: Some(input.run_id.clone()),
            run_ordinal: input.run_ordinal,
            root_node_id: input.root_node_id.clone(),
            model_selection: input.model_selection.clone(),
            cwd: input.runtime_policy.cwd.clone(),
        };
        let scope = format!("{attempt_id}:");
        let turn = make_turn(owner, provider_turn.clone(), &scope, awaiting_start);
        if self.has_stream_failure() {
            return Err(self.stream_error());
        }
        {
            let mut fields = state.fields();
            fields.active = Some(Arc::clone(&turn));
            fields.session_scoped_background = false;
        }
        self.emit_provider_turn(&turn, provider_turn);
        {
            let mut fields = state.fields();
            let thread = &mut fields.provider_thread;
            thread["status"] = json!("active");
            if thread["firstRunOrdinal"].is_null() {
                thread["firstRunOrdinal"] = json!(input.run_ordinal);
            }
            thread["lastRunOrdinal"] = json!(input.run_ordinal);
            thread["updatedAt"] = json!(started_at);
        }
        self.emit_provider_thread(state);
        self.set_session_status("running", None);
        Ok(turn)
    }

    /// `replay`: gives the running turn the events a wake held; the caller holds [`Self::lock`].
    async fn replay(self: &Arc<Self>, wake: &Arc<Wake>) {
        let events = {
            let mut fields = wake.fields();
            fields.dropped = true;
            fields.events.clone()
        };
        self.state().replaying = Some(Arc::clone(wake));
        let _replayed = OnDrop::new(|| self.state().replaying = None);
        for event in &events {
            self.route(event, session_of_event(event), true).await;
        }
    }

    /// `discardWakes`: their children become strays of `caller`, and so do the children of those.
    pub(super) fn discard_wakes(&self, caller: &Arc<ThreadState>, wakes: &[Arc<Wake>]) {
        let mut children: Vec<String> = Vec::new();
        for wake in wakes {
            let mut fields = wake.fields();
            fields.dropped = true;
            children.extend(fields.children.iter().cloned());
        }
        let mut retired: Vec<String> = Vec::new();
        for child_id in children {
            if self.retire(caller, &child_id) {
                retired.push(child_id);
            }
        }
        while let Some(child_id) = self.announced_below(&retired) {
            self.retire(caller, &child_id);
            retired.push(child_id);
        }
    }

    /// Whether the child was still announced.
    fn retire(&self, caller: &Arc<ThreadState>, child_id: &str) -> bool {
        let (parent, owner) = {
            let mut state = self.state();
            let Some(info) = state.announced.remove(child_id) else {
                return false;
            };
            let owner = state.child_owners.remove(child_id);
            state.strays.insert(child_id, Arc::clone(caller));
            let parent_id = info["parentID"].as_str().unwrap_or_default();
            (state.threads.get(parent_id).cloned(), owner)
        };
        drop(owner);
        if let Some(parent) = parent {
            let mut fields = parent.fields();
            fields.stopped_children.insert(child_id.to_owned());
        }
        true
    }

    /// The first announced session that one of `parents` started.
    fn announced_below(&self, parents: &[String]) -> Option<String> {
        let state = self.state();
        let mut announced = state.announced.iter();
        let below = announced.find(|(_, info)| {
            let parent_id = info["parentID"].as_str();
            parent_id.is_some_and(|parent_id| parents.iter().any(|it| it == parent_id))
        });
        below.map(|(session_id, _)| session_id.to_owned())
    }

    /// Stops a session that may already be gone.
    async fn stop_session(&self, session_id: &str) -> Result<(), OpenCode2Failure> {
        let limit = self.timeouts.interrupt;
        match self.interrupt_session(session_id, limit).await {
            Err(failure) if is_gone(&failure) => Ok(()),
            result => result,
        }
    }

    /// `stopStrays`: one after the other and outside the lock, because an unresponsive child must
    /// not block all events.
    pub(super) async fn stop_strays(&self, thread: &Arc<ThreadState>) {
        let strays: Vec<(String, Arc<ThreadState>)> = {
            let state = self.state();
            let strays = state.strays.iter();
            strays
                .map(|(child_id, caller)| (child_id.to_owned(), Arc::clone(caller)))
                .collect()
        };
        for (child_id, caller) in strays {
            if !Arc::ptr_eq(&root_of(&caller), thread) {
                continue;
            }
            let stopped = self.stop_session(&child_id).await;
            if stopped.is_ok() {
                let stray = self.state().strays.remove(&child_id);
                drop(stray);
            }
            self.log_ignored("Could not stop an OpenCode subagent.", stopped);
        }
    }

    /// `Effect.forkIn(stopStrays(thread), sessionScope)`.
    pub(super) fn fork_stop_strays(self: &Arc<Self>, thread: &Arc<ThreadState>) {
        let (session, thread) = (Arc::clone(self), Arc::clone(thread));
        self.spawn(async move { session.stop_strays(&thread).await });
    }

    fn sync_whole_roster(&self, state: &Arc<ThreadState>) {
        for session in self.sessions_of(state).iter().rev() {
            self.sync_roster(session);
        }
        self.sync_roster_ancestors(state);
    }

    /// `takeRunningWake`: user prompts join running autonomous executions, taking ownership and
    /// replacing their continuation. The caller holds [`Self::lock`].
    async fn take_running_wake(self: &Arc<Self>, state: &Arc<ThreadState>) {
        let Some(wake) = state.fields().wakes.last().cloned() else {
            return;
        };
        if !wake.fields().running {
            return;
        }
        state.fields().wakes.pop();
        self.replay(&wake).await;
        self.sync_whole_roster(state);
    }

    /// `runWake`.
    async fn run_wake(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        input: &ProviderAdapterV2TurnInput,
    ) -> Result<(), OpenCode2Failure> {
        let turn = self.begin_turn(state, input, false)?;
        let _permit = self.lock.lock().await;
        let message_id = Some(&input.message.message_id);
        let held = {
            let mut fields = state.fields();
            let mut wakes = fields.wakes.iter();
            let index = wakes.position(|held| held.message_id.as_ref() == message_id);
            index.map(|index| {
                let stranded: Vec<_> = fields.wakes.drain(..index).collect();
                (stranded, fields.wakes.remove(0))
            })
        };
        let Some((stranded, wake)) = held else {
            self.finish_turn(state, &TurnTerminal::Completed, ThreadDisposition::Reusable);
            return Ok(());
        };
        // Continuations cannot reorder; earlier wakes stranded by cancel or failed dispatch would
        // pin the session.
        self.discard_wakes(state, &stranded);
        self.fork_stop_strays(state);
        if state.is_active(&turn) {
            let mut fields = turn.fields();
            if let Some(after) = &wake.after {
                fields.before = Some(Some(after.clone()));
            }
            // Fork and rollback cut where its history begins.
            if let Some(first) = &wake.first {
                fields.provider_turn["nativeTurnRef"] = weak_ref(first);
            }
        }
        let running = wake.fields().running;
        if running {
            state.fields().unsettled = false;
        }
        self.replay(&wake).await;
        self.sync_whole_roster(state);
        Ok(())
    }

    /// The sessions a call may have started. Child sessions are announced before call progress
    /// names them; the announcements reach unnamed children.
    fn children_of(&self, call: &SubagentCall) -> Vec<String> {
        let child = call.fields().child.clone();
        if let Some(child) = child {
            return vec![child.session_id.clone()];
        }
        let state = self.state();
        let announced = state.announced.iter();
        announced
            .filter(|(_, info)| info["parentID"] == call.state.session_id.as_str())
            .map(|(session_id, _)| session_id.to_owned())
            .collect()
    }

    /// `stopBackground`.
    async fn stop_background(self: &Arc<Self>, state: &Arc<ThreadState>) {
        for (id, shell) in self.shells() {
            let running = shell.fields().running;
            let sessions = self.sessions_of(state);
            if running && sessions.iter().any(|it| Arc::ptr_eq(it, &shell.state)) {
                let _permit = self.lock.lock().await;
                let stopped = self.stop_shell(&id).await;
                self.log_ignored("Could not stop an OpenCode shell.", stopped);
            }
        }
        let mut calls = self.running_calls(state);
        calls.retain(|call| call.fields().background);
        let callers = self.sessions_of(state);
        // Ended subagent calls can run again to answer their own background reports.
        let mut follow_ups: Vec<String> = Vec::new();
        for caller in &callers {
            let subagent = caller.fields().subagent.clone();
            let ended = subagent.is_some_and(|subagent| !subagent.call.fields().status.is_active());
            if ended && self.is_busy(&caller.session_id) {
                follow_ups.push(caller.session_id.clone());
            }
        }
        let mut children: OrderedMap<Arc<ThreadState>> = OrderedMap::default();
        for call in &calls {
            for child_id in self.children_of(call) {
                children.insert(child_id, Arc::clone(&call.state));
            }
        }
        let mut unreached: Vec<&str> = Vec::new();
        for (child_id, caller) in children.iter() {
            caller.fields().stopped_children.insert(child_id.to_owned());
            if let Err(failure) = self.stop_session(child_id).await {
                self.log_failure("Could not stop an OpenCode subagent.", &failure);
                unreached.push(child_id);
            }
        }
        for follow_up in &follow_ups {
            let stopped = self.stop_session(follow_up).await;
            self.log_ignored("Could not stop an OpenCode subagent.", stopped);
        }
        {
            let _permit = self.lock.lock().await;
            for call in &calls {
                let children = self.children_of(call);
                if !children.iter().any(|it| unreached.contains(&it.as_str())) {
                    self.settle_call(call, CallStatus::Interrupted, None);
                }
            }
            for caller in &callers {
                let mut fields = caller.fields();
                let reported: Vec<_> = fields
                    .reports
                    .values()
                    .map(|report| report.child_id.clone())
                    .collect();
                fields.stopped_children.extend(reported);
            }
            let wakes = std::mem::take(&mut state.fields().wakes);
            let running = wakes.iter().any(|wake| wake.fields().running);
            self.discard_wakes(state, &wakes);
            self.sync_roster_ancestors(state);
            if running {
                self.mark_unsettled(state);
                let limit = self.timeouts.interrupt;
                let stopped = self.interrupt_session(&state.session_id, limit).await;
                self.log_ignored("Could not stop an OpenCode session.", stopped);
            }
        }
        self.stop_strays(state).await;
    }

    /// `listSkills`.
    async fn list_skills(&self, directory: &str) -> Vec<String> {
        let client = self.client();
        let list = within(self.timeouts.inventory, client.skill_list(Some(directory))).await;
        let skills = list.unwrap_or_default();
        skills.iter().map(|skill| text_at(skill, "id")).collect()
    }

    /// `skillsMentioned`. A directory OpenCode is still scanning lists none or some of its skills.
    /// OpenCode 2.2.5 answers its model list only once the scan has ended (observed, not
    /// documented).
    async fn skills_mentioned(self: &Arc<Self>, directory: &str, text: &str) -> Vec<Value> {
        let mut mentions = skill_mentions(text);
        if mentions.is_empty() {
            return Vec::new();
        }
        let mut known = self.list_skills(directory).await;
        if mentions.iter().any(|name| !known.contains(name)) {
            self.read_models(directory).await;
            known.extend(self.list_skills(directory).await);
        }
        mentions.retain(|name| known.contains(name));
        mentions.iter().map(|id| json!({ "id": id })).collect()
    }

    /// `sending`: whether the turn may still be prompted; from here on a prompt is under way.
    fn sending(state: &ThreadState, turn: &Arc<ActiveTurn>) -> bool {
        if !state.is_active(turn) {
            return false;
        }
        let mut fields = turn.fields();
        if fields.interrupted {
            return false;
        }
        fields.unsent = false;
        true
    }

    /// `finishControl`.
    async fn finish_control(self: &Arc<Self>, state: &Arc<ThreadState>, turn: &Arc<ActiveTurn>) {
        let _permit = self.lock.lock().await;
        if state.is_active(turn) {
            self.finish_turn(state, &TurnTerminal::Completed, ThreadDisposition::Reusable);
        }
    }

    /// `submit`.
    async fn submit(
        self: &Arc<Self>,
        input: &ProviderAdapterV2TurnInput,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
    ) -> Result<(), OpenCode2Failure> {
        let session_id = state.session_id.as_str();
        let text = js_trim(&input.message.text);
        let bare = input.message.attachments.is_empty();
        let id = turn_prompt_id(session_id, &input.attempt_id);
        let goal_command =
            parse_goal_command(&input.message).filter(|_| self.supports_native_goals());
        if goal_command == Some(GoalCommand::Show) {
            if Self::sending(state, turn) {
                self.read_goal(state).await?;
                self.finish_control(state, turn).await;
            }
            return Ok(());
        }
        if bare && text == "/compact" {
            if Self::sending(state, turn) {
                self.client().session_compact(session_id, &id).await?;
            }
            return Ok(());
        }
        let directory = self.directory_of(input.runtime_policy.cwd.as_deref());
        if let Some((name, arguments)) = command_of(text).filter(|_| bare) {
            let client = self.client();
            let list = client.command_list(Some(&directory));
            let commands = within(self.timeouts.inventory, list).await;
            if commands
                .unwrap_or_default()
                .iter()
                .any(|it| it["name"] == name)
            {
                return self
                    .submit_command(state, turn, (name, arguments), goal_command)
                    .await;
            }
        }
        let skills = self.skills_mentioned(&directory, text).await;
        let files = self.prompt_files(&input.message.attachments).await;
        let message_text = if input.resume == Some(true) {
            String::new()
        } else {
            self.prompt_text(&input.message)
        };
        if Self::sending(state, turn) {
            let prompt = prompt_input(session_id, &id, &message_text, files, skills);
            self.client().session_prompt(&prompt).await?;
        }
        Ok(())
    }

    /// Runs a command of OpenCode's own list for the turn.
    async fn submit_command(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        (name, arguments): (&str, &str),
        goal_command: Option<GoalCommand>,
    ) -> Result<(), OpenCode2Failure> {
        let session_id = state.session_id.as_str();
        // session.command neither accepts nor returns our ID; record the preceding history
        // boundary.
        let newest = MessageListInput {
            session_id: session_id.to_owned(),
            order: Some(MessageOrder::Desc),
            limit: Some(1),
            ..MessageListInput::default()
        };
        let newest = self.client().message_list(&newest).await?;
        let before = newest.data.first().map(|message| text_at(message, "id"));
        self.mark_before(session_id, before.clone());
        if !Self::sending(state, turn) {
            return Ok(());
        }
        let sent = self
            .client()
            .session_command(session_id, name, arguments)
            .await;
        if goal_command == Some(GoalCommand::End) {
            match sent {
                // OpenCode rejects pausing or clearing a missing goal; Codex treats that as a
                // no-op.
                Err(OpenCodeClientError::Declared {
                    tag: "CommandExecutionError",
                    error,
                }) if error["message"] == "No goal is set." => {}
                sent => sent?,
            }
            self.finish_control(state, turn).await;
            return Ok(());
        }
        sent?;
        // A command that never prompts the model starts no execution, so no event ends its turn.
        let idle = || state.is_active(turn) && !self.is_busy(session_id);
        if !idle() {
            return Ok(());
        }
        let limit = self.timeouts.active_check;
        let client = self.client();
        match within(limit, client.session_active()).await {
            Ok(active) if active.iter().any(|id| id == session_id) => return Ok(()),
            Ok(_) => {}
            Err(failure) => {
                let message = "Could not check whether an OpenCode command started.";
                self.log_failure(message, &failure);
                self.settle_unchecked(state, turn, session_id).await;
                return Ok(());
            }
        }
        // An execution that already ended left history behind; its events may still trail this
        // reply.
        let client = self.client();
        match within(limit, ran_since(&client, session_id, before.as_deref())).await {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(failure) => {
                self.log_failure("Could not check whether an OpenCode command ran.", &failure);
                self.settle_unchecked(state, turn, session_id).await;
                return Ok(());
            }
        }
        let _permit = self.lock.lock().await;
        if idle() {
            self.end_execution(state, turn, success_of(turn));
        }
        Ok(())
    }

    /// The outcome of a command whose status check failed is unknown, so fail it visibly. A held
    /// end means an execution ran during the check and owns the turn; a trailing execution end is
    /// swallowed and the next turn rechecks OpenCode.
    async fn settle_unchecked(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        session_id: &str,
    ) {
        let _permit = self.lock.lock().await;
        if !state.is_active(turn) || self.is_busy(session_id) || turn.fields().held_end.is_some() {
            return;
        }
        self.mark_unsettled(state);
        let terminal = if turn.fields().interrupted {
            TurnTerminal::Interrupted
        } else {
            failed(
                "Ortres couldn't confirm how the OpenCode command ended.",
                OrchestrationV2ProviderFailureClass::ProviderError,
            )
        };
        self.finish_turn(state, &terminal, ThreadDisposition::Reusable);
    }

    /// `ensureThread`.
    pub(super) async fn ensure_thread(
        self: &Arc<Self>,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> Result<Value, OpenCode2Failure> {
        let existing = input.existing_provider_thread;
        let existing = match existing {
            Some(thread) if !thread["nativeThreadRef"].is_null() => {
                return self
                    .resume_within(ProviderAdapterV2ResumeThreadInput {
                        provider_thread: thread,
                        thread_id: Some(input.thread_id),
                        model_selection: Some(input.model_selection),
                        runtime_policy: Some(input.runtime_policy),
                        imported_native_session: None,
                    })
                    .await;
            }
            existing => existing,
        };
        let policy = input.runtime_policy;
        let cwd = policy.cwd.as_deref();
        self.read_models_once(cwd).await;
        let Some(model) = self.listed_model_ref(&input.model_selection, cwd) else {
            return Err(protocol_failure(malformed_model(
                &input.model_selection.model,
            )));
        };
        let directory = self.directory_of(cwd);
        let app_thread_id = Some(input.thread_id.as_str());
        let permissions = self.rules_for(&directory, "build", &[], &policy, app_thread_id);
        let permissions = permissions.await;
        let mut create = json!({
            "location": { "directory": directory },
            "model": model,
            "permissions": permissions,
        });
        let title = input.title.as_deref().map(js_trim);
        let title = title.filter(|title| !title.is_empty());
        // A session created with a title is never titled by OpenCode's own model.
        if let Some(title) = title {
            create["title"] = json!(title);
        }
        let mut created = self.client().session_create(&create).await?;
        let native_id = text_at(&created, "id");
        let created_at = now_iso();
        let base = existing.unwrap_or_else(|| {
            json!({
                "id": derive::provider_thread(OPENCODE_PROVIDER, None, &native_id),
                "driver": OPENCODE_PROVIDER,
                "providerInstanceId": self.instance_id,
                "appThreadId": input.thread_id,
                "ownerNodeId": null,
                "firstRunOrdinal": null,
                "lastRunOrdinal": null,
                "handoffIds": [],
                "forkedFrom": null,
                "createdAt": created_at,
            })
        });
        let provider_thread = spread(
            &base,
            json!({
                "providerSessionId": self.input.provider_session_id,
                "nativeThreadRef": native_ref(&native_id),
                "nativeConversationHeadRef": null,
                "status": "idle",
                "updatedAt": created_at,
            }),
        );
        if let Some(title) = title {
            created["title"] = json!(title);
        }
        created["permissions"] = json!(permissions);
        let state = self.register(provider_thread, &created, &directory);
        let mut fields = state.fields();
        fields.policy = policy;
        Ok(fields.provider_thread.clone())
    }

    /// `resumeThread`.
    pub(super) async fn resume_thread(
        self: &Arc<Self>,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> Result<Value, OpenCode2Failure> {
        let session_id = session_id_of(&input.provider_thread)?;
        let policy = input.runtime_policy;
        let cwd = policy.as_ref().and_then(|policy| policy.cwd.clone());
        if policy.is_some() {
            self.read_models_once(cwd.as_deref()).await;
        }
        let native = self.client().session_get(&session_id).await?;
        let provider_thread = spread(
            &input.provider_thread,
            json!({
                "providerSessionId": self.input.provider_session_id,
                "status": "idle",
                "updatedAt": now_iso(),
            }),
        );
        let loaded = self.thread(&session_id).is_some();
        let native_directory = text_at(&native["location"], "directory");
        let directory = cwd.as_deref().unwrap_or(&native_directory);
        let state = self.register(provider_thread, &native, directory);
        if !loaded {
            self.stop_leftover_requests(&state).await;
            if self.supports_native_goals() {
                let read = within(self.timeouts.inventory, self.read_goal(&state)).await;
                self.log_ignored("Could not read an OpenCode goal.", read);
            }
            let recovered = self.recover_shells(&state).await;
            self.log_ignored("Could not recover OpenCode's shells.", recovered);
        }
        let policy = policy.unwrap_or_else(|| state.fields().policy.clone());
        self.write_rules(&state, policy).await?;
        if let Some(cwd) = cwd.filter(|cwd| *cwd != native_directory) {
            self.client().session_move(&session_id, &cwd).await?;
        }
        let provider_thread = state.fields().provider_thread.clone();
        Ok(provider_thread)
    }

    /// `runtime.resumeThread` as a step of another operation, which reports this step's error.
    pub(super) async fn resume_within(
        self: &Arc<Self>,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> Result<Value, OpenCode2Failure> {
        let provider_thread_id = text_at(&input.provider_thread, "id");
        self.resume_thread(input).await.map_err(|failure| {
            let named = |cause| self.resume_error(provider_thread_id, cause);
            self.adapter_error(failure, named).into()
        })
    }

    pub(super) fn resume_error(
        &self,
        provider_thread_id: String,
        cause: Value,
    ) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::ResumeThread {
            driver: OPENCODE_PROVIDER.to_owned(),
            provider_session_id: self.input.provider_session_id.clone(),
            provider_thread_id,
            cause: Some(Box::new(cause)),
        }
    }

    /// `Effect.mapError` of an operation: `wrap` names a failure that is not the adapter's own yet.
    pub(super) fn adapter_error(
        &self,
        failure: OpenCode2Failure,
        wrap: impl FnOnce(Value) -> ProviderAdapterV2Error,
    ) -> ProviderAdapterV2Error {
        match failure {
            OpenCode2Failure::Adapter(error) => error,
            failure => {
                self.log_failure("An OpenCode operation failed.", &failure);
                wrap(failure.to_cause())
            }
        }
    }

    /// `startTurn`.
    pub(super) async fn start_turn(
        self: &Arc<Self>,
        input: ProviderAdapterV2TurnInput,
    ) -> Result<(), OpenCode2Failure> {
        // Waited out before the session's gate, so a rollback or fork is not held behind a
        // reconnect.
        if let Some(mut reconnected) = self.reconnecting() {
            let limit = self.timeouts.reconnect_wait;
            let waited = reconnected.wait_for(|reconnected| *reconnected);
            // Neither a timeout nor a replaced sender decides anything; the check below does.
            let _ = tokio::time::timeout(limit, waited).await.is_ok();
        }
        if self.has_stream_failure() {
            return Err(self.stream_error());
        }
        // Gate checks/setup so rollback/fork sees either no turn or the installed turn; prompt
        // outside it.
        let started = self.exclusive(&input.provider_thread, self.install_turn(&input));
        let Some(Started { state, turn }) = started.await? else {
            return Ok(());
        };
        let Err(failure) = self.submit(&input, &state, &turn).await else {
            return Ok(());
        };
        let _permit = self.lock.lock().await;
        // Forget externally deleted sessions so the next turn recreates them with handoff.
        if is_gone(&failure) {
            let class = OrchestrationV2ProviderFailureClass::ProviderError;
            let gone = failed(SESSION_GONE, class);
            self.finish_turn(&state, &gone, ThreadDisposition::Broken);
            let forgotten = self.state().threads.remove(&state.session_id);
            drop(forgotten);
            return Ok(());
        }
        if state.is_active(&turn) {
            if !has_failed_clearly(&failure) {
                self.mark_unsettled(&state);
            }
            let terminal = TurnTerminal::Failed(make_provider_failure(&ProviderFailureInput {
                cause: Some(&failure.to_cause()),
                class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                ..ProviderFailureInput::default()
            }));
            self.finish_turn(&state, &terminal, ThreadDisposition::Reusable);
        }
        Err(failure)
    }

    /// Starts a turn that already failed.
    fn begin_failed(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        input: &ProviderAdapterV2TurnInput,
        awaiting_start: bool,
        terminal: &TurnTerminal,
    ) -> Result<Option<Started>, OpenCode2Failure> {
        self.begin_turn(state, input, awaiting_start)?;
        self.finish_turn(state, terminal, ThreadDisposition::Reusable);
        Ok(None)
    }

    /// The part of `startTurn` that runs inside the session's gate.
    async fn install_turn(
        self: &Arc<Self>,
        input: &ProviderAdapterV2TurnInput,
    ) -> Result<Option<Started>, OpenCode2Failure> {
        let session_id = session_id_of(&input.provider_thread)?;
        let Some(state) = self.thread(&session_id) else {
            let detail = format!("OpenCode session {session_id} is not registered");
            return Err(protocol_failure(detail));
        };
        if state.active().is_some() {
            let error = ProviderAdapterV2Error::Protocol {
                driver: OPENCODE_PROVIDER.to_owned(),
                detail: format!("OpenCode session {session_id} already has an active turn"),
                reason: Some(ProviderAdapterFailureReason::PreviousTurnActive),
                payload: None,
                cause: None,
            };
            return Err(error.into());
        }
        if is_continuation(input) {
            self.run_wake(&state, input).await?;
            return Ok(None);
        }
        let limit = self.timeouts.request_reply;
        let after_unsettled = state.fields().unsettled;
        if after_unsettled {
            let client = self.client();
            let active = within(self.timeouts.active_check, client.session_active()).await?;
            if active.contains(&session_id) {
                let interrupt = self.interrupt_session(&session_id, self.timeouts.interrupt);
                self.log_ignored("Could not stop an OpenCode session.", interrupt.await);
                let class = OrchestrationV2ProviderFailureClass::ProviderError;
                let stopping = failed(OPENCODE_2_STILL_STOPPING, class);
                return self.begin_failed(&state, input, after_unsettled, &stopping);
            }
            state.fields().unsettled = false;
        }
        let policy = &input.runtime_policy;
        let selection = &input.model_selection;
        let Some(model) = self.listed_model_ref(selection, policy.cwd.as_deref()) else {
            let class = OrchestrationV2ProviderFailureClass::ValidationError;
            let malformed = failed(&malformed_model(&selection.model), class);
            return self.begin_failed(&state, input, after_unsettled, &malformed);
        };
        // Switch to the plan agent before writing rules to retain its own path allows.
        let agent = agent_for(input);
        let switches_agent = state.fields().agent != agent;
        if switches_agent {
            let client = self.client();
            client.session_switch_agent(&session_id, agent).await?;
            agent.clone_into(&mut state.fields().agent);
        }
        // Refresh stale mode rules; running subagent updates are best effort because they outlive
        // this turn.
        self.write_rules(&state, policy.clone()).await?;
        let title = text_at(&input.app_thread, "title");
        let titled = within(limit, self.write_title(&state, &title)).await;
        self.log_ignored("Could not title an OpenCode session.", titled);
        for call in self.running_calls(&state) {
            let child = call.fields().child.clone();
            if let Some(child) = child {
                let written = within(limit, self.write_rules(&child, policy.clone())).await;
                self.log_ignored("Could not write an OpenCode subagent's rules.", written);
            }
        }
        let current_model = state.fields().model.clone();
        if !same_model(&model, current_model.as_ref()) {
            self.client()
                .session_switch_model(&session_id, json!(model))
                .await?;
            state.fields().model = Some(model);
        }
        // Old undelivered steers would run first; failed rollback stages would commit on this
        // prompt.
        self.cancel_stranded_steers(&state).await;
        let staged = self.state().staged_reverts.contains(&session_id);
        if staged {
            self.clear_revert(&session_id).await?;
        }
        self.prepare_turn(&state, input).await?;
        let turn = self.begin_turn(&state, input, after_unsettled)?;
        turn.fields().unsent = true;
        {
            let _permit = self.lock.lock().await;
            self.take_running_wake(&state).await;
        }
        Ok(Some(Started { state, turn }))
    }

    /// `steerTurn`.
    pub(super) async fn steer_turn(
        self: &Arc<Self>,
        input: ProviderAdapterV2SteerInput,
    ) -> Result<(), OpenCode2Failure> {
        let session_id = session_id_of(&input.provider_thread)?;
        let turn_id = &input.provider_turn_id;
        let not_active = || protocol_failure(format!("OpenCode turn {turn_id} is not active"));
        let state = self.thread(&session_id).ok_or_else(not_active)?;
        let turn = state.active().ok_or_else(not_active)?;
        let interrupted = turn.fields().interrupted;
        if turn.provider_turn_id() != *turn_id || interrupted {
            return Err(not_active());
        }
        let inbox_id = steer_prompt_id(&session_id, &input.message.message_id);
        {
            let mut fields = turn.fields();
            if fields.settled_inbox.contains(&inbox_id) {
                return Ok(());
            }
            if !fields.steers.contains(&inbox_id) {
                fields.steers.push(inbox_id.clone());
            }
        }
        state
            .fields()
            .stranded_steers
            .retain(|steer| *steer != inbox_id);
        let mut unsent = UnsentSteer {
            session: Arc::clone(self),
            state: Arc::clone(&state),
            turn: Arc::clone(&turn),
            inbox_id: inbox_id.clone(),
            prepared: false,
        };
        let files = self.prompt_files(&input.message.attachments).await;
        let text = self.prompt_text(&input.message);
        // The host looks up extracted text without a future; a steer cancelled meanwhile ends here.
        tokio::task::yield_now().await;
        let directory = self.directory_of(turn.input.cwd.as_deref());
        let skills = self.skills_mentioned(&directory, &input.message.text).await;
        unsent.prepared = true;
        let interrupted = turn.fields().interrupted;
        if !state.is_active(&turn) || interrupted {
            let _permit = self.lock.lock().await;
            // Stop may have stranded this steer, but it never reached OpenCode.
            forget_steer(&state, &turn, &inbox_id);
            if state.is_active(&turn) {
                {
                    let mut fields = turn.fields();
                    if fields.interrupted && fields.held_end.is_some() {
                        fields.held_end = Some(TurnTerminal::Interrupted);
                    }
                }
                self.end_if_settled(&state, &turn);
            }
            return Err(not_active());
        }
        let mut prompt = prompt_input(&session_id, &inbox_id, &text, files, skills);
        prompt["delivery"] = json!("steer");
        let sent = self.client().session_prompt(&prompt).await;
        let Err(error) = sent else {
            return Ok(());
        };
        let failure = OpenCode2Failure::from(error);
        let _permit = self.lock.lock().await;
        turn.fields().steers.retain(|steer| *steer != inbox_id);
        if !has_failed_clearly(&failure) {
            let mut fields = state.fields();
            if !fields.stranded_steers.contains(&inbox_id) {
                fields.stranded_steers.push(inbox_id);
            }
        }
        if state.is_active(&turn) {
            self.end_if_settled(&state, &turn);
        }
        Err(failure)
    }

    /// `interruptTurn`.
    pub(super) async fn interrupt_turn(
        self: &Arc<Self>,
        input: ProviderAdapterV2InterruptInput,
    ) -> Result<(), OpenCode2Failure> {
        let session_id = session_id_of(&input.provider_thread)?;
        let Some(state) = self.thread(&session_id) else {
            return Ok(());
        };
        let turn = state.active();
        // User Stop must end background children and their report execution; steering leaves them
        // running.
        if input.request_runtime_restart == Some(true) {
            self.stop_background(&state).await;
        }
        let turn = turn.filter(|turn| turn.provider_turn_id() == input.provider_turn_id);
        let Some(turn) = turn else {
            return Ok(());
        };
        turn.fields().interrupted = true;
        let client = self.client();
        let limit = self.timeouts.interrupt;
        let native = json!({ "sessionID": session_id });
        let reply = tokio::time::timeout(limit, client.session_interrupt(&native)).await;
        let interrupted = match reply {
            Ok(Ok(reply)) => reply["interrupted"] == true,
            Ok(Err(error)) => {
                turn.fields().interrupted = false;
                return Err(error.into());
            }
            Err(_) if !state.is_active(&turn) => return Ok(()),
            // The turn stays open: its tools may still run, and the user decides whether to Force
            // stop.
            Err(_) => {
                let error = ProviderAdapterV2Error::InterruptTimeout {
                    driver: OPENCODE_PROVIDER.to_owned(),
                    provider_thread_id: text_at(&input.provider_thread, "id"),
                    provider_turn_id: input.provider_turn_id,
                    timeout_ms: limit.as_millis() as f64,
                };
                return Err(error.into());
            }
        };
        let stopped = TurnTerminal::Interrupted;
        if interrupted {
            // Recovery may hold the terminal event behind a blocked history read.
            if self.has_stream_failure() {
                let _permit = self.lock.lock().await;
                if state.is_active(&turn) {
                    self.mark_unsettled(&state);
                    self.finish_turn(&state, &stopped, ThreadDisposition::Reusable);
                }
            }
            return Ok(());
        }
        let (between_steers, unsent) = {
            let fields = turn.fields();
            (fields.held_end.is_some(), fields.unsent)
        };
        if !state.is_active(&turn) {
            return Ok(());
        }
        // Stop between steer executions retracts pending steers and skips any run they already
        // started.
        if between_steers {
            self.mark_unsettled(&state);
            {
                let _permit = self.lock.lock().await;
                self.finish_turn(&state, &stopped, ThreadDisposition::Reusable);
            }
            self.cancel_stranded_steers(&state).await;
            return Ok(());
        }
        if unsent {
            let _permit = self.lock.lock().await;
            self.finish_turn(&state, &stopped, ThreadDisposition::Reusable);
            return Ok(());
        }
        if !interrupted && self.is_busy(&session_id) {
            let starts = state.fields().starts;
            let active = match within(self.timeouts.active_check, client.session_active()).await {
                Ok(active) => active,
                Err(failure) => {
                    turn.fields().interrupted = false;
                    return Err(failure.into());
                }
            };
            let settled = {
                let _permit = self.lock.lock().await;
                if state.is_active(&turn)
                    && !active.iter().any(|id| *id == session_id)
                    && state.fields().starts == starts
                    && !self.has_stream_failure()
                {
                    for session in self.sessions_of(&state) {
                        if !active.iter().any(|id| *id == session.session_id) {
                            self.state().busy.remove(&session.session_id);
                        }
                    }
                    {
                        let mut fields = state.fields();
                        fields.unsettled = true;
                        fields.unsettled_started = true;
                    }
                    self.finish_turn(&state, &stopped, ThreadDisposition::Reusable);
                    true
                } else {
                    false
                }
            };
            if settled {
                self.cancel_stranded_steers(&state).await;
                return Ok(());
            }
        }
        turn.fields().interrupted = false;
        Err(protocol_failure(format!(
            "OpenCode session {session_id} had nothing running to stop"
        )))
    }

    /// `awaitBackgroundTasks`: the tasks that still run, once each.
    pub(super) async fn await_background_tasks(
        &self,
        input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Vec<String> {
        let _permit = self.lock.lock().await;
        let native_id = input.provider_thread["nativeThreadRef"]["nativeId"].as_str();
        let Some(state) = native_id.and_then(|native_id| self.thread(native_id)) else {
            return Vec::new();
        };
        let sessions = self.sessions_of(&state);
        let mut matched: Vec<String> = Vec::new();
        for task_id in input.task_ids {
            if matched.contains(&task_id) {
                continue;
            }
            match self.shell(&task_id) {
                Some(shell) => {
                    let running = shell.fields().running;
                    if !running || !sessions.iter().any(|it| Arc::ptr_eq(it, &shell.state)) {
                        continue;
                    }
                    shell.fields().awaited = input.awaited;
                    self.sync_roster_ancestors(&shell.state);
                }
                None => {
                    let Some(wake) = self.wake_launching_shell(&state, &task_id) else {
                        continue;
                    };
                    let mut fields = wake.fields();
                    if input.awaited {
                        fields.awaited.insert(task_id.clone());
                    } else {
                        fields.awaited.remove(&task_id);
                    }
                }
            }
            matched.push(task_id);
        }
        matched
    }
}

/// The input of `session.prompt`.
fn prompt_input(
    session_id: &str,
    id: &str,
    text: &str,
    files: Vec<Value>,
    skills: Vec<Value>,
) -> Value {
    let mut input = json!({ "sessionID": session_id, "id": id, "text": text });
    if !files.is_empty() {
        input["files"] = Value::Array(files);
    }
    if !skills.is_empty() {
        input["skills"] = Value::Array(skills);
    }
    input
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_adapter_input::{OrchestrationV2Actor, OrchestrationV2CreationSource};

    fn message(text: &str) -> ProviderAdapterV2TurnMessage {
        ProviderAdapterV2TurnMessage {
            message_id: "message:1".to_owned(),
            text: text.to_owned(),
            attachments: Vec::new(),
            created_by: OrchestrationV2Actor::User,
            creation_source: OrchestrationV2CreationSource::Web,
            scheduled_task_id: None,
            sender_thread_id: None,
        }
    }

    #[test]
    fn reads_goal_commands() {
        let cases = [
            ("/goal", Some(GoalCommand::Show)),
            ("  /goal EDIT ", Some(GoalCommand::Show)),
            ("/goal clear", Some(GoalCommand::End)),
            ("/goal\nPause", Some(GoalCommand::End)),
            ("/goal resume", Some(GoalCommand::Continue)),
            ("/goal ship it", Some(GoalCommand::Continue)),
            ("/goals", None),
            ("a /goal", None),
        ];
        for (text, expected) in cases {
            assert_eq!(parse_goal_command(&message(text)), expected, "{text}");
        }
        let mut attached = message("/goal");
        attached.attachments.push(json!({ "type": "image" }));
        assert_eq!(parse_goal_command(&attached), None);
    }

    #[test]
    fn a_prompt_names_files_and_skills_only_when_it_has_some() {
        assert_eq!(
            prompt_input("ses_1", "msg_1", "Hi", Vec::new(), Vec::new()),
            json!({ "sessionID": "ses_1", "id": "msg_1", "text": "Hi" })
        );
        let skills = vec![json!({ "id": "review" })];
        let prompt = prompt_input("ses_1", "msg_1", "Hi", Vec::new(), skills);
        assert_eq!(prompt["skills"], json!([{ "id": "review" }]));
    }
}
