//! Port of `adapter.ts` lines 2007–2549 (part 6, #2631): stopping and recovering shells, child
//! sessions, wakes and the end of a turn, with the request, model and rule functions they call.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize as _;
use serde_json::{Value, json};

use super::claude_usage_limit::{calls_attached_to, calls_of, root_of, turn_token_usage};
use super::replaying::ordinal_of;
use super::turn_item::make_turn;
use super::wake::{agent_paths, native_ref, same_rules, session_rules, string_field, weak_ref};
use super::{
    ActiveTurn, CallStatus, ModelRef, OPENCODE_PROVIDER, OpenCode2Failure, OpenCode2Session,
    OrderedMap, PendingRequest, Rule, ShellLaunch, SubagentCall, ThreadState, ThreadSubagent, Tool,
    TrackedShell, TrackedShellFields, TurnOwner, TurnTerminal, Wake, WorkStatus, js_number,
    now_iso, text_at, within,
};
use crate::adapter_event::{
    AppThreadCreated, FailedTurnStatus, ProviderAdapterV2Event, SettledTurnStatus,
    ThreadDisposition, TurnTerminal as TerminalEvent, TurnTerminalFailed, TurnTerminalSettled,
};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_acp::server_adapter::start_turn_unlocked::model_selections_equal;
use crate::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderInteractionMode, RuntimeMode,
};
use crate::provider_core::server_id_allocator::derive;
use crate::provider_core::server_provider_continuation_requests::{
    DispatchExit, EffectFuture, ProviderContinuationRequest,
};
use crate::provider_core::server_subagent_projection::{
    ConversationRole, MakeSubagentChildThreadInput, MakeSubagentConversationArtifactsInput,
    SubagentThreadTitleInput, make_subagent_child_thread, make_subagent_conversation_artifacts,
    subagent_thread_title,
};
use crate::provider_opencode::server_adapter::abort_descendants::{OnDrop, spread};
use crate::provider_opencode::server_mcp_server_name::t3_mcp_server_name;
use crate::provider_opencode::server_v2_open_code2_client::OpenCodeClientError;
use crate::provider_options::ModelSelection;
use crate::semver::compare_semver_versions;
use crate::server_notification::background_work_notification;

const LIST_TIMEOUT: Duration = Duration::from_secs(5);

type Attempt<T> = BoxFuture<'static, Result<T, OpenCode2Failure>>;

/// A shell OpenCode reports as running.
struct FoundShell {
    id: String,
    command: String,
    session_id: Option<String>,
}

impl OpenCode2Session {
    pub fn stop_shell(self: &Arc<Self>, id: &str) -> Attempt<()> {
        let (session, id) = (Arc::clone(self), id.to_owned());
        Box::pin(async move {
            let Some(shell) = session.shell(&id) else {
                return Ok(());
            };
            if !shell.fields().running {
                return Ok(());
            }
            let read = session.read_shell_output(&id, true).await;
            session.log_ignored("Could not read an OpenCode shell's output.", read);
            shell.fields().stopping = true;
            let stopped = OnDrop::new(|| shell.fields().stopping = false);
            let directory = shell.state.fields().directory.clone();
            let client = session.client();
            let limit = session.timeouts.inventory;
            within(limit, client.shell_remove(&id, &directory)).await?;
            drop(stopped);
            shell.fields().running = false;
            shell.state.fields().stopped_children.insert(id.clone());
            session.emit_shell(&id, WorkStatus::Interrupted, None);
            session.forget_shell(&id);
            session.state().shell_info.remove(&id);
            session.sync_roster_ancestors(&shell.state);
            Ok(())
        })
    }

    fn forget_shell(&self, id: &str) {
        let forgotten = self.state().shells.remove(id);
        drop(forgotten);
    }

    fn holds(&self, thread: &Arc<ThreadState>, state: &Arc<ThreadState>) -> bool {
        let sessions = self.sessions_of(thread);
        sessions.iter().any(|session| Arc::ptr_eq(session, state))
    }

    /// `recoverShells`: takes the session's lock.
    pub fn recover_shells(self: &Arc<Self>, state: &Arc<ThreadState>) -> Attempt<()> {
        let (session, state) = (Arc::clone(self), Arc::clone(state));
        Box::pin(async move {
            let _permit = session.lock.lock().await;
            let _publish = OnDrop::new(|| {
                for (id, shell) in session.shells() {
                    let unpublished = {
                        let fields = shell.fields();
                        fields.running && !fields.published
                    };
                    if unpublished && session.holds(&state, &shell.state) {
                        session.emit_shell(&id, WorkStatus::Running, None);
                    }
                }
                session.sync_roster_ancestors(&state);
            });
            let limit = session.timeouts.inventory;
            within(limit, session.find_and_read_shells(&state)).await
        })
    }

    fn find_and_read_shells(self: &Arc<Self>, state: &Arc<ThreadState>) -> Attempt<()> {
        let (session, state) = (Arc::clone(self), Arc::clone(state));
        Box::pin(async move {
            let connection = session.connection();
            if compare_semver_versions(&connection.version, "2.2.1").is_lt() {
                return Ok(());
            }
            let jobs = if compare_semver_versions(&connection.version, "2.2.6").is_ge() {
                connection.api.shell_jobs(&state.session_id).await.ok()
            } else {
                None
            };
            let from_jobs = jobs.is_some();
            let found: Vec<FoundShell> = match jobs {
                Some(jobs) => jobs
                    .data
                    .into_iter()
                    .map(|job| FoundShell {
                        id: job.shell_id,
                        command: job.command,
                        session_id: Some(job.session_id),
                    })
                    .collect(),
                None => {
                    let directory = state.fields().directory.clone();
                    let listed = connection.api.client.shell_list(&directory).await?;
                    listed
                        .iter()
                        .map(|info| FoundShell {
                            id: text_at(info, "id"),
                            command: text_at(info, "command"),
                            session_id: string_field(info.get("metadata"), "sessionID")
                                .map(str::to_owned),
                        })
                        .collect()
                }
            };
            for shell in found {
                session.track_found_shell(&state, shell, from_jobs);
            }
            for (id, shell) in session.shells() {
                if !shell.fields().running || !session.holds(&state, &shell.state) {
                    continue;
                }
                if let Err(failure) = session.read_found_shell(&id, &shell).await {
                    session.log_failure("Could not recover an OpenCode shell.", &failure);
                    session.emit_shell(&id, WorkStatus::Running, None);
                }
            }
            Ok(())
        })
    }

    fn track_found_shell(&self, state: &Arc<ThreadState>, found: FoundShell, from_jobs: bool) {
        let Some(session_id) = found.session_id else {
            return;
        };
        let owner = self
            .thread(&session_id)
            .or_else(|| self.owner_of(&session_id))
            .or_else(|| from_jobs.then(|| Arc::clone(state)));
        let Some(owner) = owner.filter(|owner| self.holds(state, owner)) else {
            return;
        };
        if self.shell(&found.id).is_some() {
            return;
        }
        if state.active().is_none() && !self.has_background(state) {
            let mut fields = state.fields();
            fields.session_scoped_background = true;
            fields.published_background_work = None;
        }
        let launch = self
            .request_turn(&owner.session_id)
            .map(|target| ShellLaunch {
                turn: target.turn,
                tool_id: found.id.clone(),
                tool: Tool {
                    name: "shell".to_owned(),
                    input: json!({ "command": found.command }),
                },
            });
        let recovered_run_id = if launch.is_some() {
            None
        } else {
            let ordinal = owner.fields().provider_thread["lastRunOrdinal"].as_i64();
            ordinal.map(|ordinal| {
                let thread_id = owner.app_thread_id();
                derive::run(thread_id.as_ref().unwrap_or(&self.input.thread_id), ordinal)
            })
        };
        let was_awaited = {
            let fields = state.fields();
            let tasks = fields.provider_thread["pendingBackgroundTasks"].as_array();
            tasks.into_iter().flatten().any(|task| {
                task["taskId"].as_str() == Some(found.id.as_str()) && task["awaited"] == true
            })
        };
        let awaited = was_awaited
            || self
                .wake_launching_shell(state, &found.id)
                .is_some_and(|wake| wake.fields().awaited.contains(&found.id));
        let shell = Arc::new(TrackedShell {
            state: owner,
            launch,
            command: found.command,
            recovered_run_id,
            fields: Mutex::new(TrackedShellFields {
                running: true,
                awaited,
                ..TrackedShellFields::default()
            }),
        });
        self.state().shells.insert(found.id, shell);
    }

    fn read_found_shell(self: &Arc<Self>, id: &str, shell: &Arc<TrackedShell>) -> Attempt<()> {
        let (session, shell) = (Arc::clone(self), Arc::clone(shell));
        let id = id.to_owned();
        Box::pin(async move {
            let directory = shell.state.fields().directory.clone();
            let client = session.client();
            let limit = session.timeouts.inventory;
            let info = match within(limit, client.shell_get(&id, &directory)).await {
                Err(OpenCode2Failure::Client(OpenCodeClientError::Declared {
                    tag: "ShellNotFoundError",
                    ..
                })) => {
                    shell.fields().running = false;
                    session.emit_shell(&id, WorkStatus::Interrupted, None);
                    session.forget_shell(&id);
                    return Ok(());
                }
                info => info?,
            };
            let started = info["time"]["started"].as_f64().unwrap_or_default();
            shell.fields().started_at = Some(iso_from_epoch_ms(started as i64));
            let running = info["status"] == "running";
            let read = session.read_shell_output(&id, !running).await;
            session.log_ignored("Could not read an OpenCode shell's output.", read);
            shell.fields().running = running;
            let exit = info["exit"].as_f64().map(|exit| exit as i64);
            let status = if running {
                WorkStatus::Running
            } else if info["status"] == "killed" {
                WorkStatus::Interrupted
            } else if exit == Some(0) {
                WorkStatus::Completed
            } else {
                WorkStatus::Failed
            };
            session.emit_shell(&id, status, exit);
            if !running {
                session.forget_shell(&id);
            }
            Ok(())
        })
    }

    pub fn with_reported_model(&self, provider_thread: Value, model: Option<&ModelRef>) -> Value {
        let Some(model) = model else {
            return provider_thread;
        };
        let options = match &model.variant {
            Some(variant) => json!([{ "id": "variant", "value": variant }]),
            None => json!([]),
        };
        let selection = json!({
            "instanceId": self.instance_id,
            "model": format!("{}/{}", model.provider_id, model.id),
            "options": options,
        });
        let known = &provider_thread["nativeMetadata"];
        let same = ModelSelection::deserialize(&known["modelSelection"])
            .ok()
            .zip(ModelSelection::deserialize(&selection).ok())
            .is_some_and(|(known, reported)| model_selections_equal(&known, &reported));
        if same {
            return provider_thread;
        }
        let metadata = spread(known, json!({ "modelSelection": selection }));
        spread(&provider_thread, json!({ "nativeMetadata": metadata }))
    }

    pub fn attach_child(
        self: &Arc<Self>,
        call: &Arc<SubagentCall>,
        child_id: &str,
    ) -> BoxFuture<'static, ()> {
        let (session, call) = (Arc::clone(self), Arc::clone(call));
        let child_id = child_id.to_owned();
        Box::pin(async move {
            if call.fields().child.is_some() {
                return;
            }
            let info = session.state().announced.remove(&child_id);
            let child = session.adopt_child(&call, &child_id, info.as_ref());
            // Reused child sessions may retain old mode rules; refresh policy as soon as the call
            // identifies them.
            if info.is_none() {
                let policy = root_of(&call.state).fields().policy.clone();
                let limit = session.timeouts.request_reply;
                let written = within(limit, session.write_rules(&child, policy)).await;
                session.log_ignored("Could not write an OpenCode subagent's rules.", written);
            }
        })
    }

    fn adopt_child(
        &self,
        call: &Arc<SubagentCall>,
        child_id: &str,
        info: Option<&Value>,
    ) -> Arc<ThreadState> {
        let now = now_iso();
        let instance = Some(self.instance_id.as_str());
        let node_id = derive::node_from_provider_item(OPENCODE_PROVIDER, &call.native_id);
        let child_thread_id =
            self.id_allocator
                .subagent_thread(OPENCODE_PROVIDER, instance, child_id);
        let provider_thread_id = derive::provider_thread(OPENCODE_PROVIDER, instance, child_id);
        let reported = info.and_then(|info| ModelRef::deserialize(&info["model"]).ok());
        let call_fields = {
            let mut fields = call.fields();
            if let Some(model) = &reported {
                fields.model = Some(format!("{}/{}", model.provider_id, model.id));
            }
            if fields.title.is_none() {
                let title = info.and_then(|info| info["title"].as_str());
                fields.title = title.map(str::to_owned);
            }
            fields.clone()
        };
        let input = &call.turn.input;
        let model = call_fields.model.as_ref();
        let app_thread = make_subagent_child_thread(&MakeSubagentChildThreadInput {
            parent_thread: input.app_thread.clone(),
            child_thread_id: child_thread_id.clone(),
            parent_node_id: node_id.clone(),
            active_provider_thread_id: Some(provider_thread_id.clone()),
            provider_instance_id: self.instance_id.clone(),
            model_selection: json!({
                "instanceId": self.instance_id,
                "model": model.unwrap_or(&input.model_selection.model),
            }),
            title: subagent_thread_title(&SubagentThreadTitleInput {
                parent_title: text_at(&input.app_thread, "title"),
                title: call_fields.title.clone(),
                prompt: call_fields.prompt.clone(),
                ordinal: i64::try_from(call.ordinal).unwrap_or(i64::MAX),
            }),
            now: json!(now),
            created_by: json!("agent"),
            creation_source: json!("provider"),
        });
        let provider_thread = json!({
            "id": provider_thread_id,
            "driver": OPENCODE_PROVIDER,
            "providerInstanceId": self.instance_id,
            "providerSessionId": self.input.provider_session_id,
            "appThreadId": child_thread_id,
            "ownerNodeId": node_id,
            "nativeThreadRef": native_ref(child_id),
            "nativeConversationHeadRef": null,
            "status": "active",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": now,
            "updatedAt": now,
        });
        let directory = call.state.fields().directory.clone();
        let child = self.thread(child_id).unwrap_or_else(|| {
            self.new_thread_state(child_id, provider_thread.clone(), &directory, None)
        });
        // A call to a running child steers that run; OpenCode reports it once for all its calls.
        let steered = {
            let mut fields = child.fields();
            let turns = fields.subagent.as_ref().map(|it| it.turns);
            let steered = fields.active.is_some().then_some(turns);
            fields.subagent = Some(ThreadSubagent {
                call: Arc::clone(call),
                app_thread: app_thread.clone(),
                turns: turns.unwrap_or_default(),
                prompt: Some(call_fields.prompt),
                queued: None,
            });
            fields.session_scoped_background = false;
            if reported.is_some() {
                fields.model = reported;
            }
            fields.directory = directory;
            let agent = info.and_then(|info| info["agent"].as_str());
            if let Some(agent) = agent.map(str::to_owned).or(call_fields.agent) {
                fields.agent = agent;
            }
            if let Some(rules) = info.and_then(|info| info.get("permissions")) {
                fields.rules = Vec::<Rule>::deserialize(rules).ok();
            }
            fields.provider_thread =
                self.with_reported_model(provider_thread, fields.model.as_ref());
            steered
        };
        let root = root_of(&call.state);
        {
            let mut state = self.state();
            state.threads.insert(child_id, Arc::clone(&child));
            state.child_owners.insert(child_id.to_owned(), root);
        }
        {
            let mut fields = call.fields();
            if let Some(run) = steered {
                fields.run = run;
            }
            fields.child = Some(Arc::clone(&child));
        }
        self.emit(ProviderAdapterV2Event::AppThreadCreated(AppThreadCreated {
            driver: OPENCODE_PROVIDER.to_owned(),
            app_thread,
            create_only: None,
        }));
        self.emit_provider_thread(&child);
        self.emit_subagent(call);
        child
    }

    pub fn settle_call(
        self: &Arc<Self>,
        call: &Arc<SubagentCall>,
        status: CallStatus,
        result: Option<&str>,
    ) {
        let completed_at = now_iso();
        let child = {
            let mut fields = call.fields();
            if !fields.status.is_active() {
                return;
            }
            fields.status = status;
            fields.completed_at = Some(completed_at.clone());
            if let Some(result) = result {
                fields.result = Some(result.to_owned());
            }
            fields.child.clone()
        };
        let settled = call.state.fields().calls.remove(&call.native_id);
        drop(settled);
        if let Some(child) = child {
            for nested in calls_of(&child) {
                if nested.fields().background && status != CallStatus::Failed {
                    continue;
                }
                let nested_status = match status {
                    CallStatus::Completed => CallStatus::Interrupted,
                    status => status,
                };
                self.settle_call(&nested, nested_status, None);
            }
            if child.active().is_some() && status != CallStatus::Completed {
                let interrupted = TurnTerminal::Interrupted;
                self.finish_turn(&child, &interrupted, ThreadDisposition::Reusable);
            }
            child.fields().session_scoped_background = false;
            let patch = json!({ "status": "idle", "updatedAt": completed_at });
            self.patch_provider_thread(&child, patch);
        }
        self.emit_subagent(call);
    }

    pub fn start_child_turn(&self, child: &Arc<ThreadState>) {
        let (subagent, prompt) = {
            let mut fields = child.fields();
            if fields.active.is_some() {
                return;
            }
            let Some(subagent) = fields.subagent.as_mut() else {
                return;
            };
            subagent.turns += 1;
            let started = subagent.clone();
            subagent.queued = None;
            (started, subagent.prompt.take())
        };
        for call in calls_attached_to(child) {
            call.fields().run.get_or_insert(subagent.turns);
        }
        let started_at = now_iso();
        let native_turn_id = format!("{}:turn:{}", child.session_id, subagent.turns);
        let root_native_id = format!("{native_turn_id}:root");
        let root_node_id = derive::node_from_provider_item(OPENCODE_PROVIDER, &root_native_id);
        let provider_thread_id = child.provider_thread_id();
        let provider_turn_id = derive::provider_turn(OPENCODE_PROVIDER, &native_turn_id);
        let provider_turn = json!({
            "id": provider_turn_id,
            "providerThreadId": provider_thread_id,
            "nodeId": root_node_id,
            "runAttemptId": null,
            "nativeTurnRef": weak_ref(&native_turn_id),
            "ordinal": subagent.turns,
            "status": "running",
            "startedAt": started_at,
            "completedAt": null,
        });
        let parent = &subagent.call.turn.input;
        let selection = ModelSelection::deserialize(&subagent.app_thread["modelSelection"]);
        let thread_id = text_at(&subagent.app_thread, "id");
        let owner = TurnOwner {
            app_thread: subagent.app_thread.clone(),
            thread_id: thread_id.clone(),
            run_id: None,
            run_ordinal: parent.run_ordinal,
            root_node_id: root_node_id.clone(),
            model_selection: selection.unwrap_or_else(|_| parent.model_selection.clone()),
            cwd: parent.cwd.clone(),
        };
        let scope = format!("{native_turn_id}:tool:");
        let turn = make_turn(owner, provider_turn.clone(), &scope, false);
        turn.fields().before = subagent.queued.clone().map(Some);
        {
            let mut fields = child.fields();
            fields.active = Some(Arc::clone(&turn));
            fields.session_scoped_background = false;
        }
        self.events.node(json!({
            "id": root_node_id,
            "threadId": thread_id,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": root_node_id,
            "kind": "root_turn",
            "status": "running",
            "countsForRun": false,
            "providerThreadId": provider_thread_id,
            "providerTurnId": provider_turn_id,
            "nativeItemRef": weak_ref(&native_turn_id),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": started_at,
            "completedAt": null,
        }));
        self.emit_provider_turn(&turn, provider_turn);
        let Some(prompt) = prompt.filter(|prompt| !prompt.is_empty()) else {
            return;
        };
        let native_id = format!("{native_turn_id}:prompt");
        let artifacts =
            make_subagent_conversation_artifacts(&MakeSubagentConversationArtifactsInput {
                message_id: derive::message_from_provider_item(OPENCODE_PROVIDER, &native_id),
                sender_thread_id: Some(parent.thread_id.clone()),
                turn_item_id: derive::turn_item_from_provider_item(OPENCODE_PROVIDER, &native_id),
                thread_id,
                root_node_id,
                provider_thread_id: Some(provider_thread_id),
                provider_turn_id: Some(provider_turn_id),
                native_item_ref: Some(weak_ref(&native_id)),
                role: ConversationRole::User,
                text: prompt,
                workflow_script: None,
                ordinal: i64::try_from(ordinal_of(&turn, &native_id)).unwrap_or(i64::MAX),
                now: json!(started_at),
            });
        self.events.message(artifacts.message);
        self.events.turn_item(artifacts.turn_item);
    }

    pub fn offer_wake(&self, state: &ThreadState, wake: &Arc<Wake>) {
        let (Some(route), Some(message_id)) = (state.app_thread_id(), &wake.message_id) else {
            return;
        };
        let mut request = ProviderContinuationRequest::new(
            route,
            state.provider_thread_id(),
            OPENCODE_PROVIDER,
            wake.detail.clone(),
        );
        request.message_id = Some(message_id.clone());
        request.notification = background_work_notification(&wake.reports);
        let wake = Arc::clone(wake);
        request.dispatch_if_current = Some(Arc::new(
            move |dispatch: EffectFuture<DispatchExit>| -> EffectFuture<Option<DispatchExit>> {
                let wake = Arc::clone(&wake);
                Box::pin(async move {
                    let dropped = wake.fields().dropped;
                    if dropped { None } else { Some(dispatch.await) }
                })
            },
        ));
        self.continuation_requests.offer(request);
    }

    pub fn finish_turn(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        terminal: &TurnTerminal,
        disposition: ThreadDisposition,
    ) {
        let Some(turn) = state.fields().active.take() else {
            return;
        };
        let steers = turn.fields().steers.clone();
        for inbox_id in steers {
            let mut fields = state.fields();
            if !fields.stranded_steers.contains(&inbox_id) {
                fields.stranded_steers.push(inbox_id);
            }
        }
        let failed = terminal.failure().is_some();
        for entry in self.pending() {
            let above = self.calls_above(&entry.session_id);
            let background = above.iter().any(|call| call.fields().background);
            if entry.session_id == state.session_id
                || (Arc::ptr_eq(&entry.turn, &turn) && (!background || failed))
            {
                self.settle_request(&entry, "cancelled");
            }
        }
        let completed_at = now_iso();
        let (texts, tools) = {
            let fields = turn.fields();
            let texts: Vec<_> = fields.texts.values().cloned().collect();
            let tools: Vec<String> = fields.tools.keys().map(str::to_owned).collect();
            (texts, tools)
        };
        for open in texts {
            let (block, kind) = (&open.block, open.kind);
            self.emit_text(state, &turn, block, kind, |text| text, true, None);
        }
        let tool_status = match terminal {
            TurnTerminal::Completed => WorkStatus::Completed,
            TurnTerminal::Interrupted | TurnTerminal::Failed(_) => WorkStatus::Interrupted,
        };
        for id in tools {
            let draws_image = {
                let fields = state.fields();
                let mut jobs = fields.image_jobs.values();
                jobs.any(|job| Arc::ptr_eq(&job.turn, &turn) && job.tool_id == id)
            };
            if !draws_image {
                self.emit_tool(state, &turn, &id, tool_status, None);
            }
        }
        for call in calls_of(state) {
            let background = call.fields().background;
            if Arc::ptr_eq(&call.turn, &turn) && (!background || failed) {
                self.settle_call(&call, terminal.into(), None);
            }
        }
        let is_child = state.fields().subagent.is_some();
        self.finish_provider_turn(state, &turn, terminal, &completed_at, is_child);
        if is_child {
            self.finish_child_turn(state, &turn, terminal);
            return;
        }
        let status = match disposition {
            ThreadDisposition::Broken => "error",
            ThreadDisposition::Reusable => "idle",
        };
        let patch = json!({ "status": status, "updatedAt": completed_at });
        self.patch_provider_thread(state, patch);
        let any_active = self.threads().iter().any(|candidate| {
            let fields = candidate.fields();
            fields.subagent.is_none() && fields.active.is_some()
        });
        let waiting = !self.state().pending.is_empty();
        let status = match (waiting, any_active) {
            (true, _) => "waiting",
            (false, true) => "running",
            (false, false) => "ready",
        };
        self.set_session_status(status, None);
        self.emit_terminal(&turn, terminal, disposition);
        // Cold servers list models lazily; refresh unknown windows off-stream for the next turn.
        let (cwd, model) = (turn.input.cwd.as_deref(), &turn.input.model_selection.model);
        if self.window_of(cwd, model).is_none() {
            self.spawn(self.read_models(&self.directory_of(cwd)));
        }
    }

    /// The rows of the turn itself, once its texts, tools and calls ended.
    fn finish_provider_turn(
        &self,
        state: &Arc<ThreadState>,
        turn: &Arc<ActiveTurn>,
        terminal: &TurnTerminal,
        completed_at: &str,
        is_child: bool,
    ) {
        let provider_turn = turn.fields().provider_turn.clone();
        let status = terminal.status();
        if is_child {
            self.events.node(json!({
                "id": turn.input.root_node_id,
                "threadId": turn.input.thread_id,
                "runId": null,
                "parentNodeId": null,
                "rootNodeId": turn.input.root_node_id,
                "kind": "root_turn",
                "status": status.as_str(),
                "countsForRun": false,
                "providerThreadId": state.provider_thread_id(),
                "providerTurnId": provider_turn["id"],
                "nativeItemRef": provider_turn["nativeTurnRef"],
                "runtimeRequestId": null,
                "checkpointScopeId": null,
                "startedAt": provider_turn["startedAt"],
                "completedAt": completed_at,
            }));
        }
        let compaction = match terminal {
            TurnTerminal::Failed(_) => WorkStatus::Failed,
            TurnTerminal::Completed | TurnTerminal::Interrupted => WorkStatus::Interrupted,
        };
        self.emit_compaction(state, turn, compaction, None);
        self.emit_retry(state, turn, status, terminal.failure());
        let model = &turn.input.model_selection.model;
        let window = self.window_of(turn.input.cwd.as_deref(), model);
        let mut patch = json!({
            "status": status.as_str(),
            "completedAt": completed_at,
            "turnTokenUsage": turn_token_usage(turn, status),
        });
        let last_step = turn.fields().last_step;
        if let Some(step) = last_step {
            let input = step.input + step.cache.read + step.cache.write;
            patch["tokenUsage"] = json!({
                "usedTokens": js_number(input + step.output),
                "maxTokens": window,
                "inputTokens": js_number(input),
                "cachedInputTokens": js_number(step.cache.read),
                "outputTokens": js_number(step.output),
                "reasoningOutputTokens": js_number(step.reasoning),
                "updatedAt": completed_at,
            });
        }
        self.emit_provider_turn(turn, spread(&provider_turn, patch));
    }

    /// Subagent turns are runless; their calls own settlement.
    fn finish_child_turn(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        turn: &ActiveTurn,
        terminal: &TurnTerminal,
    ) {
        let Some(subagent) = state.fields().subagent.clone() else {
            return;
        };
        let answer = turn.fields().answer.clone();
        for attached in calls_attached_to(state) {
            let mut fields = attached.fields();
            if fields.run == Some(subagent.turns) {
                fields.answer = answer.clone();
            }
        }
        let background = subagent.call.fields().background;
        if !background && *terminal != TurnTerminal::Completed {
            self.settle_call(&subagent.call, terminal.into(), None);
        }
        if let Some(failure) = terminal.failure() {
            // Background calls settle when the parent reads a report; failed children have no
            // report. Fail every attached call so earlier background calls cannot leave phantom
            // work, regardless of which call joined last or is still foreground.
            for attached in calls_attached_to(state) {
                self.settle_call(&attached, CallStatus::Failed, Some(&failure.message));
            }
        }
    }

    fn emit_terminal(
        &self,
        turn: &Arc<ActiveTurn>,
        terminal: &TurnTerminal,
        thread_disposition: ThreadDisposition,
    ) {
        let driver = OPENCODE_PROVIDER.to_owned();
        let (provider_turn, retry) = {
            let fields = turn.fields();
            (fields.provider_turn.clone(), fields.retry.clone())
        };
        // Native forks change thread IDs; terminal events must retain the recorded start identity.
        let provider_thread_id = text_at(&provider_turn, "providerThreadId");
        let provider_turn_id = text_at(&provider_turn, "id");
        let run_ordinal = turn.input.run_ordinal;
        let retained_runtime_request_ids = self.retained_requests_of(turn);
        let status = match terminal {
            TurnTerminal::Completed => SettledTurnStatus::Completed,
            TurnTerminal::Interrupted => SettledTurnStatus::Interrupted,
            TurnTerminal::Failed(failure) => {
                let failure_id = format!("terminal-failure:{provider_turn_id}");
                let failure_item_ordinal = ordinal_of(turn, &failure_id);
                let failed = TurnTerminalFailed {
                    driver,
                    provider_thread_id,
                    provider_turn_id,
                    run_ordinal,
                    failure_item_ordinal,
                    failure_item_id: None,
                    status: FailedTurnStatus::Failed,
                    failure: failure.clone(),
                    retry: retry.as_ref().map(|retry| retry.retry),
                    retry_started_at: retry.map(|retry| retry.started_at),
                    thread_disposition,
                    prompt_dropped: None,
                    child_turns_continue: None,
                    retained_runtime_request_ids,
                };
                self.events.terminal(TerminalEvent::Failed(failed));
                return;
            }
        };
        let settled = TurnTerminalSettled {
            driver,
            provider_thread_id,
            provider_turn_id,
            run_ordinal,
            status,
            failure: None,
            reason: None,
            thread_disposition,
            prompt_dropped: None,
            retained_runtime_request_ids,
        };
        self.events.terminal(TerminalEvent::Settled(settled));
    }

    /// `forgetRequest`: whether it was still pending.
    pub fn forget_request(&self, entry: &PendingRequest) -> bool {
        let (removed, resumes) = {
            let mut state = self.state();
            let removed = state.pending.remove(&text_at(&entry.request, "id"));
            let resumes = state.pending.is_empty() && state.session["status"] == "waiting";
            (removed, resumes)
        };
        if removed.is_some() && resumes {
            self.set_session_status("running", None);
        }
        removed.is_some()
    }

    /// `settleRequest`, as `"resolved"` or `"cancelled"`. The orchestrator already recorded
    /// T3-owned answers; only forget them here.
    pub fn settle_request(&self, entry: &PendingRequest, status: &str) {
        if !self.forget_request(entry) || entry.answering.load(Ordering::SeqCst) {
            return;
        }
        let now = now_iso();
        let item_status = match status {
            "resolved" => "completed",
            _ => "cancelled",
        };
        self.events.runtime_request(
            &entry.turn.input.thread_id,
            spread(
                &entry.request,
                json!({ "status": status, "resolvedAt": now }),
            ),
        );
        let ended = json!({ "status": item_status, "completedAt": now });
        self.events.node(spread(&entry.node, ended.clone()));
        let item = spread(&entry.item, ended);
        self.events
            .turn_item(spread(&item, json!({ "updatedAt": now })));
    }

    /// `readModels`.
    pub fn read_models(self: &Arc<Self>, directory: &str) -> BoxFuture<'static, ()> {
        let (session, directory) = (Arc::clone(self), directory.to_owned());
        Box::pin(async move {
            {
                let mut state = session.state();
                state.context_windows.entry(directory.clone()).or_default();
                state.model_variants.entry(directory.clone()).or_default();
            }
            let client = session.client();
            let models = match within(LIST_TIMEOUT, client.model_list(Some(&directory))).await {
                Ok(models) => models,
                Err(failure) => {
                    session.log_failure("Could not list OpenCode models.", &failure);
                    return;
                }
            };
            let mut state = session.state();
            for model in models {
                let provider_id = text_at(&model, "providerID");
                let slug = format!("{provider_id}/{}", text_at(&model, "id"));
                let limit = &model["limit"];
                let window = limit["input"]
                    .as_f64()
                    .or_else(|| limit["context"].as_f64());
                let variants: HashSet<String> = model["variants"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|variant| text_at(variant, "id"))
                    .collect();
                if let Some(window) = window {
                    let windows = state.context_windows.entry(directory.clone());
                    windows.or_default().insert(slug.clone(), window as u64);
                }
                let known = state.model_variants.entry(directory.clone());
                known.or_default().insert(slug, variants);
            }
        })
    }

    /// `readModelsOnce`.
    pub fn read_models_once(self: &Arc<Self>, cwd: Option<&str>) -> BoxFuture<'static, ()> {
        let directory = self.directory_of(cwd);
        let known = self.state().context_windows.contains_key(&directory);
        if known {
            return Box::pin(std::future::ready(()));
        }
        self.read_models(&directory)
    }

    /// The path rules of each agent OpenCode lists for a directory.
    async fn list_agent_rules(
        &self,
        directory: &str,
    ) -> Result<HashMap<String, Vec<Rule>>, OpenCode2Failure> {
        // A fresh server lists no agents for its first moments, like its models.
        let list = async {
            loop {
                let agents = self.client().agent_list(directory).await?;
                if !agents.is_empty() {
                    return Ok::<_, OpenCodeClientError>(agents);
                }
                tokio::time::sleep(self.timeouts.agent_list_retry).await;
            }
        };
        let agents = within(LIST_TIMEOUT, list).await?;
        let rules = agents.iter().map(|agent| {
            let permissions = Vec::deserialize(&agent["permissions"]).unwrap_or_default();
            (text_at(agent, "id"), agent_paths(&permissions))
        });
        Ok(rules.collect())
    }

    /// `pathsFor`: the path rules of these agents.
    fn paths_for(
        self: &Arc<Self>,
        directory: String,
        agents: Vec<String>,
    ) -> BoxFuture<'static, Vec<Rule>> {
        let session = Arc::clone(self);
        Box::pin(async move {
            let known = session.state().agent_rules.get(&directory).cloned();
            let known = match known {
                Some(known) => known,
                None => match session.list_agent_rules(&directory).await {
                    Ok(listed) => {
                        let mut state = session.state();
                        state.agent_rules.insert(directory, listed.clone());
                        listed
                    }
                    Err(failure) => {
                        let message =
                            "Could not list OpenCode agents; their path rules are skipped.";
                        session.log_failure(message, &failure);
                        return Vec::new();
                    }
                },
            };
            let mut paths = OrderedMap::default();
            for entry in agents.iter().filter_map(|agent| known.get(agent)).flatten() {
                let key = format!("{}\0{}", entry.action, entry.resource);
                paths.insert(key, entry.clone());
            }
            paths.values().cloned().collect()
        })
    }

    pub fn rules_for(
        self: &Arc<Self>,
        directory: &str,
        agent: &str,
        grants: &[Rule],
        policy: &ProviderAdapterV2RuntimePolicy,
        app_thread_id: Option<&str>,
    ) -> BoxFuture<'static, Vec<Rule>> {
        let session = Arc::clone(self);
        let (directory, policy) = (directory.to_owned(), policy.clone());
        let (mut agents, mut grants) = (vec![agent.to_owned()], grants.to_vec());
        let server_name = app_thread_id.map(t3_mcp_server_name);
        Box::pin(async move {
            let full_access = policy.runtime_mode == RuntimeMode::FullAccess;
            let plan = policy.interaction_mode == ProviderInteractionMode::Plan;
            if full_access {
                grants.clear();
            }
            if plan {
                agents.push("plan".to_owned());
            }
            let paths = if full_access && !plan {
                Vec::new()
            } else {
                session.paths_for(directory, agents).await
            };
            session_rules(&policy, &paths, &grants, server_name.as_deref())
        })
    }

    pub fn write_rules(
        self: &Arc<Self>,
        state: &Arc<ThreadState>,
        policy: ProviderAdapterV2RuntimePolicy,
    ) -> Attempt<()> {
        let (session, state) = (Arc::clone(self), Arc::clone(state));
        Box::pin(async move {
            let app_thread_id = root_of(&state).app_thread_id();
            let rules = {
                let fields = state.fields();
                session.rules_for(
                    &fields.directory,
                    &fields.agent,
                    &fields.grants,
                    &policy,
                    app_thread_id.as_deref(),
                )
            };
            let rules = rules.await;
            let unchanged = same_rules(state.fields().rules.as_deref(), &rules);
            if !unchanged {
                let input = json!({ "sessionID": state.session_id, "permissions": rules });
                session.client().session_update(&input).await?;
                state.fields().rules = Some(rules);
            }
            state.fields().policy = policy;
            Ok(())
        })
    }
}
